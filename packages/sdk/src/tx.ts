/**
 * Sestavení a podpis V31 native UTXO transakce — **bit po bitu stejné jako L1**.
 *
 * `signing_hash` (V31/L1/core/src/transaction.rs):
 *   u32 version LE
 *   pro každý input: prev_hash 32 B, index u32 LE, *prázdný* script
 *   pro každý output: amount **u128** LE, address string (UTF-8), output script
 *   memo
 *   → keccak256
 *
 * `input.script` = ed25519 signature (64 B) ‖ public key (32 B).
 * Tx id = stejný zápis, ale **se** scripty (proto se mění, i když podpis platí).
 */

import { keccak_256 } from "@noble/hashes/sha3.js";
import { utf8ToBytes } from "@noble/hashes/utils.js";
import { bytesToHex, hexToBytes, signBytes } from "./wallet";
import { isValidZionAddress } from "./wallet";
import {
  derivePqcAddressForScheme,
  encodeHybridWitness,
  hybridOutputScriptFromAddress,
  hybridOutputScriptFromPublicKey,
  isValidPqcAddress,
} from "./pqc";
import type { ZionSecretWallet } from "./wallet-secret";

export const MIN_TX_FEE = 1n;
export const MIN_FEE_FLOWERS = MIN_TX_FEE;
export const FLOWERS_PER_ZION = 1_000_000n;
const MAX_TX_INPUTS = 1_000;
const MAX_TX_OUTPUTS = 1_000;

// Node odmítne tx, jejíž JSON přesáhne 100 KB (`fee::MAX_TX_SIZE`).
// ~560 JSON bajtů na podepsaný input ⇒ efektivní strop ~170 inputů —
// stejný výpočet jako `v31_wallet::max_tx_inputs_for`.
const MAX_TX_JSON_BYTES = 100_000;
const JSON_BYTES_PER_INPUT = 560;
const JSON_BYTES_PER_OUTPUT = 220;
const JSON_BYTES_PER_MEMO_BYTE = 4;
const JSON_BASE_BYTES = 300;

/**
 * Maximum inputů, jejichž podepsaný JSON vejde do 100 KB limitu
 * (L1 `max_tx_inputs_for`). `numOutputs`/`memoLen` jsou horní odhady.
 */
export function maxTxInputs(numOutputs: number, memoLen: number): number {
  const reserved = JSON_BASE_BYTES + numOutputs * JSON_BYTES_PER_OUTPUT + memoLen * JSON_BYTES_PER_MEMO_BYTE;
  const room = Math.floor((MAX_TX_JSON_BYTES - reserved) / JSON_BYTES_PER_INPUT);
  return Math.min(Math.max(room, 0), MAX_TX_INPUTS);
}

export interface SpendableUtxo {
  tx_hash: string;
  output_index: number;
  amount: string | number | bigint;
}

export interface DraftOutput {
  address: string;
  amount: bigint;
}

export interface RpcInput {
  previous_output: number[];
  index: number;
  script: number[];
  /** QZION hybrid witness envelope (bytes); omitted for legacy inputs. */
  witness?: number[];
}

export interface RpcOutput {
  amount: string;
  address: { chain: string; bytes: number[]; encoded: string };
  script: number[];
}

export interface RpcTransaction {
  version: number;
  inputs: RpcInput[];
  outputs: RpcOutput[];
  memo: number[];
}

export interface SignedTransaction {
  transaction: RpcTransaction;
  txId: string;
  fee: bigint;
  change: bigint;
  inputCount: number;
}

/** 52 + inputs*132 + outputs*60 (V31/L1/core/src/fee.rs). */
export function estimateTxSize(inputs: number, outputs: number): number {
  return 52 + inputs * 132 + outputs * 60;
}

/** 1 flower / bajt, minimum 1 flower. */
export function minimumFee(inputs: number, outputs: number): bigint {
  return BigInt(Math.max(1, estimateTxSize(inputs, outputs)));
}

/** Fee pro již vypočtenou velikost tx (L1 `minimum_fee_for_size`). */
export function minimumFeeForSize(txSize: number): bigint {
  const size = BigInt(Math.max(0, Math.trunc(txSize)));
  return size > MIN_TX_FEE ? size : MIN_TX_FEE;
}

function u32le(value: number): Uint8Array {
  const out = new Uint8Array(4);
  new DataView(out.buffer).setUint32(0, value, true);
  return out;
}

function u128le(value: bigint): Uint8Array {
  const out = new Uint8Array(16);
  let rest = value;
  for (let i = 0; i < 16; i++) {
    out[i] = Number(rest & 0xffn);
    rest >>= 8n;
  }
  return out;
}

