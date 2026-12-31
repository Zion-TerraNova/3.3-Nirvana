import assert from "node:assert/strict";
import { test } from "node:test";

import {
  claimMigration,
  getChallenge,
  getMigrationSeed,
  requestMigrationClaimChallenge,
  type ZisAuthChallengePurpose,
} from "../src/zis-client";

async function captureChallengeRequest(
  purpose?: ZisAuthChallengePurpose,
): Promise<{ url: string; body: Record<string, unknown> }> {
  const originalFetch = globalThis.fetch;
  let captured: { url: string; body: Record<string, unknown> } | undefined;
  globalThis.fetch = (async (input: string | URL | Request, init?: RequestInit) => {
    captured = {
      url: String(input),
      body: JSON.parse(String(init?.body)) as Record<string, unknown>,
    };
    return new Response(JSON.stringify({
      challenge: "challenge-1",
      chainType: "solana",
      purpose: purpose ?? "login",
      expiresInMs: 300_000,
    }), {
      status: 200,
      headers: { "Content-Type": "application/json" },
    });
  }) as typeof fetch;

  try {
    await getChallenge("solana-address", "solana", {
      baseUrl: "https://identity.test",
      purpose,
    });
  } finally {
    globalThis.fetch = originalFetch;
  }

  assert.ok(captured, "fetch must be called");
  return captured;
}

test("getChallenge preserves the anonymous login request by default", async () => {
  const request = await captureChallengeRequest();
  assert.equal(request.url, "https://identity.test/api/auth/challenge");
  assert.deepEqual(request.body, {
    address: "solana-address",
    chainType: "solana",
  });
});

for (const purpose of ["link", "delete"] as const) {
  test(`getChallenge sends the ${purpose} security purpose`, async () => {
    const request = await captureChallengeRequest(purpose);
    assert.deepEqual(request.body, {
      address: "solana-address",
      chainType: "solana",
      purpose,
    });
  });
}

test("migration claim challenge binds order and fresh target address", async () => {
  const originalFetch = globalThis.fetch;
  let captured: Record<string, unknown> | undefined;
  globalThis.fetch = (async (input: string | URL | Request, init?: RequestInit) => {
    captured = JSON.parse(String(init?.body)) as Record<string, unknown>;
    return new Response(
      JSON.stringify({
        challenge: "challenge-claim",
        chainType: "zion-l1",
        purpose: "claim",
        expiresInMs: 300_000,
      }),
      { status: 200, headers: { "Content-Type": "application/json" } },
    );
  }) as typeof fetch;

  try {
    await requestMigrationClaimChallenge(
      "zion1old",
      "ORD-1",
      "zpq1m65fresh",
      { baseUrl: "https://identity.test" },
    );
  } finally {
    globalThis.fetch = originalFetch;
  }

  assert.deepEqual(captured, {
    address: "zion1old",
    chainType: "zion-l1",
    purpose: "claim",
    orderId: "ORD-1",
    targetAddress: "zpq1m65fresh",
  });
});

test("claimMigration posts the old-key proof + step-up and getMigrationSeed encodes the token", async () => {
  const originalFetch = globalThis.fetch;
  const calls: Array<{ url: string; init?: RequestInit }> = [];
  globalThis.fetch = (async (input: string | URL | Request, init?: RequestInit) => {
    calls.push({ url: String(input), init });
    if (String(input).includes("/api/migration/claim?token=")) {
      return new Response(JSON.stringify({
        orderId: "ORD-1",
        oldAddress: "zion1old",
        targetAddress: "zpq1m65fresh",
        status: "seed_delivered",
        seed: "test test test test test test test test test test test test",
      }), { status: 200, headers: { "Content-Type": "application/json" } });
    }
    return new Response(JSON.stringify({
      claimId: "claim-1", status: "claimed", tokenIssued: true, expiresInMs: 3600000,
    }), { status: 200, headers: { "Content-Type": "application/json" } });
  }) as typeof fetch;

  try {
    const claimed = await claimMigration({
      orderId: "ORD-1",
      oldAddress: "zion1old",
      targetAddress: "zpq1m65fresh",
      signature: "ab".repeat(64),
      publicKey: "cd".repeat(32),
      stepUp: { kind: "fresh-session", token: "bootstrap-token-123456" },
    }, { baseUrl: "https://identity.test", cookieHeader: "zion_session=abc" });
    assert.equal(claimed.claimId, "claim-1");
    assert.equal(claimed.tokenIssued, true);

    const seed = await getMigrationSeed("zism_test+/=", {
      baseUrl: "https://identity.test",
      cookieHeader: "zion_session=abc",
    });
    assert.equal(seed.status, "seed_delivered");
    assert.ok(seed.seed);
  } finally {
    globalThis.fetch = originalFetch;
  }

  assert.equal(calls.length, 2);
  assert.equal(calls[0].url, "https://identity.test/api/migration/claim");
  assert.equal(calls[0].init?.method, "POST");
  assert.equal((calls[0].init?.headers as Record<string, string>).Cookie, "zion_session=abc");
  assert.deepEqual(JSON.parse(String(calls[0].init?.body)), {
    orderId: "ORD-1",
    oldAddress: "zion1old",
    targetAddress: "zpq1m65fresh",
    signature: "ab".repeat(64),
    publicKey: "cd".repeat(32),
    stepUp: { kind: "fresh-session", token: "bootstrap-token-123456" },
  });
  assert.equal(
    calls[1].url,
    "https://identity.test/api/migration/claim?token=zism_test%2B%2F%3D",
  );
  assert.equal(calls[1].init?.method, "GET");
});
