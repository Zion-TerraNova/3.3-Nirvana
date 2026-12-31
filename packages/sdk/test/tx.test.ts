/**
 * Test sestavení a podpisu V31 transakce — money-path, bez sítě.
 *
 *   npm test -w @zion/sdk
 *
 * Co se dá zkontrolovat offline a co bolí, když je špatně:
 *  1. velikost a fee sedí na `V31/L1/core/src/fee.rs` (52 + 132/in + 60/out),
 *  2. součet vstupů = částka + change + fee — nikdy „se to někde ztratilo",
 *  3. výběr UTXO je largest-first (jinak fragmentovaná peněženka neodešle nic),
 *  4. `signingHash` nezávisí na scriptech, `txId` ano (přesně jak v L1),
 *  5. nedostatek prostředků skončí `InsufficientFundsError`, ne tichým 0,
 *  6. memo mění `txId` (jinak by SHOPPAY platby splývaly).
 */

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  buildAndSign,
  estimateTxSize,
  InsufficientFundsError,
  maxTxInputs,
  minimumFee,
  minimumFeeForSize,
  signingHash,
  transactionId,
  transactionToRpcPayload,
  type RpcTransaction,
  type SpendableUtxo,
} from "../src/tx";
import { verifyBytes, walletFromMnemonic } from "../src/wallet";

const TEST_MNEMONIC =
  "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
const WALLET = walletFromMnemonic(TEST_MNEMONIC);
const TO = "zion1s27490u7n823g098w42077h8f2n824w0y75w0s3";

function utxo(amount: bigint, index: number, hashSeed = 1): SpendableUtxo {
  return { tx_hash: hashSeed.toString(16).padStart(64, "0"), output_index: index, amount };
}

function build(overrides: Partial<Parameters<typeof buildAndSign>[0]> = {}) {
  return buildAndSign({
    utxos: [utxo(5_000_000n, 0)],
    to: TO,
    amount: 1_000_000n,
    changeAddress: WALLET.address,
    secretKeyHex: WALLET.secretKey,
    publicKeyHex: WALLET.publicKey,
    ...overrides,
  });
}

test("velikost transakce a fee sedí na fee.rs", () => {
  assert.equal(estimateTxSize(1, 2), 52 + 132 + 120);
  assert.equal(estimateTxSize(3, 2), 52 + 396 + 120);
  assert.equal(minimumFee(1, 2), 304n);
  // minimum je 1 flower i pro degenerovanou tx
  assert.equal(minimumFee(0, 0), 52n);
});

test("součet vstupů = částka + change + fee", () => {
  const signed = build();
  const total = 5_000_000n;
  assert.equal(signed.fee, minimumFee(1, 2));
  assert.equal(signed.change, total - 1_000_000n - signed.fee);

  const out = signed.transaction.outputs;
  assert.equal(out.length, 2);
  assert.equal(BigInt(out[0].amount), 1_000_000n);
  assert.equal(out[0].address.encoded, TO);
  assert.equal(BigInt(out[1].amount), signed.change);
  assert.equal(out[1].address.encoded, WALLET.address);
});

test("výběr UTXO je largest-first a bere jen tolik, kolik je potřeba", () => {
  const signed = build({
    utxos: [utxo(300_000n, 0, 1), utxo(900_000n, 1, 2), utxo(2_000_000n, 2, 3)],
    amount: 1_000_000n,
  });
  // 2 000 000 ≥ 1 000 000 → jediný vstup, ten největší
  assert.equal(signed.inputCount, 1);
  assert.equal(signed.transaction.inputs.length, 1);
});

test("nedostatek prostředků skončí InsufficientFundsError s reálnými čísly", () => {
  assert.throws(
    () => build({ utxos: [utxo(500_000n, 0)], amount: 1_000_000n }),
    (error: unknown) => {
      assert.ok(error instanceof InsufficientFundsError);
      assert.equal(error.available, 500_000n);
      assert.equal(error.needed, 1_000_000n + minimumFee(1, 2));
      return true;
    },
  );
  // prázdná peněženka
  assert.throws(() => build({ utxos: [], amount: 1n }), InsufficientFundsError);
  // částka pokrytá, ale po odečtení fee už ne
  assert.throws(
    () => build({ utxos: [utxo(1_000_000n, 0)], amount: 1_000_000n }),
    InsufficientFundsError,
  );
});

test("výběr UTXO pokrývá amount i fee a přepočítává fee po dalším inputu", () => {
  const signed = build({
    utxos: [utxo(1_000_000n, 0, 1), utxo(304n, 1, 2), utxo(300n, 2, 3)],
    amount: 1_000_000n,
  });

  // Po druhém vstupu je součet přesně amount + fee pro jeden input, ale fee
  // pro dva inputy je o 132 vyšší. Výběr musí pokračovat na třetí vstup.
  assert.equal(signed.inputCount, 3);
  assert.equal(signed.fee, minimumFee(3, 2));
  assert.equal(signed.change, 36n);
  const inputTotal = 1_000_000n + 304n + 300n;
  assert.equal(inputTotal, 1_000_000n + signed.fee + signed.change);
});