function u64le(value: number): Uint8Array {
  const out = new Uint8Array(8);
  new DataView(out.buffer).setBigUint64(0, BigInt(value), true);
  return out;
}

function concat(parts: Uint8Array[]): Uint8Array {
  const total = parts.reduce((sum, part) => sum + part.length, 0);
  const out = new Uint8Array(total);
  let offset = 0;
  for (const part of parts) {
    out.set(part, offset);
    offset += part.length;
  }
  return out;
}

function serialize(tx: RpcTransaction, includeScripts: boolean): Uint8Array {
  const parts: Uint8Array[] = [u32le(tx.version)];

  for (const input of tx.inputs) {
    parts.push(Uint8Array.from(input.previous_output));
    parts.push(u32le(input.index));
    if (includeScripts) {
      parts.push(Uint8Array.from(input.script));
      if (input.witness && input.witness.length > 0) {
        parts.push(u64le(input.witness.length));
        parts.push(Uint8Array.from(input.witness));
      }
    }
  }

  for (const output of tx.outputs) {
    parts.push(u128le(BigInt(output.amount)));
    parts.push(utf8ToBytes(output.address.encoded));
    parts.push(Uint8Array.from(output.script));
  }

  parts.push(Uint8Array.from(tx.memo));
  return concat(parts);
}

/** Hash, který se podepisuje (bez input scriptů). */
export function signingHash(tx: RpcTransaction): Uint8Array {
  return keccak_256(serialize(tx, false));
}

/** Id transakce (včetně input scriptů). */
export function transactionId(tx: RpcTransaction): string {
  return bytesToHex(keccak_256(serialize(tx, true)));
}

/**
 * Předpřipraví transakci pro `submitUtxoTransaction` — deep copy do
 * plain-JSON tvaru (port `transactionToRpcPayload` ze starého SDK).
 */
export function transactionToRpcPayload(tx: RpcTransaction): RpcTransaction {
  return {
    version: tx.version,
    inputs: tx.inputs.map((input) => ({
      previous_output: [...input.previous_output],
      index: input.index,
      script: [...input.script],
      ...(input.witness && input.witness.length > 0 ? { witness: [...input.witness] } : {}),
    })),
    outputs: tx.outputs.map((output) => ({
      amount: output.amount,
      address: {
        chain: output.address.chain,
        bytes: [...output.address.bytes],
        encoded: output.address.encoded,
      },
      script: [...output.script],
    })),
    memo: [...tx.memo],
  };
}

export interface BuildParams {
  utxos: SpendableUtxo[];
  to: string;
  /** Částka v flowers (1 ZION = 1 000 000). */
  amount: bigint;
  changeAddress: string;
  secretKeyHex: string;
  publicKeyHex: string;
  /** Volitelné memo (UTF-8), např. `SHOPPAY:<orderId>`. */
  memo?: string;
  /** Pevná fee; jinak minimum pro velikost. */
  fee?: bigint;
}

export class InsufficientFundsError extends Error {
  constructor(
    readonly available: bigint,
    readonly needed: bigint,
  ) {
    super("insufficient_funds");
  }
}

const HYBRID_OUTPUT_SURCHARGE = 39; // 6 B v2 output envelope + 33 B 0x02 commitment script

function isHybridMainnetRecipient(address: string): boolean {
  return address.startsWith("zpq1m65") && isValidPqcAddress(address, "mainnet");
}

function scriptForOutputAddress(address: string): number[] {
  if (isHybridMainnetRecipient(address)) {
    return Array.from(hybridOutputScriptFromAddress(address));
  }
  return [];
}

/**
 * Vybere UTXO (largest-first), sestaví tx, podepíše každý input a vrátí
 * hotový JSON pro `submitUtxoTransaction`.
 *
 * Legacy `zion1…` vstupy mohou platit na legacy `zion1…` i hybridní
 * `zpq1m65…` výstup (33B `0x02` commitment script + fee surcharge 39).
 */
