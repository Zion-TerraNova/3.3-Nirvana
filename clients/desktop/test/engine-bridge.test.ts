/**
 * Most ZionEngine ↔ desktop miner (D-103) — čisté testy bez Electronu.
 */

import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';

import { buildBridgeState, type BridgeStateSource } from '../src/main/engine-bridge';
import { classifyNavigation, engineHomeUrl, normalizeNativeTab, resolveEngineOrigin } from '../src/main/engine-window-policy';
import { IPC } from '../src/shared/contract';

const root = join(import.meta.dirname, '..');

function fakeSource(): BridgeStateSource {
  return {
    version: '3.3.8',
    edition: { edition: 'public' },
    miner: {},
    mining: {
      currentState: 'running',
      currentConfig: () => ({ walletAddress: 'zion1h57524j20334r0m4s8l545c7k0e695j4h5727m7', poolAddr: 'stratum.zionterranova.com:8444', workerName: 'rig' }),
    },
    wallets: { list: () => [{ id: 'w1', label: 'hlavní', address: 'zion1h57524j20334r0m4s8l545c7k0e695j4h5727m7' }] },
    snapshot: {
      current: {
        reachable: true,
        uptimeSec: 42,
        totalHashrate: 70_120_000,
        streams: [
          { id: 0, coin: 'ZION', algo: 'ekam_deeksha', hashrate: 120_000, accepted: 10, rejected: 1, pool: 'p', wallet: 'zion1h57524j20334r0m4s8l545c7k0e695j4h5727m7' },
          { id: 1, coin: 'QTU', algo: 'quantus', hashrate: 70_000_000, accepted: 5, rejected: 0, pool: 'p', wallet: 'qz-address' },
        ],
      },
    },
    hardware: { current: { devices: [{ name: 'GTX 1070 Ti', vramMb: 8192 }] } },
    settings: { load: () => ({ theme: 'parchment', language: 'cs' }) },
    session: { has: () => true },
  };
}

test('buildBridgeState: lokální ZION hashrate, motiv a žádné tajemství v payloadu', async () => {
  const st = await buildBridgeState(fakeSource());
  assert.equal(st.platform, 'zion-desktop');
  assert.equal(st.version, '3.3.8');
  assert.equal(st.stats.zionHashrate, 120_000, 'QTU 70 MH/s se nesmí započíst do ZION hashrate');
  assert.equal(st.stats.totalHashrate, 70_120_000);
  assert.equal(st.theme, 'parchment');
  assert.equal(st.zisLoggedIn, true);
  assert.equal(st.node.running, false);
  const serialized = JSON.stringify(st);
  assert.doesNotMatch(serialized, /mnemonic|secretKey|privateKey|seed|x-admin-token|licenceKey/i);
});

test('engine-window-policy: oasis. in-place, apex onboard + subdomény in-app, externí prohlížeč, file/javascript blokováno', () => {
  const origin = 'https://oasis.zionterranova.com';
  assert.equal(classifyNavigation('https://oasis.zionterranova.com/oasis', origin).kind, 'in-place');
  assert.equal(classifyNavigation('https://zionterranova.com/intro', origin).kind, 'app-window');
  assert.equal(classifyNavigation('https://app.zionterranova.com/download', origin).kind, 'app-window');
  assert.equal(classifyNavigation('https://pool.zionterranova.com/', origin).kind, 'app-window');
  assert.equal(classifyNavigation('https://github.com/Zion-TerraNova/3.3-Nirvana/releases/download/v3.3.11-desktop/a.exe', origin).kind, 'external');
  assert.equal(classifyNavigation('https://evil.example.com/', origin).kind, 'external');
  assert.equal(classifyNavigation('file:///etc/passwd', origin).kind, 'block');
  assert.equal(classifyNavigation('javascript:alert(1)', origin).kind, 'block');

  assert.equal(resolveEngineOrigin('http://evil.example.com', true), origin);
  assert.equal(resolveEngineOrigin('http://127.0.0.1:3105', false), 'http://127.0.0.1:3105');
  assert.equal(engineHomeUrl(origin, 'public'), 'https://oasis.zionterranova.com/?client=desktop&edition=public');
  assert.equal(normalizeNativeTab('wallet'), 'wallet');
  assert.equal(normalizeNativeTab('javascript:alert(1)'), 'dash');
  assert.equal(normalizeNativeTab('../../etc'), 'dash');
});

test('preload window.zionMiner je skutečně zúžený a main registruje všechny kanály', () => {
  const bridgePreload = readFileSync(join(root, 'src/preload/engine-bridge.ts'), 'utf8');
  const mainIpc = readFileSync(join(root, 'src/main/ipc.ts'), 'utf8');
  const mainIndex = readFileSync(join(root, 'src/main/index.ts'), 'utf8');

  assert.match(bridgePreload, /contextBridge\.exposeInMainWorld\('zionMiner'/);
  assert.doesNotMatch(bridgePreload, /exposeInMainWorld\('zion'/);
  for (const forbidden of ['walletSend', 'walletRevealSeed', 'walletImport', 'licenceSet', 'updateInstall']) {
    assert.doesNotMatch(bridgePreload, new RegExp(forbidden), `preload nesmí vystavovat ${forbidden}`);
  }
  // Main musí registrovat všech 7 bridge kanálů (missingHandlers fail-fast).
  for (const key of ['engineStateGet', 'engineStartMining', 'engineStopMining', 'engineOpenNative', 'engineBackToEngine', 'engineRetry', 'engineThemeSet']) {
    assert.match(mainIpc, new RegExp(`\\[IPC\\.${key}\\]:`), `chybí handler IPC.${key}`);
    assert.equal(typeof IPC[key as keyof typeof IPC], 'string');
  }
  // Hlavní okno má sandbox:true a preload engine-bridge.cjs.
  assert.match(mainIndex, /preload: join\(__dirname, '\.\.\/preload\/engine-bridge\.cjs'\)/);
  assert.match(mainIndex, /sandbox: true/);
  assert.match(mainIndex, /engine-offline\.html/);
});
