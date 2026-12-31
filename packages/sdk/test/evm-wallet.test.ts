/**
 * EVM wallet — derivace adresy a podpis zprávy (non-custodial scope).
 *
 *   npm test -w @zion/sdk
 *
 * Money-path guard: `sendTransaction`/`sendToken` nesmí v SDK existovat,
 * dokud nedojde 👤 sign-off + paritní běh (SDK-PARITY-MATRIX fáze C).
 */

import assert from "node:assert/strict";
import { test } from "node:test";
import { HDNodeWallet, Mnemonic, Wallet, verifyMessage } from "ethers";

import { EvmWallet } from "../src/evm-wallet";

// Veřejný testovací klíč (hardhat default) — není reálná peněženka.
const TEST_PK = "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";
const TEST_MNEMONIC = "test test test test test test test test test test test junk";
const TEST_PATH = "m/44'/60'/0'/0/0";
// rpcUrl se v offline testech nikdy nepoužije (žádný network call).
const RPC = "http://127.0.0.1:1";

test("fromMnemonic derivuje stejnou adresu jako přímý ethers HDNodeWallet", () => {
  const w = EvmWallet.fromMnemonic(TEST_MNEMONIC, TEST_PATH, RPC);
  const hd = HDNodeWallet.fromMnemonic(Mnemonic.fromPhrase(TEST_MNEMONIC), TEST_PATH);
  assert.equal(w.address, new Wallet(hd.privateKey).address);
  assert.match(w.address, /^0x[0-9a-fA-F]{40}$/);
});

test("fromPrivateKey nastaví checksummed adresu", () => {
  const w = EvmWallet.fromPrivateKey(TEST_PK, RPC);
  assert.equal(w.address, "0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266");
});

test("signMessage vyrobí EIP-191 podpis ověřitelný přes ethers", async () => {
  const w = EvmWallet.fromPrivateKey(TEST_PK, RPC);
  const msg = "Přihlásit se do ZION";
  const sig = await w.signMessage(msg);
  assert.equal(verifyMessage(msg, sig), w.address);
});

test("money-path guard: send* metody v SDK nejsou", () => {
  const w = EvmWallet.fromPrivateKey(TEST_PK, RPC);
  assert.equal((w as unknown as Record<string, unknown>).sendTransaction, undefined);
  assert.equal((w as unknown as Record<string, unknown>).sendToken, undefined);
});