export function buildAndSign(params: BuildParams): SignedTransaction {
  const { utxos, to, amount, changeAddress, secretKeyHex, publicKeyHex } = params;

  if (!isValidZionAddress(to) && !isHybridMainnetRecipient(to)) {
    throw new Error("invalid_recipient_address");
  }
  if (!isValidZionAddress(changeAddress) && !isHybridMainnetRecipient(changeAddress)) {
    throw new Error("invalid_change_address");
  }
  const toIsHybrid = isHybridMainnetRecipient(to);
  const changeIsHybrid = isHybridMainnetRecipient(changeAddress);
  const hybridSurcharge =
    (toIsHybrid ? HYBRID_OUTPUT_SURCHARGE : 0) +
    (changeIsHybrid ? HYBRID_OUTPUT_SURCHARGE : 0);

  const candidates = utxos
    .map((utxo) => ({
      tx_hash: utxo.tx_hash,
      output_index: utxo.output_index,
      amount: BigInt(utxo.amount),
    }))
    .filter((utxo) => utxo.amount > 0n)
    .sort((a, b) => (a.amount === b.amount ? 0 : a.amount > b.amount ? -1 : 1));

  const memoBytes = params.memo ? Array.from(utf8ToBytes(params.memo)) : [];

  // Explicitní fee musí pokrývat i nejmenší možnou tx (jeden input, dva
  // outputy). Při dalším vstupu se minimum znovu kontroluje níže.
  const minimumExplicitFee = minimumFeeForSize(estimateTxSize(1, 2) + hybridSurcharge);
  if (params.fee !== undefined && params.fee < minimumExplicitFee) {
    throw new Error("fee_below_minimum");
  }

  // Efektivní strop inputů: 100 KB JSON budget (stejně jako starý SDK
  // a `v31_wallet::max_tx_inputs_for`) — node by jinak tx odmítl.
  const inputCap = Math.min(MAX_TX_INPUTS, Math.max(1, maxTxInputs(2, memoBytes.length)));

  const selected: typeof candidates = [];
  let total = 0n;
  let fee = params.fee ?? minimumExplicitFee;
  for (const utxo of candidates) {
    selected.push(utxo);
    total += utxo.amount;

    // Další input zvedá minimum o 132 flowers. Výběr proto nemůže stát na
    // `amount + fee` vypočtené pro předchozí počet vstupů.
    fee = params.fee ?? minimumFeeForSize(estimateTxSize(selected.length, 2) + hybridSurcharge);
    if (
      params.fee !== undefined &&
      params.fee < minimumFeeForSize(estimateTxSize(selected.length, 2) + hybridSurcharge)
    ) {
      throw new Error("fee_below_minimum");
    }
    if (total >= amount + fee) break;
    if (selected.length >= inputCap) break;
  }

  if (total < amount + fee) throw new InsufficientFundsError(total, amount + fee);

  const change = total - amount - fee;

  const outputs: DraftOutput[] = [{ address: to, amount }];
  if (change > 0n) outputs.push({ address: changeAddress, amount: change });

  if (outputs.length > MAX_TX_OUTPUTS) throw new Error("too_many_outputs");

  const tx: RpcTransaction = {
    version: 1,
    inputs: selected.map((utxo) => ({
      previous_output: Array.from(hexToBytes(utxo.tx_hash)),
      index: utxo.output_index,
      script: [],
    })),
    outputs: outputs.map((output) => ({
      amount: output.amount.toString(),
      address: { chain: "zion_l1", bytes: [], encoded: output.address },
      script: scriptForOutputAddress(output.address),
    })),
    memo: memoBytes,
  };

  const digest = signingHash(tx);
  const signature = signBytes(digest, secretKeyHex);
  const publicKey = Array.from(hexToBytes(publicKeyHex));

  for (const input of tx.inputs) {
    input.script = [...Array.from(signature), ...publicKey];
  }

  return {
    transaction: tx,
    txId: transactionId(tx),
    fee,
    change,
    inputCount: selected.length,
  };
}

const HYBRID_WITNESS_BYTES_65 = 1 + 1 + 2 + 64 + 2 + 3_309 + 1_984; // 5 363 B

/** Maximum hybrid inputs satisfying the 100 KB JSON RPC size limit. */
export function maxHybridTxInputs(numOutputs: number, memoLen: number): number {
  const witnessJsonBytes = HYBRID_WITNESS_BYTES_65 * 4;
  const reserved =
    JSON_BASE_BYTES + numOutputs * JSON_BYTES_PER_OUTPUT + memoLen * JSON_BYTES_PER_MEMO_BYTE;
  const room = Math.floor(
    (MAX_TX_JSON_BYTES - reserved) / (JSON_BYTES_PER_INPUT + witnessJsonBytes),
  );
  return Math.min(Math.max(room, 0), MAX_TX_INPUTS);
}

export interface HybridBuildParams {
  /** QZION secret wallet (`walletFromSecretAuto` on 24-word seed / JSON). */
  wallet: ZionSecretWallet;
  utxos: SpendableUtxo[];
  /** Legacy `zion1…` or mainnet hybrid `zpq1m65…` recipient. */
  to: string;
  /** Částka v flowers (1 ZION = 1 000 000). */
  amount: bigint;
  changeAddress: string;
  memo?: string;
  fee?: bigint;
}

