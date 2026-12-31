/**
 * `SecretBox` — dva režimy ochrany tajemství.
 *
 * `KeychainSecretBox` se testuje s injektovanou náhradou `safeStorage`, takže
 * testy nepotřebují Electron a ověří fail-closed chování (cizí payload,
 * prázdný ciphertext, chybějící crypto).
 *
 *   npm test -w @zion/sdk
 */

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  KeychainSecretBox,
  PasswordSecretBox,
  type KeychainCrypto,
} from "../src/secret-box";
import { MemoryStorage } from "../src/storage";
import { WalletManager } from "../src/wallet-manager";
import { CURRENT_PBKDF2_ITERATIONS, encrypt } from "../src/wallet-crypto";
import { walletFromSecretKey } from "../src/wallet";

const PASSWORD = "box-password";
const SECRET = "ab".repeat(32);

/** Deterministická náhrada `safeStorage` — jen pro test. */
function fakeKeychain(): KeychainCrypto & { calls: number } {
  const api = {
    calls: 0,
    encrypt(plaintext: string): Uint8Array {
      api.calls += 1;
      return new Uint8Array(Buffer.from(`kc:${plaintext}`, "utf8"));
    },
    decrypt(payload: Uint8Array): string {
      const raw = Buffer.from(payload).toString("utf8");
      if (!raw.startsWith("kc:")) throw new Error("bad_ciphertext");
      return raw.slice(3);
    },
  };
  return api;
}

test("PasswordSecretBox: seal/open roundtrip, špatné heslo selže", async () => {
  const box = new PasswordSecretBox();
  assert.equal(box.passwordless, false);

  const sealed = await box.seal(SECRET, PASSWORD);
  assert.ok(sealed.startsWith("{"), "payload je JSON, jako u 3.2");
  assert.equal(await box.open(sealed, PASSWORD), SECRET);
  await assert.rejects(() => box.open(sealed, "wrong"));
  await assert.rejects(() => box.seal(SECRET), /password_required/);
  await assert.rejects(() => box.open(sealed), /password_required/);
});

test("PasswordSecretBox: stale pozná legacy 100k i současné 600k", async () => {
  const box = new PasswordSecretBox();
  const legacy = JSON.stringify(await encrypt(SECRET, PASSWORD, { iterations: 100_000 }));
  const current = await box.seal(SECRET, PASSWORD);
  assert.equal(box.stale(legacy), true);
  assert.equal(box.stale(current), false);
  assert.equal(box.stale("{not json"), false, "poškozený payload není „stale“");
});

test("PasswordSecretBox: reseal dá současné iterace a stejný plaintext", async () => {
  const box = new PasswordSecretBox();
  const sealed = await box.reseal(SECRET, PASSWORD);
  assert.equal(JSON.parse(sealed).iterations, CURRENT_PBKDF2_ITERATIONS);
  assert.equal(await box.open(sealed, PASSWORD), SECRET);
});

test("PasswordSecretBox: cizí payload (keychain formát) selže nahlas", async () => {
  const box = new PasswordSecretBox();
  const kc = await new KeychainSecretBox(fakeKeychain()).seal(SECRET);
  await assert.rejects(() => box.open(kc, PASSWORD), /secret_corrupt/);
});

test("KeychainSecretBox: bez hesla, prefix kc1: a roundtrip", async () => {
  const crypto = fakeKeychain();
  const box = new KeychainSecretBox(crypto);
  assert.equal(box.passwordless, true);

  const sealed = await box.seal(SECRET);
  assert.match(sealed, /^kc1:[0-9a-f]+$/);
  assert.equal(await box.open(sealed), SECRET);
  assert.equal(crypto.calls, 1);
  assert.equal(box.stale(sealed), false, "keychain verzování řeší OS");
});

test("KeychainSecretBox: cizí/poškozený payload selže nahlas", async () => {
  const box = new KeychainSecretBox(fakeKeychain());
  const passwordPayload = await new PasswordSecretBox().seal(SECRET, PASSWORD);
  await assert.rejects(() => box.open(passwordPayload), /secret_not_keychain/);
  await assert.rejects(() => box.open("kc1:"), /secret_corrupt/);
  await assert.rejects(() => box.open("kc1:zz"), /secret_corrupt/);
  await assert.rejects(() => box.open("kc1:abc"), /secret_corrupt/);
});

test("KeychainSecretBox: prázdný ciphertext z keychainu je chyba, ne prázdné tajemství", async () => {
  const box = new KeychainSecretBox({ encrypt: () => new Uint8Array(0), decrypt: () => "" });
  await assert.rejects(() => box.seal(SECRET), /keychain_seal_failed/);
});

test("KeychainSecretBox: chybějící crypto je chyba konstruktoru", () => {
  assert.throws(
    () => new KeychainSecretBox(undefined as unknown as KeychainCrypto),
    /keychain_crypto_required/,
  );
});

test("WalletManager v keychain režimu: bez hesla, tajemství nikdy v plaintextu", async () => {
  const storage = new MemoryStorage();
  const manager = new WalletManager({
    storage,
    secretBox: new KeychainSecretBox(fakeKeychain()),
  });
  await manager.initialize();
  assert.equal(manager.passwordless, true);

  const view = await manager.importFromPrivateKey({ privateKeyHex: SECRET, name: "KC" });
  assert.equal(view.address, walletFromSecretKey(SECRET).address);
  assert.equal(await manager.exportPrivateKey(view.id), SECRET, "bez hesla");
  assert.equal(await manager.exportPrivateKey(view.id, "ignorováno"), SECRET, "heslo se ignoruje");

  const record = await storage.getItem(`zion_wallet_${view.id}`);
  assert.ok(record);
  assert.equal(record.includes(SECRET), false, "žádný plaintext klíče v úložišti");
  assert.match(JSON.parse(record).privateKey, /^kc1:/);
});

test("WalletManager v keychain režimu: createWallet bez hesla (QZION default) a upgrade je no-op", async () => {
  const manager = new WalletManager({ storage: new MemoryStorage(), secretBox: new KeychainSecretBox(fakeKeychain()) });
  await manager.initialize();

  const created = await manager.createWallet({ name: "Nová" });
  assert.match(created.address, /^zpq1m65[0-9a-z]{59}$/);
  assert.equal(created.keyType, ["ml-dsa-65", "hybrid"].join("-"));
  const mnemonic = await manager.exportMnemonic(created.id);
  assert.equal(mnemonic.split(" ").length, 24);
  assert.equal(await manager.upgradeWalletEncryption(created.id), false);
});

test("WalletManager s heslem: chybějící heslo je stále chyba (default se nemění)", async () => {
  const manager = new WalletManager({ storage: new MemoryStorage() });
  await manager.initialize();
  await assert.rejects(() => manager.createWallet({ name: "X" }), /password_required/);

  const created = await manager.importFromPrivateKey({ privateKeyHex: SECRET, password: PASSWORD });
  await assert.rejects(() => manager.exportPrivateKey(created.id), /password_required/);
  assert.equal(await manager.exportPrivateKey(created.id, PASSWORD), SECRET);
});
