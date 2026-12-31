/**
 * Account-model transakce — pro premine wallety (Humanitarian, ISSOBELLA,
 * DAO treasury, Genesis Creator), jejichž zůstatek je v account ledgeru,
 * ne v UTXO. Port `V31/L1/core/src/v3_wallet.rs`
 * (`generate_account_tx_id` + `build_and_sign_account`).
 *
 * `tx_id` = deterministický 32B identifikátor (hex), který se **podepisuje
 * jako UTF-8 řetězec** — přesně jako L1 `crypto::sign_and_zeroize(key,
 * tx_id.as_bytes())`.
 *
 * Memo v1: na produkčním chainu je `ACCOUNT_TX_MEMO_V1_ACTIVATION_HEIGHT = 0`
 * (deeksha.rs), takže memo je **vždy** součástí tx_id preimage, když je
 * přítomné. Pozor: `ZION_ACCOUNT_TX_MEMO_V1_HEIGHT` env override na nodu by
 * derivaci změnil — SDK předpokládá produkční default.
 */

import { ed25519 } from "@noble/curves/ed25519.js";
import { bytesToHex, hexToBytes, utf8ToBytes } from "@noble/hashes/utils.js";
import { isValidZionAddress } from "./wallet";

export const ACCOUNT_DEFAULT_FEE_FLOWERS = 1n;

const U64_MASK = 0xffff_ffff_ffff_ffffn;
const MAX_MEMO_BYTES = 256;

export interface AccountTransaction {
  tx_id: string;
  from: string;
  to: string;
  /** Částka ve flowers, desítkový string (L1 `u128_str`). */
  amount_zion: string;
  fee_zion: number;
  nonce: number;
  /** 64B Ed25519 signature, hex. */
  signature: string;
  /** 32B Ed25519 public key, hex. */
  public_key: string;
  memo?: string;
}

export interface BuildAccountParams {
  fromAddress: string;
  toAddress: string;
  /** Částka **ve flowers** (1 ZION = 1 000 000). */
  amountFlowers: bigint | number | string;
  /** 32B Ed25519 seed — hex string nebo Uint8Array. */
  secretKey: string | Uint8Array;
  /** Unikátní nonce odesílatele (default `Date.now()`); u64. */
  nonce?: bigint | number;
  /** Fee ve flowers (default `ACCOUNT_DEFAULT_FEE_FLOWERS`); u64. */
  feeFlowers?: bigint | number;
  /** ASCII memo, max 256 bajtů — jde do podepsaného tx_id. */
  memo?: string;
  /**
   * Testovatelnost: override `Date.now()` v ns. Produkčně nechat undefined.
   */
  timestampNanos?: bigint;
}

function toBigIntFlowers(value: bigint | number | string): bigint {
  if (typeof value === "bigint") return value;
  if (typeof value === "number") {
    if (!Number.isFinite(value)) throw new Error("amount_flowers_must_be_finite");
    return BigInt(Math.trunc(value));
  }
  const raw = value.trim();
  if (!/^\d+$/.test(raw)) throw new Error("amount_flowers_must_be_integer_digits");
  return BigInt(raw);
}

function toU64(value: bigint | number | undefined, fallback: bigint, name: string): bigint {
  const v = value === undefined ? fallback : typeof value === "bigint" ? value : BigInt(Math.trunc(value));
  if (v < 0n || v > U64_MASK) throw new Error(`${name}_out_of_u64_range`);
  return v;
}

function secretKeyBytes(secretKey: string | Uint8Array): Uint8Array {
  const bytes = typeof secretKey === "string" ? hexToBytes(secretKey.replace(/^0x/, "")) : secretKey;
  if (bytes.length !== 32) throw new Error("secret_key_must_be_32_bytes");
  return bytes;
}

/**
 * Deterministický tx_id — `v3_wallet.rs::generate_account_tx_id`.
 *
 * Layout 32 B:
 *   [0..16)  timestamp ns (u128 LE = dva u64 LE)
 *   [16..24) amount flowers (u64 LE, low bits)
 *   [24..32) nonce (u64 LE)
 *   XOR from+to address bytes cyklicky do všech 32 B
 *   XOR memo bytes cyklicky (memo v1, produkčně vždy aktivní)
 */
export function generateAccountTxId(
  from: string,
  to: string,
  amountFlowers: bigint,
  nonce: bigint,
  memo?: string,
  timestampNanos?: bigint,
): string {
  const bytes = new Uint8Array(32);
  const view = new DataView(bytes.buffer);

  const ts = timestampNanos ?? BigInt(Date.now()) * 1_000_000n;
  view.setBigUint64(0, ts & U64_MASK, true);
  view.setBigUint64(8, (ts >> 64n) & U64_MASK, true);
  view.setBigUint64(16, amountFlowers & U64_MASK, true);
  view.setBigUint64(24, nonce & U64_MASK, true);

  const addr = utf8ToBytes(from + to);
  for (let i = 0; i < addr.length; i++) bytes[i % 32] ^= addr[i];

  if (memo) {
    const memoBytes = utf8ToBytes(memo);
    for (let i = 0; i < memoBytes.length; i++) bytes[i % 32] ^= memoBytes[i];
  }

  return bytesToHex(bytes);
}

/**
 * Sestaví a podepíše account-model transakci. Vrací tvar, který node
 * přijímá v `AccountTransaction` JSON (`amount_zion` jako string).
 */
export function buildAccountTransaction(params: BuildAccountParams): AccountTransaction {
  const { fromAddress, toAddress, memo } = params;
  if (!fromAddress || !toAddress) throw new Error("from_address_and_to_address_required");
  if (!isValidZionAddress(toAddress)) throw new Error("invalid_to_address");

  const amountFlowers = toBigIntFlowers(params.amountFlowers);
  if (amountFlowers <= 0n) throw new Error("amount_must_be_positive");

  if (memo !== undefined) {
    if (utf8ToBytes(memo).length > MAX_MEMO_BYTES) throw new Error("memo_exceeds_256_bytes");
    for (const ch of memo) {
      if (ch.charCodeAt(0) > 0x7f) throw new Error("memo_must_be_ascii");
    }
  }

  const feeFlowers = toU64(params.feeFlowers, ACCOUNT_DEFAULT_FEE_FLOWERS, "fee_flowers");
  const nonce = toU64(params.nonce, BigInt(Date.now()), "nonce");
  if (nonce > Number.MAX_SAFE_INTEGER || feeFlowers > Number.MAX_SAFE_INTEGER) {
    throw new Error("nonce_or_fee_exceeds_json_safe_integer");
  }

  const txId = generateAccountTxId(fromAddress, toAddress, amountFlowers, nonce, memo, params.timestampNanos);

  const secretKey = secretKeyBytes(params.secretKey);
  const publicKey = ed25519.getPublicKey(secretKey);
  const signature = ed25519.sign(utf8ToBytes(txId), secretKey);

  const tx: AccountTransaction = {
    tx_id: txId,
    from: fromAddress,
    to: toAddress,
    amount_zion: amountFlowers.toString(),
    fee_zion: Number(feeFlowers),
    nonce: Number(nonce),
    signature: bytesToHex(signature),
    public_key: bytesToHex(publicKey),
  };
  if (memo !== undefined) tx.memo = memo;
  return tx;
}