function hybridMinFee(
  inputs: number,
  outputs: number,
  toIsHybrid: boolean,
  hasChange: boolean,
  memoLen: number,
): bigint {
  // Mirrors `utxo.rs`: base + witness bytes + v2 output surcharge + 0x02 scripts.
  const witnessBytes = inputs * HYBRID_WITNESS_BYTES_65;
  const v2Outputs = (toIsHybrid ? 1 : 0) + (hasChange ? 1 : 0);
  const hybridScriptBytes = (toIsHybrid ? 33 : 0) + (hasChange ? 33 : 0);
  return minimumFeeForSize(
    estimateTxSize(inputs, outputs) + witnessBytes + v2Outputs * 6 + hybridScriptBytes + memoLen,
  );
}

/**
 * Build and sign a QZION hybrid UTXO transaction (Ed25519 + ML-DSA-65
 * witness, mainnet scheme 65). Consensus signing hash is signed raw with
 * `wallet.signRaw`; witness bytes are encoded exactly as Rust `HybridWitness`.
 */
export function buildAndSignHybrid(params: HybridBuildParams): SignedTransaction {
  const { wallet, utxos, to, amount, changeAddress } = params;
  if (wallet.scheme !== "qzion" || wallet.chainType !== "zion-l1-pqc") {
    throw new Error("hybrid_wallet_required");
  }
  if (!wallet.address.startsWith("zpq1m65") || !isValidPqcAddress(wallet.address, "mainnet")) {
    throw new Error("invalid_sender_address");
  }
  const publicKey = hexToBytes(wallet.publicKey);
  if (derivePqcAddressForScheme(publicKey, 65, "mainnet") !== wallet.address) {
    throw new Error("sender_public_key_mismatch");
  }
  if (changeAddress !== wallet.address) throw new Error("invalid_change_address");

  let toIsHybrid = false;
  let toScript: Uint8Array;
  if (to.startsWith("zpq1")) {
    if (!to.startsWith("zpq1m65") || !isValidPqcAddress(to, "mainnet")) {
      throw new Error("invalid_recipient_address");
    }
    toIsHybrid = true;
    toScript = hybridOutputScriptFromAddress(to);
  } else {
    if (!isValidZionAddress(to)) throw new Error("invalid_recipient_address");
    toScript = new Uint8Array();
  }
  const ownScript = hybridOutputScriptFromPublicKey(publicKey, 65, "mainnet");

  const candidates = utxos
    .map((utxo) => ({
      tx_hash: utxo.tx_hash,
      output_index: utxo.output_index,
      amount: BigInt(utxo.amount),
    }))
    .filter((utxo) => utxo.amount > 0n)
    .sort((a, b) => (a.amount === b.amount ? 0 : a.amount > b.amount ? -1 : 1));

  const memoBytes = params.memo ? Array.from(utf8ToBytes(params.memo)) : [];
  const inputCap = maxHybridTxInputs(2, memoBytes.length);

  const selected: typeof candidates = [];
  let total = 0n;
  let fee = params.fee ?? 0n;
  for (const utxo of candidates) {
    selected.push(utxo);
    total += utxo.amount;
    if (params.fee === undefined) {
      // Conservative two-output estimate (change); actual tx may have one.
      fee = hybridMinFee(selected.length, 2, toIsHybrid, true, memoBytes.length);
    } else if (params.fee < hybridMinFee(selected.length, 2, toIsHybrid, true, memoBytes.length)) {
      throw new Error("fee_below_minimum");
    }
    if (total >= amount + fee) break;
    if (selected.length >= inputCap) break;
  }
  if (params.fee !== undefined && selected.length > 0) {
    const min = hybridMinFee(selected.length, total > amount + fee ? 2 : 1, toIsHybrid, total > amount + fee, memoBytes.length);
    if (params.fee < min) throw new Error("fee_below_minimum");
  }
  if (total < amount + fee) throw new InsufficientFundsError(total, amount + fee);

  const change = total - amount - fee;
  const outputs: RpcOutput[] = [
    {
      amount: amount.toString(),
      address: { chain: "zion_l1", bytes: [], encoded: to },
      script: Array.from(toScript),
    },
  ];
  if (change > 0n) {
    outputs.push({
      amount: change.toString(),
      address: { chain: "zion_l1", bytes: [], encoded: changeAddress },
      script: Array.from(ownScript),
    });
  }

  const tx: RpcTransaction = {
    version: 1,
    inputs: selected.map((utxo) => ({
      previous_output: Array.from(hexToBytes(utxo.tx_hash)),
      index: utxo.output_index,
      script: [],
      witness: [],
    })),
    outputs,
    memo: memoBytes,
  };

  const digest = signingHash(tx);
  const rawSignature = wallet.signRaw(digest);
  const witness = encodeHybridWitness(publicKey, rawSignature);
  for (const input of tx.inputs) {
    input.witness = Array.from(witness);
  }

  const payloadJson = JSON.stringify(transactionToRpcPayload(tx));
  if (utf8ToBytes(payloadJson).length > MAX_TX_JSON_BYTES) {
    throw new Error("tx_too_large");
  }

  return {
    transaction: tx,
    txId: transactionId(tx),
    fee,
    change,
    inputCount: selected.length,
  };
}

