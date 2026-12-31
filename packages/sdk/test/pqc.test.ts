import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

import { hexToBytes, utf8ToBytes } from "@noble/hashes/utils.js";

import {
  PQC_HYBRID_PK_LEN,
  PQC_HYBRID_SIG_LEN,
  PQC_HYBRID_PK_LEN_65,
  PQC_HYBRID_SIG_LEN_65,
  PQC_SIZES,
  PQC_SIZES_65,
  PQC_ADDRESS_LEN,
  pqcAddressNetwork,
  deriveHybridPqcKeypairFromMasterSeed,
  deriveHybridPqcKeypairFromMnemonic,
  derivePqcAddressForScheme,
  hybridPqcSign,
  hybridPqcVerify,
  isValidPqcAddress,
} from "../src/pqc.js";

const vector = JSON.parse(
  readFileSync(new URL("./fixtures/pqc-hybrid-vector.json", import.meta.url), "utf8"),
) as {
  master_hex: string;
  message: string;
  public_key_hex: string;
  address: string;
  signature_hex: string;
};

const vector65 = JSON.parse(
  readFileSync(new URL("./fixtures/pqc-hybrid-vector-65.json", import.meta.url), "utf8"),
) as {
  master_hex: string;
  message: string;
  public_key_hex: string;
  address: string;
  signature_hex: string;
  scheme_id: number;
};

test("pqc: Rust a TypeScript derivují stejný hybridní public key i adresu", () => {
  const master = hexToBytes(vector.master_hex);
  const kp = deriveHybridPqcKeypairFromMasterSeed(master, 87);
  assert.equal(Buffer.from(kp.publicKey).toString("hex"), vector.public_key_hex);
  assert.equal(kp.address, vector.address);
  assert.equal(kp.network, "mainnet");
  assert.equal(kp.address.length, PQC_ADDRESS_LEN);
  assert.equal(kp.address.slice(4, 7), "m87");
  assert.equal(kp.publicKey.length, PQC_HYBRID_PK_LEN);
  assert.ok(isValidPqcAddress(kp.address));
});

test("pqc: TS ověří Rust ML-DSA-87 + Ed25519 podpis", () => {
  const kp = deriveHybridPqcKeypairFromMasterSeed(hexToBytes(vector.master_hex), 87);
  const sig = hexToBytes(vector.signature_hex);
  assert.equal(sig.length, PQC_HYBRID_SIG_LEN);
  assert.ok(hybridPqcVerify(kp.publicKey, utf8ToBytes(vector.message), sig));
  assert.ok(!hybridPqcVerify(kp.publicKey, utf8ToBytes("tampered"), sig));
});

test("pqc: hybridní podpis vyžaduje obě složky", () => {
  const kp = deriveHybridPqcKeypairFromMasterSeed(hexToBytes(vector.master_hex), 87);
  const sig = hybridPqcSign(kp, utf8ToBytes("hello zion"));
  assert.ok(hybridPqcVerify(kp.publicKey, utf8ToBytes("hello zion"), sig));

  const edOnly = sig.slice(0, PQC_SIZES.ed25519Sig);
  const mlOnly = sig.slice(PQC_SIZES.ed25519Sig);
  assert.ok(!hybridPqcVerify(kp.publicKey, utf8ToBytes("hello zion"), edOnly));
  assert.ok(!hybridPqcVerify(kp.publicKey, utf8ToBytes("hello zion"), mlOnly));
});

test("pqc: mnemonic cesta je deterministická a dává zpq1 adresu", () => {
  const mnemonic = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
  const a = deriveHybridPqcKeypairFromMnemonic(mnemonic);
  const b = deriveHybridPqcKeypairFromMnemonic(mnemonic);
  assert.equal(a.address, b.address);
  assert.equal(Buffer.from(a.publicKey).toString("hex"), Buffer.from(b.publicKey).toString("hex"));
  assert.ok(a.address.startsWith("zpq1"));
  assert.ok(isValidPqcAddress(a.address));
  assert.throws(() => deriveHybridPqcKeypairFromMnemonic("not a mnemonic"));
});

test("pqc: adresa odmítne znak mimo ZION base32 a mutaci checksumu", () => {
  const kp = deriveHybridPqcKeypairFromMasterSeed(hexToBytes(vector.master_hex));
  const address = kp.address;
  assert.ok(isValidPqcAddress(address));
  // `1` is not part of the ZION base32 alphabet.
  assert.equal(isValidPqcAddress(address.slice(0, 10) + "1" + address.slice(11)), false);
  assert.equal(isValidPqcAddress(address.toUpperCase()), false);
  // Checksum mutation with a valid alphabet character.
  const last = address.at(-1);
  const mutated = address.slice(0, -1) + (last === "2" ? "3" : "2");
  assert.equal(isValidPqcAddress(mutated), false);
});

