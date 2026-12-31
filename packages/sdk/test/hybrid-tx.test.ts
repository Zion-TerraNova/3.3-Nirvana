import assert from "node:assert/strict";
import { test } from "node:test";
import { bytesToHex, hexToBytes } from "@noble/hashes/utils.js";

import {
  buildAndSign,
  buildAndSignHybrid,
  buildAndSignHybridConsolidation,
  estimateTxSize,
  InsufficientFundsError,
  minimumFeeForSize,
  signingHash,
  transactionId,
  transactionToRpcPayload,
} from "../src/tx";
import {
  derivePqcAddressForScheme,
  encodeHybridWitness,
  hybridOutputScriptFromAddress,
  hybridOutputScriptFromPublicKey,
  hybridPqcSignRaw,
  hybridPqcVerifyRaw,
} from "../src/pqc";
import { generateQzionWallet, walletFromSecretAuto } from "../src/wallet-secret";
import { walletFromSecretKey } from "../src/wallet";

function decodeWitness(witness: number[]) {
  const w = Uint8Array.from(witness);
  assert.equal(w[0], 1);
  assert.equal(w[1], 2);
  const pkLen = w[2] | (w[3] << 8);
  assert.equal(pkLen, 1984);
  const edSig = w.slice(4, 68);
  const mlLen = w[68] | (w[69] << 8);
  assert.equal(mlLen, 3309);
  const mlSig = w.slice(70, 70 + mlLen);
  const pub = w.slice(70 + mlLen, 70 + mlLen + pkLen);
  return { signature: new Uint8Array([...edSig, ...mlSig]), publicKey: pub };
}

test("hybrid output script + witness envelope match consensus format", () => {
  const wallet = generateQzionWallet();
  try {
    const pub = hexToBytes(wallet.publicKey);
    assert.equal(derivePqcAddressForScheme(pub, 65, "mainnet"), wallet.address);
    const fromPk = hybridOutputScriptFromPublicKey(pub, 65, "mainnet");
    const fromAddr = hybridOutputScriptFromAddress(wallet.address);
    assert.equal(fromPk.length, 33);
    assert.equal(fromPk[0], 0x02);
    assert.deepEqual(Array.from(fromPk), Array.from(fromAddr));

    const msg = new Uint8Array(32).fill(7);
    const sig = hybridPqcSignRaw(
      {
        scheme: 65,
        network: "mainnet",
        ed25519SecretKey: hexToBytes(JSON.parse(wallet.secretKey).ed25519SecretKeyHex),
        mlDsaSecretKey: hexToBytes(JSON.parse(wallet.secretKey).mlDsaSecretKeyHex),
        publicKey: pub,
        address: wallet.address,
      },
      msg,
    );
    assert.equal(sig.length, 3373);
    assert.equal(hybridPqcVerifyRaw(pub, msg, sig), true);
    assert.equal(hybridPqcVerifyRaw(pub, new Uint8Array(32).fill(8), sig), false);

    const witness = encodeHybridWitness(pub, sig);
    assert.equal(witness.length, 5363);
    const decoded = decodeWitness(Array.from(witness));
    assert.deepEqual(decoded.publicKey, pub);
    assert.deepEqual(decoded.signature, sig);
    assert.equal(hybridPqcVerifyRaw(decoded.publicKey, msg, decoded.signature), true);
  } finally {
    wallet.wipe();
  }
});

