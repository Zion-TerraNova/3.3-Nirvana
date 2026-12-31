import assert from "node:assert/strict";
import { test } from "node:test";
import { hexToBytes, utf8ToBytes } from "@noble/hashes/utils.js";

import {
  generateQzionWallet,
  walletFromSecretAuto,
} from "../src/wallet-secret";
import {
  isValidZionAddress,
  verifyBytes,
} from "../src/wallet";
import { hybridPqcVerify, isValidPqcAddress } from "../src/pqc";

const LEGACY_MNEMONIC =
  "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

test("walletFromSecretAuto: 12 words stay legacy zion1 and sign Ed25519", () => {
  const w = walletFromSecretAuto(`  ${LEGACY_MNEMONIC}  `);
  assert.equal(w.scheme, "legacy");
  assert.equal(w.chainType, "zion-l1");
  assert.equal(w.mnemonic, LEGACY_MNEMONIC);
  assert.equal(w.mnemonic.split(" ").length, 12);
  assert.equal(isValidZionAddress(w.address), true);
  assert.ok(w.address.startsWith("zion1"));
  const msg = utf8ToBytes("ZION-AUTH-V2 test challenge");
  const sig = w.sign(msg);
  assert.equal(sig.length, 64);
  assert.equal(verifyBytes(sig, msg, w.publicKey), true);
  assert.equal(verifyBytes(sig, utf8ToBytes("tampered"), w.publicKey), false);

  const legacyHex = walletFromSecretAuto(w.secretKey);
  assert.equal(legacyHex.scheme, "legacy");
  assert.equal(legacyHex.address, w.address);
  assert.equal(verifyBytes(legacyHex.sign(msg), msg, w.publicKey), true);
});

test("walletFromSecretAuto: 24 words derive QZION ML-DSA-65 and sign hybrid", () => {
  const w = generateQzionWallet();
  assert.equal(w.scheme, "qzion");
  assert.equal(w.chainType, "zion-l1-pqc");
  assert.equal(w.mnemonic?.split(" ").length, 24);
  assert.equal(w.address.length, 66);
  assert.ok(w.address.startsWith("zpq1m65"));
  assert.equal(isValidPqcAddress(w.address, "mainnet"), true);
  assert.equal(w.publicKey.length, 3968);

  const msg = utf8ToBytes("ZION-AUTH-V2 qzion challenge");
  const sig = w.sign(msg);
  assert.equal(sig.length, 3373);
  assert.equal(hybridPqcVerify(hexToBytes(w.publicKey), msg, sig), true);
  assert.equal(hybridPqcVerify(hexToBytes(w.publicKey), utf8ToBytes("tampered"), sig), false);

  // Deterministic re-derivation from the same 24 words.
  const again = walletFromSecretAuto(w.mnemonic!);
  assert.equal(again.address, w.address);
  assert.equal(again.publicKey, w.publicKey);
  assert.equal(again.secretKey, w.secretKey);
  assert.equal(hybridPqcVerify(hexToBytes(w.publicKey), msg, again.sign(msg)), true);

  // QZION secret JSON import (e.g. portal keystore / backup payload).
  const fromJson = walletFromSecretAuto(w.secretKey);
  assert.equal(fromJson.scheme, "qzion");
  assert.equal(fromJson.address, w.address);
  assert.equal(fromJson.publicKey, w.publicKey);
  assert.equal(hybridPqcVerify(hexToBytes(w.publicKey), msg, fromJson.sign(msg)), true);

  w.wipe();
  assert.throws(() => w.sign(msg), /wallet_wiped/);
  again.wipe();
  fromJson.wipe();
});

test("walletFromSecretAuto rejects unsupported word counts and tampered QZION JSON", () => {
  assert.throws(() => walletFromSecretAuto("not a seed phrase at all"), /invalid_mnemonic|invalid/);
  const w = generateQzionWallet();
  const payload = JSON.parse(w.secretKey) as Record<string, unknown>;
  assert.throws(
    () => walletFromSecretAuto(JSON.stringify({ ...payload, scheme: 87 })),
    /invalid_qzion/,
  );
  assert.throws(
    () => walletFromSecretAuto(JSON.stringify({ ...payload, network: "testnet" })),
    /invalid_qzion/,
  );
  // Tampered address (valid shape, wrong checksum) is rejected.
  const broken = `${w.address.slice(0, -1)}${w.address.endsWith("2") ? "3" : "2"}`;
  assert.throws(
    () => walletFromSecretAuto(JSON.stringify({ ...payload, address: broken })),
    /invalid_qzion_address/,
  );
  w.wipe();
});
