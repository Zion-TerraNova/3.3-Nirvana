/**
 * Test peněženky — BIP39 → Ed25519 → `zion1…` adresa, podpis.
 *
 *   npm test -w @zion/sdk
 *
 * `packages/sdk` drží peněženku, takže chyba tady je money-path chyba: špatná
 * adresa pošle prostředky do ztracena a špatný podpis znamená transakci, kterou
 * node odmítne. Testy proto míří na to, co se dá ověřit bez sítě:
 *  1. adresa má správný tvar **a** checksum (kontrola proti reálným adresám
 *     z mainnetu — `v3_compat.rs` premine sloty a payout peněženky),
 *  2. stejný mnemonic vždy vrátí stejnou adresu (determinismus = peníze),
 *  3. poškozená adresa neprojde (jeden znak v těle, jeden v checksumu),
 *  4. neplatný mnemonic a špatně dlouhý secret key se odmítnou,
 *  5. podpis jde ověřit a jakákoli změna zprávy ho zneplatní.
 *
 * Co test **nedělá**: neověřuje, že Ed25519 derivace sedí bit po bitu s L1
 * (to ověří až node při přenosu). Chrání proti regresi v tomhle balíčku.
 */

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  deriveZionAddress,
  generateWallet,
  isValidZionAddress,
  signBytes,
  verifyBytes,
  walletFromMnemonic,
  walletFromSecretKey,
} from "../src/wallet";

/** BIP39 referenční mnemonic (12 slov, testovací vektor specifikace). */
const TEST_MNEMONIC =
  "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

/** Adresy, které reálně existují na mainnetu — checksum musí sedět. */
const MAINNET_ADDRESSES = [
  // premine slot 7 — DAO Treasury Grants (v3_compat.rs)
  "zion1s27490u7n823g098w42077h8f2n824w0y75w0s3",
  // premine slot 8 — DAO Treasury Bootstrap
  "zion1n0r7k274z3t030h4v4g3g5h704c737z658aa238",
  // premine slot 6 — L6 Issobella
  "zion1f5h5k6t8q3t3d8c5y667z6p2x8t3y3p8c7633g5",
  // canonical pool payout wallet
  "zion1d2k5v0p6p2z667l7g522v2z0w0y6e7w742zq8k6",
];

test("adresa z mainnetu projde validací (checksum sedí na reálná data)", () => {
  for (const address of MAINNET_ADDRESSES) {
    assert.equal(isValidZionAddress(address), true, `mainnet adresa neprošla: ${address}`);
  }
});

test("adresa má 44 znaků, prefix zion1 a jen povolené znaky", () => {
  const wallet = walletFromMnemonic(TEST_MNEMONIC);
  assert.equal(wallet.address.length, 44);
  assert.ok(wallet.address.startsWith("zion1"));
  // abeceda L1 nemá `1`, `0`, `b`, `i` ani `o` — záměna za podobný znak by
  // jinak šla zaměnit při přepisu z papíru
  assert.match(wallet.address.slice(5), /^[023456789acdefghjklmnpqrstuvwxyz]+$/);
});

test("determinismus: stejný mnemonic → stejná adresa", () => {
  const a = walletFromMnemonic(TEST_MNEMONIC);
  const b = walletFromMnemonic(TEST_MNEMONIC);
  assert.equal(a.address, b.address);
  assert.equal(a.publicKey, b.publicKey);
  assert.equal(a.secretKey, b.secretKey);

  // regresní vektor — když se změní derivace, tenhle test spadne
  assert.equal(a.address, "zion1m6v887k5z56335t8r6m655f0k468h4m6k3n63p2");
  assert.equal(a.publicKey, "c5785e1865b708938aff8161d573006496663b1aa10834e396dc566869a2c66a");
  assert.equal(a.secretKey, "5eb00bbddcf069084889a8ab9155568165f5c453ccb85e70811aaed6f6da5fc1");
});

test("normalizace mnemonicu: jiné mezery a okraje → stejná adresa", () => {
  const messy = `  ${TEST_MNEMONIC.replace(/ /g, "   ")}  `;
  assert.equal(walletFromMnemonic(messy).address, walletFromMnemonic(TEST_MNEMONIC).address);
});