test("buildAndSignHybrid builds a valid witness for legacy + QZION recipients", () => {
  const source = generateQzionWallet();
  const recipient = generateQzionWallet();
  try {
    const secretWallet = walletFromSecretAuto(source.mnemonic!);
    const utxos = [
      { tx_hash: "ab".repeat(32), output_index: 0, amount: "10000000" },
      { tx_hash: "cd".repeat(32), output_index: 1, amount: "5000000" },
    ];
    const legacyRecipient = "zion1m6v887k5z56335t8r6m655f0k468h4m6k3n63p2";

    const legacyBuild = buildAndSignHybrid({
      wallet: secretWallet,
      utxos,
      to: legacyRecipient,
      amount: 1_000_000n,
      changeAddress: source.address,
      memo: "hybrid-sdk-test",
    });
    assert.equal(legacyBuild.transaction.version, 1);
    assert.equal(legacyBuild.transaction.inputs.length, 1);
    assert.equal(legacyBuild.transaction.inputs[0].script.length, 0);
    assert.equal(legacyBuild.transaction.inputs[0].witness?.length, 5363);
    assert.equal(legacyBuild.transaction.outputs[0].script.length, 0);
    assert.equal(legacyBuild.transaction.outputs[1].script.length, 33);
    assert.equal(legacyBuild.txId, transactionId(legacyBuild.transaction));
    assert.ok(legacyBuild.fee >= 5_700n);

    // Verify the witness signs the consensus signing hash raw (no auth digest).
    const digest = signingHash(legacyBuild.transaction);
    const decoded = decodeWitness(legacyBuild.transaction.inputs[0].witness!);
    assert.equal(hybridPqcVerifyRaw(decoded.publicKey, digest, decoded.signature), true);

    // QZION recipient gets its own 0x02 commitment script.
    const qzionBuild = buildAndSignHybrid({
      wallet: secretWallet,
      utxos,
      to: recipient.address,
      amount: 1_000_000n,
      changeAddress: source.address,
    });
    assert.equal(qzionBuild.transaction.outputs[0].script.length, 33);
    assert.equal(qzionBuild.transaction.outputs[0].script[0], 0x02);
    assert.deepEqual(
      qzionBuild.transaction.outputs[0].script,
      Array.from(hybridOutputScriptFromAddress(recipient.address)),
    );

    const payload = transactionToRpcPayload(qzionBuild.transaction);
    assert.equal(payload.inputs[0].witness?.length, 5363);
    assert.equal(payload.outputs[0].script.length, 33);
    assert.ok(JSON.stringify(payload).length <= 100_000);
  } finally {
    source.wipe();
    recipient.wipe();
  }
});

test("buildAndSign (legacy source) pays to a QZION address with 0x02 script and +39 fee", () => {
  const recipient = generateQzionWallet();
  const legacy = walletFromSecretKey("11".repeat(32));
  try {
    const legacyRecipient = "zion1m6v887k5z56335t8r6m655f0k468h4m6k3n63p2";
    const qzionBuild = buildAndSign({
      utxos: [{ tx_hash: "ab".repeat(32), output_index: 0, amount: "10000000" }],
      to: recipient.address,
      amount: 1_000_000n,
      changeAddress: legacy.address,
      secretKeyHex: legacy.secretKey,
      publicKeyHex: legacy.publicKey,
    });
    assert.equal(qzionBuild.transaction.inputs[0].script.length, 96);
    assert.equal(qzionBuild.transaction.inputs[0].witness, undefined);
    assert.deepEqual(
      qzionBuild.transaction.outputs[0].script,
      Array.from(hybridOutputScriptFromAddress(recipient.address)),
    );
    assert.equal(qzionBuild.transaction.outputs[0].script[0], 0x02);
    assert.equal(qzionBuild.transaction.outputs[1].script.length, 0);
    assert.equal(qzionBuild.fee, minimumFeeForSize(estimateTxSize(1, 2) + 39));
    assert.equal(qzionBuild.txId, transactionId(qzionBuild.transaction));

    const legacyBuild = buildAndSign({
      utxos: [{ tx_hash: "ab".repeat(32), output_index: 0, amount: "10000000" }],
      to: legacyRecipient,
      amount: 1_000_000n,
      changeAddress: legacy.address,
      secretKeyHex: legacy.secretKey,
      publicKeyHex: legacy.publicKey,
    });
    assert.equal(legacyBuild.transaction.outputs[0].script.length, 0);
    assert.equal(legacyBuild.fee, minimumFeeForSize(estimateTxSize(1, 2)));

    assert.throws(
      () =>
        buildAndSign({
          utxos: [{ tx_hash: "ab".repeat(32), output_index: 0, amount: "10000000" }],
          to: "zpq1m87" + "0".repeat(59),
          amount: 1_000_000n,
          changeAddress: legacy.address,
          secretKeyHex: legacy.secretKey,
          publicKeyHex: legacy.publicKey,
        }),
      /invalid_recipient_address/,
    );
  } finally {
    recipient.wipe();
  }
});