export interface HybridConsolidationParams {
  /** QZION secret wallet (`walletFromSecretAuto` on 24-word seed / JSON). */
  wallet: ZionSecretWallet;
  utxos: SpendableUtxo[];
  /** Upper bound for inputs merged in this tx; clamped by the 100 KB JSON cap. */
  maxInputs?: number;
  memo?: string;
  fee?: bigint;
}

/**
 * Build a one-output QZION self-transfer that merges up to `maxInputs` UTXOs
 * into a single hybrid output. Used by desktop `walletConsolidate`: a single
 * QZION witness is ~5.3 KB of JSON, so the 100 KB RPC limit allows only a
 * handful of inputs per consolidation round.
 */
export function buildAndSignHybridConsolidation(
  params: HybridConsolidationParams,
): SignedTransaction {
  const { wallet, utxos } = params;
  if (wallet.scheme !== "qzion" || wallet.chainType !== "zion-l1-pqc") {
    throw new Error("hybrid_wallet_required");
  }
  if (!wallet.address.startsWith("zpq1m65") || !isValidPqcAddress(wallet.address, "mainnet")) {
    throw new Error("invalid_sender_address");
  }
  const publicKey = hexToBytes(wallet.publicKey);
  if (derivePqcAddressForScheme(publicKey, 65, "mainnet") !== wallet.address) {
    throw new Error("sender_public_key_mismatch");
  }
  const ownScript = hybridOutputScriptFromPublicKey(publicKey, 65, "mainnet");
  const memoBytes = params.memo ? Array.from(utf8ToBytes(params.memo)) : [];
  const maxAllowed = maxHybridTxInputs(1, memoBytes.length);
  const requestedCap = params.maxInputs ?? maxAllowed;
  if (requestedCap < 2 || maxAllowed < 2) {
    throw new Error("insufficient_utxos_for_consolidation");
  }

  const candidates = utxos
    .map((utxo) => ({
      tx_hash: utxo.tx_hash,
      output_index: utxo.output_index,
      amount: BigInt(utxo.amount),
    }))
    .filter((utxo) => utxo.amount > 0n)
    .sort((a, b) => (a.amount === b.amount ? 0 : a.amount > b.amount ? -1 : 1));
  const selected = candidates.slice(0, Math.min(requestedCap, maxAllowed));
  if (selected.length < 2) throw new Error("insufficient_utxos_for_consolidation");

  const total = selected.reduce((sum, utxo) => sum + utxo.amount, 0n);
  const minFee = minimumFeeForSize(
    estimateTxSize(selected.length, 1) +
      selected.length * HYBRID_WITNESS_BYTES_65 +
      HYBRID_OUTPUT_SURCHARGE +
      memoBytes.length,
  );
  const fee = params.fee ?? minFee;
  if (fee < minFee) throw new Error("fee_below_minimum");
  if (total <= fee) throw new InsufficientFundsError(total, fee);

  const tx: RpcTransaction = {
    version: 1,
    inputs: selected.map((utxo) => ({
      previous_output: Array.from(hexToBytes(utxo.tx_hash)),
      index: utxo.output_index,
      script: [],
      witness: [],
    })),
    outputs: [
      {
        amount: (total - fee).toString(),
        address: { chain: "zion_l1", bytes: [], encoded: wallet.address },
        script: Array.from(ownScript),
      },
    ],
    memo: memoBytes,
  };

  const digest = signingHash(tx);
  const rawSignature = wallet.signRaw(digest);
  const witness = encodeHybridWitness(publicKey, rawSignature);
  for (const input of tx.inputs) input.witness = Array.from(witness);

  const payloadJson = JSON.stringify(transactionToRpcPayload(tx));
  if (utf8ToBytes(payloadJson).length > MAX_TX_JSON_BYTES) {
    throw new Error("tx_too_large");
  }

  return {
    transaction: tx,
    txId: transactionId(tx),
    fee,
    change: 0n,
    inputCount: selected.length,
  };
}