test("výběr UTXO odmítne částku, která nepokryje zvýšenou fee", () => {
  assert.throws(
    () => build({
      utxos: [utxo(1_000_000n, 0, 1), utxo(304n, 1, 2)],
      amount: 1_000_000n,
    }),
    (error: unknown) => {
      assert.ok(error instanceof InsufficientFundsError);
      assert.equal(error.available, 1_000_304n);
      assert.equal(error.needed, 1_000_000n + minimumFee(2, 2));
      return true;
    },
  );
});

test("explicitní fee pod minimem se odmítne, včetně růstu minima po inputu", () => {
  assert.throws(
    () => build({ utxos: [utxo(5_000_000n, 0)], fee: minimumFee(1, 2) - 1n }),
    /fee_below_minimum/,
  );
  assert.throws(
    () => build({
      utxos: [utxo(1_000_000n, 0, 1), utxo(304n, 1, 2)],
      amount: 1_000_000n,
      fee: minimumFee(1, 2),
    }),
    /fee_below_minimum/,
  );

  const explicitFee = minimumFee(2, 2);
  const signed = build({
    utxos: [utxo(1_000_000n, 0, 1), utxo(explicitFee, 1, 2)],
    amount: 1_000_000n,
    fee: explicitFee,
  });
  assert.equal(signed.inputCount, 2);
  assert.equal(signed.fee, explicitFee);
  assert.equal(signed.change, 0n);
});

test("signingHash nezávisí na scriptech, txId ano", () => {
  const signed = build();
  const tx = signed.transaction;

  const withoutScripts: RpcTransaction = {
    ...tx,
    inputs: tx.inputs.map((input) => ({ ...input, script: [] })),
  };
  assert.deepEqual(signingHash(tx), signingHash(withoutScripts));
  assert.notEqual(transactionId(tx), transactionId(withoutScripts));
});

test("input script = 64B podpis ‖ 32B veřejný klíč a podpis sedí", () => {
  const signed = build();
  const input = signed.transaction.inputs[0];
  assert.equal(input.script.length, 96);

  const signature = Uint8Array.from(input.script.slice(0, 64));
  const publicKey = input.script
    .slice(64)
    .map((b) => b.toString(16).padStart(2, "0"))
    .join("");
  assert.equal(publicKey, WALLET.publicKey);
  assert.equal(verifyBytes(signature, signingHash(signed.transaction), WALLET.publicKey), true);
});

test("txId je 32bajtový hex a mění se s částkou i s memem", () => {
  const a = build();
  const b = build({ amount: 1_000_001n });
  const c = build({ memo: "SHOPPAY:ORD-123" });

  assert.match(a.txId, /^[0-9a-f]{64}$/);
  assert.notEqual(a.txId, b.txId);
  assert.notEqual(a.txId, c.txId);
  assert.equal(a.txId, build().txId);
});

test("přesná částka bez zbytku nevyrábí change output", () => {
  // SDK účtuje fee pro 2 outputy i když vznikne jen jeden (konzervativní
  // odhad — o 60 flowers víc, nikdy ne míň). Přesná částka tedy musí pokrýt
  // tuhle fee, jinak by change vyšel záporný a SDK správně odmítne.
  const fee = minimumFee(1, 2);
  const signed = build({ utxos: [utxo(1_000_000n + fee, 0)], amount: 1_000_000n });
  assert.equal(signed.change, 0n);
  assert.equal(signed.transaction.outputs.length, 1);
});

test("zero-amount UTXO se ignoruje (nedá se utratit)", () => {
  const signed = build({ utxos: [utxo(0n, 0, 9), utxo(5_000_000n, 1, 1)] });
  assert.equal(signed.inputCount, 1);
  // vybrán byl ten s hodnotou (hash končí ...01), ne ten nulový (...09)
  const previous = signed.transaction.inputs[0].previous_output;
  assert.equal(previous.length, 32);
  assert.equal(previous.slice(-1)[0], 0x01);
  assert.equal(previous.slice(0, -1).every((byte) => byte === 0), true);
});

// ─── Parita se starým SDK (3.2 zion-wallet-sdk) ──────────────────────

test("maxTxInputs: 100 KB JSON budget jako L1 max_tx_inputs_for", () => {
  // reserved = 300 + 2*220 = 740; room = (100000-740)/560 = 177.28 → 177
  assert.equal(maxTxInputs(2, 0), 177);
  // memo 100 B → +400 reserved → room = (100000-1140)/560 = 176.5 → 176
  assert.equal(maxTxInputs(2, 100), 176);
  // extrémně velký memo → saturuje na 0, ne na záporné
  assert.equal(maxTxInputs(2, 1_000_000), 0);
});

test("minimumFeeForSize = max(size, 1 flower)", () => {
  assert.equal(minimumFeeForSize(0), 1n);
  assert.equal(minimumFeeForSize(52), 52n);
  assert.equal(minimumFeeForSize(estimateTxSize(2, 2)), minimumFee(2, 2));
});

test("transactionToRpcPayload: deep copy, nemutuje originál", () => {
  const signed = build();
  const payload = transactionToRpcPayload(signed.transaction);
  assert.deepEqual(payload, signed.transaction);
  assert.notEqual(payload.inputs, signed.transaction.inputs);
  payload.inputs[0].script.push(0);
  assert.notEqual(signed.transaction.inputs[0].script.at(-1), 0);
});