test("pqc: v2 adresa nese síť, schéma a platný checksum", () => {
  const master = hexToBytes(vector.master_hex);
  const mainnet = deriveHybridPqcKeypairFromMasterSeed(master, 65);
  const testnet = deriveHybridPqcKeypairFromMasterSeed(master, 87, "testnet");
  const regtest = deriveHybridPqcKeypairFromMasterSeed(master, 87, "regtest");

  assert.equal(mainnet.address.length, PQC_ADDRESS_LEN);
  assert.equal(mainnet.address.slice(4, 7), "m65");
  assert.equal(testnet.address.slice(4, 7), "t87");
  assert.equal(regtest.address.slice(4, 7), "r87");
  assert.notEqual(mainnet.address, testnet.address);
  assert.notEqual(testnet.address, regtest.address);

  assert.ok(isValidPqcAddress(mainnet.address));
  assert.ok(isValidPqcAddress(testnet.address));
  assert.ok(isValidPqcAddress(testnet.address, "testnet"));
  assert.equal(isValidPqcAddress(testnet.address, "mainnet"), false);
  assert.equal(pqcAddressNetwork(testnet.address), "testnet");

  assert.throws(() => derivePqcAddressForScheme(mainnet.publicKey, 87), /hybrid_pk_length/);

  const badScheme = mainnet.address.slice(0, 5) + "66" + mainnet.address.slice(7);
  assert.equal(isValidPqcAddress(badScheme), false);
  assert.equal(pqcAddressNetwork(badScheme), null);
  assert.equal(isValidPqcAddress(mainnet.address.slice(0, -1)), false);
  assert.equal(pqcAddressNetwork(mainnet.address.slice(0, -1)), null);
  assert.equal(isValidPqcAddress(mainnet.address.slice(0, 60)), false);
});

test("pqc: výchozí schéma pro mainnet je ML-DSA-65 (D-089/D-090)", () => {
  const master = hexToBytes(vector65.master_hex);
  const kp = deriveHybridPqcKeypairFromMasterSeed(master);
  assert.equal(kp.scheme, 65);
  assert.equal(kp.address, vector65.address);
  assert.equal(kp.address.slice(4, 7), "m65");
  const fromMnemonic = deriveHybridPqcKeypairFromMnemonic(
    "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about",
  );
  assert.equal(fromMnemonic.scheme, 65);
  assert.equal(fromMnemonic.address.slice(4, 7), "m65");
});

test("pqc: velikosti odpovídají FIPS 204", () => {
  assert.equal(PQC_SIZES.mlDsa87Pk, 2592);
  assert.equal(PQC_SIZES.mlDsa87Sig, 4627);
  assert.equal(PQC_SIZES.hybridPk, 2624);
  assert.equal(PQC_SIZES.hybridSig, 4691);
});

test("pqc: ML-DSA-65 — Rust a TS derivují stejný klíč, adresu i podpis", () => {
  assert.equal(vector65.scheme_id, 2);
  const kp = deriveHybridPqcKeypairFromMasterSeed(hexToBytes(vector65.master_hex), 65);
  assert.equal(kp.scheme, 65);
  assert.equal(Buffer.from(kp.publicKey).toString("hex"), vector65.public_key_hex);
  assert.equal(kp.address, vector65.address);
  assert.equal(kp.publicKey.length, PQC_HYBRID_PK_LEN_65);
  assert.equal(kp.address.slice(4, 7), "m65");
  assert.ok(isValidPqcAddress(kp.address));

  const sig = hexToBytes(vector65.signature_hex);
  assert.equal(sig.length, PQC_HYBRID_SIG_LEN_65);
  assert.ok(hybridPqcVerify(kp.publicKey, utf8ToBytes(vector65.message), sig));
});

test("pqc: 65 a 87 se liší klíčem, adresou i podpisem", () => {
  const master = hexToBytes(vector.master_hex);
  const a65 = deriveHybridPqcKeypairFromMasterSeed(master, 65);
  const a87 = deriveHybridPqcKeypairFromMasterSeed(master, 87);
  assert.notEqual(Buffer.from(a65.publicKey).toString("hex"), Buffer.from(a87.publicKey).toString("hex"));
  assert.notEqual(a65.address, a87.address);
  assert.equal(PQC_SIZES_65.hybridPk, 1984);
  assert.equal(PQC_SIZES_65.hybridSig, 3373);

  const message = utf8ToBytes("qzion-65-vs-87");
  const sig65 = hybridPqcSign(a65, message);
  assert.ok(hybridPqcVerify(a65.publicKey, message, sig65));
  // A 65 signature must not validate against a 87 key.
  assert.equal(hybridPqcVerify(a87.publicKey, message, sig65), false);
});
