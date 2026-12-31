/**
 * Test account-model transakce — port `v3_wallet.rs::build_and_sign_account`.
 * Money-path, offline: netestuje RPC, jen tvar a podpis.
 *
 *   npm test -w @zion/sdk
 *
 * Co se kontroluje:
 *  1. tx_id je 64-hex a deterministický pro fixní timestamp,
 *  2. memo mění tx_id (memo v1 je na produkci aktivní od genesis),
 *  3. podpis = Ed25519(tx_id jako UTF-8) a ověří se veřejným klíčem,
 *  4. amount_zion je desítkový string ve flowers (L1 `u128_str`),
 *  5. neplatná adresa / ne-ASCII nebo >256B memo / špatný klíč → throw.
 */

import assert from "node:assert/strict";
import { test } from "node:test";
import { utf8ToBytes } from "@noble/hashes/utils.js";

import {
  buildAccountTransaction,
  generateAccountTxId,
  ACCOUNT_DEFAULT_FEE_FLOWERS,
} from "../src/account-tx";
import { hexToBytes, verifyBytes } from "../src/wallet";

const MNEMONIC =
  "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
const { walletFromMnemonic, walletFromSecretKey } = await import("../src/wallet");
const WALLET = walletFromMnemonic(MNEMONIC);
const OTHER = "zion1s27490u7n823g098w42077h8f2n824w0y75w0s3";
const TS_NS = 1_700_000_000_000_000_000n;

function build(overrides: Partial<Parameters<typeof buildAccountTransaction>[0]> = {}) {
  return buildAccountTransaction({
    fromAddress: WALLET.address,
    toAddress: OTHER,
    amountFlowers: 1_000_000n,
    secretKey: WALLET.secretKey,
    nonce: 42n,
    timestampNanos: TS_NS,
    ...overrides,
  });
}

test("tx_id je deterministický 64-hex pro fixní timestamp", () => {
  const a = generateAccountTxId(WALLET.address, OTHER, 1_000_000n, 42n, undefined, TS_NS);
  const b = generateAccountTxId(WALLET.address, OTHER, 1_000_000n, 42n, undefined, TS_NS);
  assert.equal(a, b);
  assert.match(a, /^[0-9a-f]{64}$/);
});

test("memo i nonce mění tx_id", () => {
  const base = generateAccountTxId(WALLET.address, OTHER, 1_000_000n, 42n, undefined, TS_NS);
  const withMemo = generateAccountTxId(WALLET.address, OTHER, 1_000_000n, 42n, "BRIDGE:in", TS_NS);
  const otherNonce = generateAccountTxId(WALLET.address, OTHER, 1_000_000n, 43n, undefined, TS_NS);
  assert.notEqual(base, withMemo);
  assert.notEqual(base, otherNonce);
});

test("buildAccountTransaction: tvar,.units a ověřitelný podpis", () => {
  const tx = build();
  assert.equal(tx.from, WALLET.address);
  assert.equal(tx.to, OTHER);
  assert.equal(tx.amount_zion, "1000000"); // flowers jako string
  assert.equal(tx.fee_zion, Number(ACCOUNT_DEFAULT_FEE_FLOWERS));
  assert.equal(tx.nonce, 42);
  assert.match(tx.tx_id, /^[0-9a-f]{64}$/);
  assert.match(tx.signature, /^[0-9a-f]{128}$/);
  assert.match(tx.public_key, /^[0-9a-f]{64}$/);
  assert.equal(tx.public_key, WALLET.publicKey);
  assert.equal(tx.memo, undefined);

  const sig = hexToBytes(tx.signature);
  assert.equal(verifyBytes(sig, utf8ToBytes(tx.tx_id), tx.public_key), true);
});

test("memo je ve výsledku a podepsaném tx_id", () => {
  const tx = build({ memo: "DAO:proposal-7" });
  assert.equal(tx.memo, "DAO:proposal-7");
  const noMemo = build();
  assert.notEqual(tx.tx_id, noMemo.tx_id);
});

test("vlastní fee a nonce", () => {
  const tx = build({ feeFlowers: 5n, nonce: 7n });
  assert.equal(tx.fee_zion, 5);
  assert.equal(tx.nonce, 7);
});

test("secretKey jako Uint8Array i hex", () => {
  const raw = hexToBytes(WALLET.secretKey);
  const a = build({ secretKey: raw });
  const b = build({ secretKey: WALLET.secretKey });
  assert.equal(a.tx_id, b.tx_id);
  assert.equal(a.signature, b.signature);
});

test("neplatná adresa příjemce → throw", () => {
  assert.throws(() => build({ toAddress: "not-an-address" }), /invalid_to_address/);
});

test("ne-ASCII memo → throw; >256 bajtů → throw", () => {
  assert.throws(() => build({ memo: "převod" }), /memo_must_be_ascii/);
  assert.throws(() => build({ memo: "a".repeat(257) }), /memo_exceeds_256_bytes/);
  assert.doesNotThrow(() => build({ memo: "a".repeat(256) }));
});

test("nekonzistentní secret key → throw", () => {
  assert.throws(() => build({ secretKey: "00".repeat(16) }), /secret_key_must_be_32_bytes/);
});

test("amount jako string flowers / number / bigint dává stejný tx", () => {
  const a = build({ amountFlowers: 2_500_000n });
  const b = build({ amountFlowers: "2500000" });
  const c = build({ amountFlowers: 2_500_000 });
  assert.equal(a.amount_zion, "2500000");
  assert.equal(a.tx_id, b.tx_id);
  assert.equal(a.tx_id, c.tx_id);
});

test("záporná nebo nekonečná částka → throw", () => {
  assert.throws(() => build({ amountFlowers: 0n }), /amount_must_be_positive/);
  assert.throws(() => build({ amountFlowers: -5 }), /amount_must_be_positive/);
  assert.throws(() => build({ amountFlowers: Number.NaN }), /amount_flowers_must_be_finite/);
});

test("nonce/fee mimo u64 → throw", () => {
  assert.throws(() => build({ nonce: -1n }), /nonce_out_of_u64_range/);
  assert.throws(() => build({ nonce: 2n ** 64n }), /nonce_out_of_u64_range/);
  assert.throws(() => build({ feeFlowers: 2n ** 64n }), /fee_flowers_out_of_u64_range/);
});

test("walletFromSecretKey round-trip: stejný signer jako mnemonic", () => {
  const keyOnly = walletFromSecretKey(WALLET.secretKey);
  const tx = build({ secretKey: keyOnly.secretKey });
  assert.equal(tx.public_key, keyOnly.publicKey);
  assert.equal(tx.signature.length, 128);
});