test("poškozená adresa neprojde — tělo i checksum", () => {
  const { address } = walletFromMnemonic(TEST_MNEMONIC);
  const body = address.slice(5, 40);
  const checksum = address.slice(40, 44);

  // záměna jednoho znaku v těle
  const flippedBody = (body[0] === "a" ? "c" : "a") + body.slice(1);
  assert.equal(isValidZionAddress(`zion1${flippedBody}${checksum}`), false);

  // záměna jednoho znaku v checksumu
  const flippedChecksum = (checksum[0] === "a" ? "c" : "a") + checksum.slice(1);
  assert.equal(isValidZionAddress(`zion1${body}${flippedChecksum}`), false);

  // zkrácená / přetažená / bez prefixu
  assert.equal(isValidZionAddress(address.slice(0, 43)), false);
  assert.equal(isValidZionAddress(`${address}a`), false);
  assert.equal(isValidZionAddress(address.replace("zion1", "zion2")), false);
});

test("deriveZionAddress přijímá Uint8Array i hex", () => {
  const wallet = walletFromMnemonic(TEST_MNEMONIC);
  const fromHex = deriveZionAddress(wallet.publicKey);
  const fromBytes = deriveZionAddress(
    Uint8Array.from(wallet.publicKey.match(/../g)!.map((b) => parseInt(b, 16))),
  );
  assert.equal(fromHex, wallet.address);
  assert.equal(fromBytes, wallet.address);
  // `0x` prefix je povolený (EVM nástroje ho lepí všude)
  assert.equal(deriveZionAddress(`0x${wallet.publicKey}`), wallet.address);
});

test("neplatný mnemonic se odmítne, nevrátí prázdnou peněženku", () => {
  assert.throws(() => walletFromMnemonic("abandon abandon abandon"), /invalid_mnemonic/);
  assert.throws(
    () => walletFromMnemonic(TEST_MNEMONIC.replace("about", "zzzz")),
    /invalid_mnemonic/,
  );
});

test("secret key musí být 32 bajtů", () => {
  const wallet = walletFromMnemonic(TEST_MNEMONIC);
  assert.throws(() => walletFromSecretKey(wallet.secretKey.slice(0, 62)), /secret_key_must_be_32_bytes/);
  assert.throws(() => walletFromSecretKey(""), /secret_key_must_be_32_bytes/);
});

test("import ze secret key dá stejnou adresu jako mnemonic", () => {
  const wallet = walletFromMnemonic(TEST_MNEMONIC);
  const imported = walletFromSecretKey(wallet.secretKey);
  assert.equal(imported.address, wallet.address);
  assert.equal(imported.publicKey, wallet.publicKey);
  // import nesmí nést mnemonic (papírová záloha klíče ≠ záloha seedu)
  assert.equal((imported as { mnemonic?: string }).mnemonic, undefined);
});

test("nová peněženka je pokaždé jiná a validní", () => {
  const a = generateWallet();
  const b = generateWallet();
  assert.notEqual(a.address, b.address);
  assert.equal(isValidZionAddress(a.address), true);
  assert.equal(isValidZionAddress(b.address), true);
  assert.equal(a.mnemonic.split(" ").length, 12);
});

test("podpis: round-trip projde, změna zprávy nebo klíče ne", () => {
  const wallet = walletFromMnemonic(TEST_MNEMONIC);
  const other = generateWallet();
  const message = new Uint8Array(32).fill(7);

  const signature = signBytes(message, wallet.secretKey);
  assert.equal(signature.length, 64);
  assert.equal(verifyBytes(signature, message, wallet.publicKey), true);

  // jiná zpráva
  const tampered = new Uint8Array(message);
  tampered[0] ^= 0xff;
  assert.equal(verifyBytes(signature, tampered, wallet.publicKey), false);

  // jiný veřejný klíč
  assert.equal(verifyBytes(signature, message, other.publicKey), false);

  // poškozený podpis
  const brokenSig = new Uint8Array(signature);
  brokenSig[0] ^= 0xff;
  assert.equal(verifyBytes(brokenSig, message, wallet.publicKey), false);

  // nesmyslný veřejný klíč nesmí vyhodit výjimku, jen vrátit false
  assert.equal(verifyBytes(signature, message, "zz"), false);
});