test("buildAndSignHybridConsolidation merges UTXOs into one own QZION output", () => {
  const source = generateQzionWallet();
  try {
    const wallet = walletFromSecretAuto(source.mnemonic!);
    const utxos = [
      { tx_hash: "ab".repeat(32), output_index: 0, amount: "10000000" },
      { tx_hash: "cd".repeat(32), output_index: 1, amount: "5000000" },
      { tx_hash: "ef".repeat(32), output_index: 2, amount: "2000000" },
    ];
    const memo = "CONSOLIDATE";
    const built = buildAndSignHybridConsolidation({
      wallet,
      utxos,
      maxInputs: 4,
      memo,
    });
    assert.equal(built.inputCount, 3);
    assert.equal(built.transaction.inputs.length, 3);
    assert.equal(built.transaction.outputs.length, 1);
    assert.equal(built.transaction.outputs[0].address.encoded, source.address);
    assert.deepEqual(
      built.transaction.outputs[0].script,
      Array.from(hybridOutputScriptFromPublicKey(hexToBytes(source.publicKey), 65, "mainnet")),
    );
    const expectedFee = minimumFeeForSize(
      estimateTxSize(3, 1) + 3 * 5363 + 39 + new TextEncoder().encode(memo).length,
    );
    assert.equal(built.fee, expectedFee);
    assert.equal(BigInt(built.transaction.outputs[0].amount), 17_000_000n - expectedFee);
    assert.equal(built.change, 0n);
    assert.equal(built.txId, transactionId(built.transaction));
    assert.equal(built.transaction.inputs[0].witness?.length, 5363);
    assert.ok(JSON.stringify(transactionToRpcPayload(built.transaction)).length <= 100_000);
    const decoded = decodeWitness(built.transaction.inputs[0].witness!);
    assert.equal(hybridPqcVerifyRaw(decoded.publicKey, signingHash(built.transaction), decoded.signature), true);

    assert.throws(
      () => buildAndSignHybridConsolidation({ wallet, utxos: [utxos[0]] }),
      /insufficient_utxos_for_consolidation/,
    );
    wallet.wipe();
  } finally {
    source.wipe();
  }
});

test("buildAndSignHybrid rejects insufficient funds and invalid recipients", () => {
  const source = generateQzionWallet();
  try {
    const secretWallet = walletFromSecretAuto(source.mnemonic!);
    assert.throws(
      () =>
        buildAndSignHybrid({
          wallet: secretWallet,
          utxos: [{ tx_hash: "ab".repeat(32), output_index: 0, amount: "500000" }],
          to: "zion1m6v887k5z56335t8r6m655f0k468h4m6k3n63p2",
          amount: 1_000_000n,
          changeAddress: source.address,
        }),
      (err: unknown) => err instanceof InsufficientFundsError,
    );
    assert.throws(
      () =>
        buildAndSignHybrid({
          wallet: secretWallet,
          utxos: [{ tx_hash: "ab".repeat(32), output_index: 0, amount: "10000000" }],
          to: "zpq1m87" + "0".repeat(59),
          amount: 1_000_000n,
          changeAddress: source.address,
        }),
      /invalid_recipient_address/,
    );
    assert.throws(
      () =>
        buildAndSignHybrid({
          wallet: secretWallet,
          utxos: [{ tx_hash: "ab".repeat(32), output_index: 0, amount: "10000000" }],
          to: "zion1m6v887k5z56335t8r6m655f0k468h4m6k3n63p2",
          amount: 1_000_000n,
          changeAddress: "zion1dsfsdf",
        }),
      /invalid_change_address/,
    );
  } finally {
    source.wipe();
  }
});
