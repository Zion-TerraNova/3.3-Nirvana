/**
 * Hardware wallet třídy — registry, ensure-ready chybové stavy,
 * firmware-limitation stubby pro podpis.
 *
 *   npm test -w @zion/sdk
 *
 * Bez fyzických zařízení: testují se jen cesty, které nevyžadují
 * transport (connect/getAddress před connect, sign* stubby, HID registry).
 */

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  GenericHIDWallet,
  HIDWalletRegistry,
  type GenericAddressResult,
} from "../src/generic-hid-wallet";
import { LedgerWallet } from "../src/ledger-wallet";
import { TrezorWallet } from "../src/trezor-wallet";
import { deriveZionAddress } from "../src/wallet";

class FakeHIDWallet extends GenericHIDWallet {
  async connect(): Promise<void> {
    this.connected = true;
    this.deviceInfo = { vendorId: 0x1234, productId: 0x5678, productName: "FakeSigner" };
  }
  disconnect(): void {
    this.connected = false;
  }
  async getAddress(path = "m/44'/0'/0'", _verify = false): Promise<GenericAddressResult> {
    this.ensureReady();
    return { address: "zion1fake", publicKey: "ab".repeat(32), path };
  }
}

test("HIDWalletRegistry registruje, vytváří a vyjmenovává drivery", () => {
  HIDWalletRegistry.register("fake-signer", FakeHIDWallet);
  assert.ok(HIDWalletRegistry.list().includes("fake-signer"));
  const w = HIDWalletRegistry.create("fake-signer");
  assert.ok(w instanceof FakeHIDWallet);
  assert.throws(() => HIDWalletRegistry.create("nonexistent"), /No HID wallet driver/);
});

test("GenericHIDWallet: getAddress/verifyAddress vyžadují connect", async () => {
  const w = new FakeHIDWallet();
  await assert.rejects(() => w.getAddress(), /not connected/);
  await w.connect();
  const res = await w.getAddress("m/1'");
  assert.equal(res.address, "zion1fake");
  await w.verifyAddress(); // deleguje na getAddress(path, true)
  w.disconnect();
  await assert.rejects(() => w.getAddress(), /not connected/);
});

test("GenericHIDWallet: výchozí sign* metody odmítají", async () => {
  const w = new FakeHIDWallet();
  await w.connect();
  await assert.rejects(() => w.signTransaction(new Uint8Array(32)), /not implemented.*FakeSigner/);
  await assert.rejects(() => w.signMessage("msg"), /not implemented.*FakeSigner/);
});

test("TrezorWallet: getAddress/sign* před connect", async () => {
  const w = new TrezorWallet();
  await assert.rejects(() => w.getAddress(), /Trezor not connected/);
  await assert.rejects(() => w.signTransaction(new Uint8Array(32)), /firmware does not support Ed25519/);
  await assert.rejects(() => w.signMessage("msg"), /signMessage API only supports secp256k1/);
});

function ledgerWithPublicKey(publicKey: unknown): LedgerWallet {
  const wallet = new LedgerWallet();
  (wallet as unknown as { ada: unknown }).ada = {
    getPublicKey: async () => ({ publicKey }),
  };
  return wallet;
}

function trezorWithPublicKey(publicKey: unknown): TrezorWallet {
  const wallet = new TrezorWallet();
  const internal = wallet as unknown as {
    trezor: unknown;
    initPromise: Promise<void>;
  };
  internal.trezor = {
    getPublicKey: async () => ({
      success: true,
      payload: { publicKey, serializedPath: "m/44'/0'/0'" },
    }),
  };
  internal.initPromise = Promise.resolve();
  return wallet;
}

test("LedgerWallet: getAddress striktně odmítá public key jiné délky než 32 B", async () => {
  for (const publicKey of ["ab".repeat(31), "ab".repeat(33), "zz".repeat(32), "", null]) {
    await assert.rejects(
      () => ledgerWithPublicKey(publicKey).getAddress(),
      /invalid public key \(expected 32-byte Ed25519 hex\)/,
    );
  }

  const publicKey = "ab".repeat(32);
  const result = await ledgerWithPublicKey(publicKey).getAddress();
  assert.equal(result.publicKey, publicKey);
  assert.equal(result.address, deriveZionAddress(publicKey));
});

test("TrezorWallet: getAddress striktně odmítá public key jiné délky než 32 B", async () => {
  for (const publicKey of ["ab".repeat(31), "ab".repeat(33), "zz".repeat(32), "", null]) {
    await assert.rejects(
      () => trezorWithPublicKey(publicKey).getAddress(),
      /invalid public key \(expected 32-byte Ed25519 hex\)/,
    );
  }

  const publicKey = "cd".repeat(32);
  const result = await trezorWithPublicKey(publicKey).getAddress();
  assert.equal(result.publicKey, publicKey);
  assert.equal(result.address, deriveZionAddress(publicKey));
});

test("LedgerWallet: getAddress/sign* před connect", async () => {
  const w = new LedgerWallet();
  await assert.rejects(() => w.getAddress(), /Ledger not connected/);
  await assert.rejects(() => w.signTransaction(new Uint8Array(32)), /not yet supported/);
  await assert.rejects(() => w.signMessage("msg"), /not available/);
});
