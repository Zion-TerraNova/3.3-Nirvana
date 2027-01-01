import assert from "node:assert/strict";
import test from "node:test";

import { ZION_LINKS, canonicalGateUrl } from "../src/links.ts";

test("canonical engine game zones live on the engine origin (D-102, D-108)", () => {
  const engine = new URL(ZION_LINKS.engine);
  // Apex patří od D-108 onboardu; /oasis a /nirvana tam vracejí 404.
  assert.equal(engine.host, "oasis.zionterranova.com");
  for (const [key, expectedPath] of [
    ["engineOasis", "/oasis"],
    ["engineNirvana", "/nirvana"],
  ] as const) {
    const url = new URL(ZION_LINKS[key]);
    assert.equal(url.origin, engine.origin, `${key} must resolve on the engine host`);
    assert.equal(url.pathname, expectedPath, `${key} must target the native in-engine zone`);
    assert.equal(url.search, "", `${key} must not carry query parameters`);
  }
  assert.notEqual(ZION_LINKS.engineOasis, ZION_LINKS.engineNirvana);
});

test("legacy gate apex root still canonicalises to the onboard gate", () => {
  assert.equal(canonicalGateUrl(""), ZION_LINKS.onboard);
  assert.equal(canonicalGateUrl("/"), "/");
  assert.equal(canonicalGateUrl("https://zionterranova.com/"), ZION_LINKS.onboard);
  assert.equal(canonicalGateUrl("https://www.zionterranova.com"), ZION_LINKS.onboard);
  // Native engine zones are never redirected to the content gate.
  assert.equal(canonicalGateUrl(ZION_LINKS.engineOasis), ZION_LINKS.engineOasis);
  assert.equal(canonicalGateUrl(ZION_LINKS.engineNirvana), ZION_LINKS.engineNirvana);
});
