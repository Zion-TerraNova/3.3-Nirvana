import { test } from "node:test";
import assert from "node:assert/strict";

import {
  deriveHybridPqcKeypairFromMasterSeed,
  isQzionAddress,
  isValidPqcAddress,
} from "../src/index";

const LEGACY = "zion1s0t7f8q680t4h6v7g240p4k7g2s0a4z8g3cc5h5";
const HYBRID_65 = "zpq1m65a20y3zaqnnjrmkgdg5us5pvgsdtzdw36zeh45un9r6ecx8ja7dk04tsv3x9";
// Stejná síť, ale schéma 87 (= 0x01) — mainnet ho D-090 fail-closed odmítá.
const HYBRID_87 = deriveHybridPqcKeypairFromMasterSeed(
  new Uint8Array(32).fill(0x42),
  87,
  "mainnet",
).address;

test("isQzionAddress přijme legacy zion1 i mainnet hybrid zpq1m65", () => {
  assert.equal(isQzionAddress(LEGACY), true);
  assert.equal(isQzionAddress(HYBRID_65), true);
});

test("isQzionAddress odmítne schéma 87 a neplatný checksum", () => {
  assert.equal(isQzionAddress(HYBRID_87), false);
  assert.equal(isQzionAddress(HYBRID_65.slice(0, -1) + "0"), false);
  assert.equal(isQzionAddress(""), false);
  assert.equal(isQzionAddress("1abc"), false);
});

test("mainnet 65 only: platná 87 adresa je odmítnuta sdíleným helperem", () => {
  // isValidPqcAddress je nízká úroveň (scheme 65 i 87); sdílený helper je přísnější.
  assert.equal(isValidPqcAddress(HYBRID_87, "mainnet"), true);
  assert.equal(isQzionAddress(HYBRID_87), false);
  assert.equal(isValidPqcAddress(HYBRID_65), true);
  assert.equal(isQzionAddress(HYBRID_65), true);
});
