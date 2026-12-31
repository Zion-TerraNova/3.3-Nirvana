/**
 * Testy atomického zápisu a výchozí mining konfigurace (F9c).
 */

import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import { writeFileAtomic } from '../src/shared/atomic';
import { MiningConfigStore, defaultMiningConfig, publicConfigSanitize } from '../src/mining/config-store';
import { EDITIONS } from '../src/shared/contract';

function withTemp(fn: (dir: string) => void): void {
  const dir = mkdtempSync(join(tmpdir(), 'zion-atomic-'));
  try {
    fn(dir);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

test('writeFileAtomic: přepíše existující soubor celý (žádný zbytek)', () => {
  withTemp((dir) => {
    const file = join(dir, 'x.json');
    writeFileSync(file, 'a'.repeat(5000));
    writeFileAtomic(file, '{"ok":true}');
    assert.equal(readFileSync(file, 'utf8'), '{"ok":true}');
    // mode 600 (secret-bearing files)
    if (process.platform !== 'win32') {
      assert.equal(statSync(file).mode & 0o777, 0o600);
    }
  });
});

test('writeFileAtomic: vytvoří i chybějící adresář', () => {
  withTemp((dir) => {
    const file = join(dir, 'nested', 'deep', 'state.json');
    writeFileAtomic(file, '{"n":1}');
    assert.equal(JSON.parse(readFileSync(file, 'utf8')).n, 1);
  });
});

test('defaultMiningConfig(public): 3 streamy, žádný stream 4, router off', () => {
  const cfg = defaultMiningConfig({
    edition: EDITIONS.public,
    walletAddress: 'zion1test',
    workerName: 'desktop',
    gpuAvailable: true,
    threads: 4,
    gpuCoins: ['QTU', 'ZANO'],
  });
  assert.deepEqual(
    cfg.streams.map((s) => s.id),
    ['zion', 'gpu', 'cpu'],
  );
  assert.equal(cfg.streams.find((s) => s.id === 'gpu')?.coin, 'QTU');
  assert.equal(cfg.autonomous, false);
  assert.equal(cfg.poolAddr, EDITIONS.public.defaultPool);
});

test('defaultMiningConfig(public, bez GPU): GPU stream vypnutý', () => {
  const cfg = defaultMiningConfig({
    edition: EDITIONS.public,
    walletAddress: 'zion1test',
    workerName: 'desktop',
    gpuAvailable: false,
    threads: 4,
  });
  assert.equal(cfg.streams.find((s) => s.id === 'gpu')?.enabled, false);
  assert.equal(cfg.streams.find((s) => s.id === 'cpu')?.enabled, true);
});

test('MiningConfigStore: uloží a přečte; rozbitý JSON spadne na defaults', () => {
  withTemp((dir) => {
    const file = join(dir, 'mining.json');
    const defaults = () =>
      defaultMiningConfig({
        edition: EDITIONS.vip,
        walletAddress: 'zion1test',
        workerName: 'desktop',
        gpuAvailable: true,
        threads: 8,
      });
    const store = new MiningConfigStore(file, defaults);
    const cfg = { ...defaults(), threads: 2, workerName: 'rig-1' };
    store.save(cfg);
    const loaded = store.load();
    assert.equal(loaded.threads, 2);
    assert.equal(loaded.workerName, 'rig-1');

    writeFileSync(file, '{ rozbité');
    const fallback = store.load();
    assert.equal(fallback.threads, 8, 'defaults se použijí');
  });
});

test('Public lock: staré/custom hodnoty v mining.json se zahodí na kanonické', () => {
  withTemp((dir) => {
    const file = join(dir, 'mining.json');
    const defaults = () =>
      defaultMiningConfig({
        edition: EDITIONS.public,
        walletAddress: 'zion1test',
        workerName: 'host-1',
        gpuAvailable: true,
        threads: 6,
      });
    const store = new MiningConfigStore(file, defaults, publicConfigSanitize(EDITIONS.public));

    // Simuluj uživatele, který si v rané verzi nastavil vlastní pool,
    // pin GPU, vypnul ZION stream a zvolil špatný backend.
    const tampered = {
      ...defaults(),
      poolAddr: 'evil.example.com:3333',
      gpuBackend: 'cuda' as const,
      gpuDevices: ['gpu0'],
      threads: 1,
      workerName: 'custom-name',
      streams: [
        { id: 'zion' as const, coin: 'ZION', enabled: false },
        { id: 'gpu' as const, coin: 'KAS', enabled: true },
        { id: 'cpu' as const, coin: 'ALPH', enabled: true },
      ],
      autonomous: true,
      gpuStrikes: { gpu9: 2 },
      gpuQuarantine: { gpu9: 123 },
    };
    store.save(tampered);

    const loaded = store.load();
    assert.equal(loaded.poolAddr, EDITIONS.public.defaultPool, 'pool je vždy kanonický');
    assert.equal(loaded.gpuBackend, 'auto');
    assert.equal(loaded.gpuDevices, null, 'pin GPU se zahodí');
    assert.equal(loaded.threads, 6, 'threads ze defaults (hardware)');
    assert.equal(loaded.workerName, 'host-1');
    assert.equal(loaded.autonomous, false);
    assert.equal(loaded.streams.find((s) => s.id === 'zion')?.enabled, true, 'ZION nejde vypnout');
    assert.equal(loaded.streams.find((s) => s.id === 'gpu')?.coin, 'QTU');
    assert.equal(loaded.streams.find((s) => s.id === 'cpu')?.coin, 'VRSC');
    // Interní stavy zůstávají (nejsou to config).
    assert.deepEqual(loaded.gpuStrikes, { gpu9: 2 });
    assert.deepEqual(loaded.gpuQuarantine, { gpu9: 123 });
  });
});
