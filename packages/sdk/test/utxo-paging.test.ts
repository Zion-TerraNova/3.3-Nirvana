/**
 * Test stránkovaného sběru UTXO — port `utxo-paging.ts`.
 *
 *   npm test -w @zion/sdk
 *
 * Scénář payout walletu: tisíce malých UTXO, send musí zastavit dřív, než
 * stáhne celou sadu — `covered`/`exhausted` řídí smyčku volající strany.
 */

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  amountToFlowers,
  UtxoCollector,
  UTXO_PAGE_SIZE,
} from "../src/utxo-paging";
import { minimumFee } from "../src/tx";

const ADDR = "zion1s27490u7n823g098w42077h8f2n824w0y75w0s3";

function utxo(amount: number, seed: number) {
  return {
    tx_hash: seed.toString(16).padStart(64, "0"),
    output_index: 0,
    amount,
    vout: 0,
  };
}

test("amountToFlowers: bigint/string/number/edge", () => {
  assert.equal(amountToFlowers(123n), 123n);
  assert.equal(amountToFlowers("456"), 456n);
  assert.equal(amountToFlowers(789), 789n);
  assert.equal(amountToFlowers("0.5"), 0n); // trunc, jako ve 3.2
  assert.equal(amountToFlowers("abc"), 0n);
  assert.equal(amountToFlowers(undefined), 0n);
  assert.equal(amountToFlowers(-3), 0n);
});

test("dedup podle tx_hash:output_index + coverage dle top-N", () => {
  const c = new UtxoCollector(ADDR, 1_000n, 5, 10);

  // Stránka 1: 3 UTXO po 400 — topSum 1200, fee pro 3 in/2 out = 568 ⇒ 1568 > 1200
  const r1 = c.addPage([utxo(400, 1), utxo(400, 2), utxo(400, 3)], 10);
  assert.equal(r1.covered, false);
  assert.equal(r1.exhausted, true); // 3 < pageSize 10
  assert.equal(c.list().length, 3);

  // Duplikát seed=1 → ignorován
  const r2 = c.addPage([utxo(400, 1), utxo(800, 4)], 10);
  assert.equal(c.list().length, 4);

  // top-3 = 800+400+400 = 1600 ≥ 1000+568 ⇒ covered
  assert.equal(r2.covered, true);
});

test("exhausted signály: prázdná stránka, krátká stránka, totalCount", () => {
  const c = new UtxoCollector(ADDR, 1n, 5, 2);
  // plná stránka (2 == pageSize), totalCount 4 → ne exhausted
  const r1 = c.addPage([utxo(10, 1), utxo(10, 2)], 4);
  assert.equal(r1.exhausted, false);
  // seen = 2+2 = 4 >= totalCount → exhausted i při plné stránce
  const r2 = c.addPage([utxo(10, 3), utxo(10, 4)], 4);
  assert.equal(r2.exhausted, true);

  const empty = new UtxoCollector(ADDR, 1n, 5, 2);
  assert.equal(empty.addPage([], 0).exhausted, true);
});

test("inputCap omezí top-N: velké UTXO mimo cap se nepočítají do coverage", () => {
  const c = new UtxoCollector(ADDR, 100n, 2, 10);
  // 3 UTXO, cap=2 → top-2 = 90+80 = 170; fee pro 2 in/2 out = 436 → 170 < 536
  const r = c.addPage([utxo(50, 1), utxo(90, 2), utxo(80, 3)], 3);
  assert.equal(r.covered, false);
  // fee bound odpovídá minimumFee(2, 2)
  assert.equal(minimumFee(2, 2), 436n);
});

test("řádky dostanou address a normalizované tx_hash/output_index", () => {
  const c = new UtxoCollector(ADDR, 1n, 5, 10);
  c.addPage(
    [
      { txid: "ab".repeat(32), vout: 3, amount: "10" }, // alternativní klíče
      { tx_hash: "cd".repeat(32), output_index: 1, amount: 20 },
    ],
    2,
  );
  const rows = c.list();
  assert.equal(rows.length, 2);
  assert.equal(rows[0].tx_hash, "ab".repeat(32));
  assert.equal(rows[0].output_index, 3);
  assert.equal(rows[0].address, ADDR);
  assert.equal(rows[1].tx_hash, "cd".repeat(32));
});

test("UTXO_PAGE_SIZE default = 2000", () => {
  assert.equal(UTXO_PAGE_SIZE, 2000);
});
