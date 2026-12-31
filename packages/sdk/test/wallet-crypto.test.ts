/**
 * Šifrování peněženky — formátová kompatibilita se starým SDK.
 *
 * Fixture `fixtures/wallet-crypto-32-compat.json` vyrobila **implementace 3.2**
 * (`3.2apps/zion-wallet-sdk/src/core/crypto.ts`), legacy payload navíc
 * `node:crypto` s PBKDF2 100 000 iterací a **bez** pole `iterations` — přesně
 * tvar v1.0.0 profilů. Test tím dokládá, že 3.3 umí otevřít existující
 * profily, ne jen svoje vlastní.
 *
 *   npm test -w @zion/sdk
 */

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

import {
  CURRENT_PBKDF2_ITERATIONS,
  LEGACY_PBKDF2_ITERATIONS,
  decrypt,
  encrypt,
  isEncryptedPayload,
  upgradeEncryption,
  type EncryptedPayload,
} from "../src/wallet-crypto";

const fixture = JSON.parse(
  readFileSync(new URL("./fixtures/wallet-crypto-32-compat.json", import.meta.url), "utf8"),
) as {
  password: string;
  secretKeyHex: string;
  mnemonic: string;
  currentPayloadFrom32: EncryptedPayload;
  legacyPayloadV100: EncryptedPayload;
};

const PASSWORD = "test-password-123";
const SECRET = "ab".repeat(32);

test("iterace: legacy 100k, současné 600k", () => {
  assert.equal(LEGACY_PBKDF2_ITERATIONS, 100_000);
  assert.equal(CURRENT_PBKDF2_ITERATIONS, 600_000);
});

test("roundtrip: encrypt → decrypt vrátí plaintext", async () => {
  const payload = await encrypt(SECRET, PASSWORD);
  assert.equal(payload.iterations, CURRENT_PBKDF2_ITERATIONS);
  assert.equal(await decrypt(payload, PASSWORD), SECRET);
});

test("payload má náhodný salt i IV (dva encrypty se liší)", async () => {
  const a = await encrypt(SECRET, PASSWORD);
  const b = await encrypt(SECRET, PASSWORD);
  assert.notEqual(a.salt, b.salt);
  assert.notEqual(a.iv, b.iv);
  assert.notEqual(a.ciphertext, b.ciphertext);
  assert.equal(await decrypt(b, PASSWORD), SECRET);
});

test("špatné heslo selže, správné projde", async () => {
  const payload = await encrypt(SECRET, PASSWORD);
  await assert.rejects(() => decrypt(payload, "wrong-password"));
  assert.equal(await decrypt(payload, PASSWORD), SECRET);
});

test("prázdné heslo je odmítnuté (nikdy nešifrovat bez hesla)", async () => {
  await assert.rejects(() => encrypt(SECRET, ""), /password_required/);
  const payload = await encrypt(SECRET, PASSWORD);
  await assert.rejects(() => decrypt(payload, ""), /password_required/);
});

test("kompatibilita: payload ze 3.2 (600k) se odemkne", async () => {
  assert.equal(fixture.currentPayloadFrom32.iterations, CURRENT_PBKDF2_ITERATIONS);
  assert.equal(await decrypt(fixture.currentPayloadFrom32, fixture.password), fixture.secretKeyHex);
});

test("kompatibilita: legacy v1.0.0 payload bez `iterations` se odemkne na 100k", async () => {
  assert.equal(fixture.legacyPayloadV100.iterations, undefined);
  assert.equal(await decrypt(fixture.legacyPayloadV100, fixture.password), fixture.mnemonic);
});

test("upgradeEncryption: nový payload má současné iterace a stejný plaintext", async () => {
  const upgraded = await upgradeEncryption(fixture.mnemonic, fixture.password);
  assert.equal(upgraded.iterations, CURRENT_PBKDF2_ITERATIONS);
  assert.equal(await decrypt(upgraded, fixture.password), fixture.mnemonic);
});

test("isEncryptedPayload: odmítne poškozené a neúplné payloade, přijme platný", async () => {
  const valid = await encrypt(SECRET, PASSWORD);
  assert.equal(isEncryptedPayload(valid), true);

  assert.equal(isEncryptedPayload(null), false);
  assert.equal(isEncryptedPayload("string"), false);
  assert.equal(isEncryptedPayload({}), false);
  assert.equal(isEncryptedPayload({ ...valid, salt: "" }), false);
  assert.equal(isEncryptedPayload({ ...valid, iv: "zz" }), false);
  assert.equal(isEncryptedPayload({ ...valid, iterations: 0 }), false);
  assert.equal(isEncryptedPayload({ ...valid, iterations: 1.5 }), false);
  assert.equal(isEncryptedPayload({ ...valid, iterations: undefined }), true);
});
