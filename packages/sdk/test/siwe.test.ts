/**
 * SIWE (EIP-4361) — Stavba a verifikace přihlašovací zprávy pro ZIS.
 *
 *   npm test -w @zion/sdk
 *
 * Auth flow, ne money-path: podpis se ověřuje proti Ethereum adrese.
 * Testy kryjí formát zprávy, roundtrip sign→verify a reject cizího
 * signataire / pozměněné zprávy.
 */

import assert from "node:assert/strict";
import { test } from "node:test";
import { Wallet } from "ethers";

import { SiweHelper } from "../src/siwe";

// Veřejný testovací klíč (hardhat default) — není reálná peněženka.
const TEST_PK = "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";

const FIELDS = {
  address: "0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266",
  chainId: 1,
  nonce: "abc123nonce",
  domain: "zionterranova.com",
  uri: "https://zionterranova.com/auth/siwe",
};

test("createMessage postaví EIP-4361 formát", () => {
  const msg = SiweHelper.createMessage(
    FIELDS.address, FIELDS.chainId, FIELDS.nonce, FIELDS.domain, FIELDS.uri,
    { issuedAt: "2026-11-22T00:00:00.000Z", statement: "Přihlásit se do ZIS" },
  );
  assert.ok(msg.includes(`${FIELDS.domain} wants you to sign in with your Ethereum account:`));
  assert.ok(msg.includes(FIELDS.address));
  assert.ok(msg.includes("Přihlásit se do ZIS"));
  assert.ok(msg.includes(`URI: ${FIELDS.uri}`));
  assert.ok(msg.includes("Version: 1"));
  assert.ok(msg.includes(`Chain ID: ${FIELDS.chainId}`));
  assert.ok(msg.includes(`Nonce: ${FIELDS.nonce}`));
  assert.ok(msg.includes("Issued At: 2026-11-22T00:00:00.000Z"));
});

test("createMessage přidá expiration/requestId/resources", () => {
  const msg = SiweHelper.createMessage(
    FIELDS.address, 8453, "n2", "app.example", "https://app.example",
    {
      expirationTime: "2026-11-23T00:00:00.000Z",
      requestId: "req-9",
      resources: ["https://zionterranova.com/tos"],
    },
  );
  assert.ok(msg.includes("Expiration Time: 2026-11-23T00:00:00.000Z"));
  assert.ok(msg.includes("Request ID: req-9"));
  assert.ok(msg.includes("Resources:\n- https://zionterranova.com/tos"));
});

test("verifyMessage roundtrip: sign → verify", async () => {
  const wallet = new Wallet(TEST_PK);
  const msg = SiweHelper.createMessage(
    wallet.address, 1, "nonce-1", "zionterranova.com", "https://zionterranova.com",
  );
  const sig = await wallet.signMessage(msg);
  assert.equal(SiweHelper.verifyMessage(msg, sig, wallet.address), true);
});

test("verifyMessage odmítne cizí adresu a padělaný podpis", async () => {
  const wallet = new Wallet(TEST_PK);
  const other = Wallet.createRandom();
  const msg = SiweHelper.createMessage(
    wallet.address, 1, "nonce-1", "zionterranova.com", "https://zionterranova.com",
  );
  const sig = await wallet.signMessage(msg);
  assert.equal(SiweHelper.verifyMessage(msg, sig, other.address), false);
  assert.equal(SiweHelper.verifyMessage(msg + " tampered", sig, wallet.address), false);
  assert.equal(SiweHelper.verifyMessage(msg, "0xdeadbeef", wallet.address), false);
});
