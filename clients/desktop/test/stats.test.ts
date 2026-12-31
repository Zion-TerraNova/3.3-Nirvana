/**
 * Testy čtení statistik mineru (F9c) — bez sítě i Electronu.
 */

import test from 'node:test';
import assert from 'node:assert/strict';
import {
  acceptRate,
  EMPTY_SNAPSHOT,
  formatHashrate,
  parseMinerApi,
  parseMinerMetrics,
} from '../src/mining/stats';

/** Reálný tvar `GET /` z `--api-enable` (SRBMiner shape). */
const API_JSON = JSON.stringify({
  rig_name: 'desktop',
  miner_version: '3.2.0',
  build_id: 'f5ca23a9b',
  mining_time: 3725,
  total_cpu_workers: 1,
  total_gpu_workers: 1,
  total_workers: 2,
  gpu_devices: [{ id: 0, device: 'gpu0', vendor: 'apple', model: 'Apple M1' }],
  algorithms: [
    {
      id: 0,
      name: 'ekam_deeksha',
      coin: '',
      pool: { pool: 'stratum.zionterranova.com:8444', wallet: 'zion1test', uptime: 3725 },
      shares: { total: 12, accepted: 11, rejected: 1, avg_find_time: 300 },
      hashrate: { '1min': 125000, gpu: { gpu0: 125000, total: 125000 }, cpu: { total: 0 } },
    },
    {
      id: 2,
      name: 'qpow-poseidon2',
      coin: 'QTU',
      pool: { pool: 'stratum.zionterranova.com:8444', wallet: 'zion1test', uptime: 3725 },
      shares: { total: 3, accepted: 3, rejected: 0 },
      hashrate: { '1min': 75000, gpu: { total: 75000 }, cpu: { total: 0 } },
    },
  ],
});

const METRICS = `# HELP zion_miner_hash_rate Hash rate in hashes per second.
# TYPE zion_miner_hash_rate gauge
zion_miner_hash_rate{pool="p",coin="ZION"} 1200.5
zion_miner_hash_rate{pool="p",coin="QTU"} 800.5
# TYPE zion_miner_shares_accepted counter
zion_miner_shares_accepted{pool="p",coin="ZION"} 10
zion_miner_shares_accepted{pool="p",coin="QTU"} 2
zion_miner_shares_rejected{pool="p",coin="ZION"} 1
`;

test('parseMinerApi: streamy, hashrate, shares, zařízení', () => {
  const snap = parseMinerApi(API_JSON)!;
  assert.ok(snap);
  assert.equal(snap.reachable, true);
  assert.equal(snap.rigName, 'desktop');
  assert.equal(snap.uptimeSec, 3725);
  assert.equal(snap.streams.length, 2);
  assert.equal(snap.streams[0].algo, 'ekam_deeksha');
  assert.equal(snap.streams[1].coin, 'QTU');
  assert.equal(snap.totalHashrate, 200000);
  assert.equal(snap.devices[0].model, 'Apple M1');
});

test('parseMinerApi: rozbitý JSON = null (volající drží last-good)', () => {
  assert.equal(parseMinerApi('{ not json'), null);
  assert.equal(parseMinerApi(''), null);
});

test('parseMinerMetrics: součty přes labely + accept rate', () => {
  const snap = parseMinerMetrics(METRICS)!;
  assert.ok(snap);
  assert.equal(snap.totalHashrate, 2001);
  const accepted = snap.streams.reduce((s, x) => s + x.accepted, 0);
  const rejected = snap.streams.reduce((s, x) => s + x.rejected, 0);
  assert.equal(accepted, 12);
  assert.equal(rejected, 1);
  assert.ok(Math.abs((acceptRate(snap) ?? 0) - (12 / 13) * 100) < 1e-6);
});

test('parseMinerMetrics: cizí text (bez zion_miner_) = null', () => {
  assert.equal(parseMinerMetrics('http_requests_total 5'), null);
});

test('acceptRate: bez share = null (ne 0 %)', () => {
  assert.equal(acceptRate(EMPTY_SNAPSHOT), null);
});

test('formatHashrate: jednotky a zaokrouhlení', () => {
  assert.equal(formatHashrate(0), '0 H/s');
  assert.equal(formatHashrate(999), '999 H/s');
  assert.equal(formatHashrate(125000), '125 kH/s');
  assert.equal(formatHashrate(2_500_000), '2.50 MH/s');
  assert.equal(formatHashrate(15_000_000_000), '15.0 GH/s');
});
