/**
 * Testy mining orchestrace (F9c) — čisté moduly, bez Electronu.
 *
 *   npx tsx --test test/mining.test.ts
 */

import test from 'node:test';
import assert from 'node:assert/strict';
import { MinerSupervisor, parseMinerPids, vramFits, type VramBudget } from '../src/mining/supervisor';
import {
  MiningOrchestrator,
  type MiningConfig,
  type ConfigStore,
  type MinerInvocation,
} from '../src/mining/orchestrator';
import { GpuProbeCache, parseHardwareJson, parseHumanOutput } from '../src/mining/gpu-probe';
import { EDITIONS } from '../src/shared/contract';
import { buildInvocation, defaultPlan, PUBLIC_FIXED } from '../src/mining/streams';

/* ── helpers ───────────────────────────────────────────────────────── */

const VRAM_OK: VramBudget = { freeMib: 8192, dagMib: 2048, reserveMib: 1024 };
const VRAM_TIGHT: VramBudget = { freeMib: 2500, dagMib: 2048, reserveMib: 1024 };

function makeConfig(overrides: Partial<MiningConfig> = {}): MiningConfig {
  return {
    poolAddr: '127.0.0.1:8444',
    walletAddress: 'zion1test',
    workerName: 'desktop',
    threads: 4,
    gpuBackend: 'auto',
    gpuDevices: ['gpu0'],
    streams: [
      { id: 'zion', coin: 'ZION', enabled: true },
      { id: 'gpu', coin: 'QTU', enabled: true },
      { id: 'cpu', coin: 'VRSC', enabled: true },
    ],
    autonomous: true,
    ...overrides,
  };
}

function makeStore(initial?: MiningConfig): ConfigStore & { current: MiningConfig } {
  let current: MiningConfig = initial ?? makeConfig();
  return {
    get current() {
      return current;
    },
    load() {
      return current;
    },
    save(c: MiningConfig) {
      current = c;
    },
  };
}

/** Falešný supervisor — spawn jen zaznamenává, exit se spouští ručně. */
class FakeSupervisor extends MinerSupervisor {
  spawnCalls: Array<{ args: string[]; env: Record<string, string> }> = [];

  constructor() {
    super('/nonexistent/zion-miner', {});
  }

  private get wiredEvents(): { onExit?: (code: number | null, signal: NodeJS.Signals | null) => void } {
    // orchestrátor si zapíše svůj handler do events (private pole — jen testy)
    return (this as unknown as { events: { onExit?: (code: number | null, signal: NodeJS.Signals | null) => void } }).events;
  }

  spawn(args: readonly string[], env: NodeJS.ProcessEnv = {}): void {
    this.spawnCalls.push({ args: [...args], env: env as Record<string, string> });
  }

  stop(): Promise<void> {
    return Promise.resolve();
  }

  /** Simuluj pád procesu — volá handler, který si orchestrátor navěsil. */
  crash(code = 1): void {
    this.wiredEvents.onExit?.(code, null);
  }
}

/* ── supervisor ────────────────────────────────────────────────────── */

test('vramFits: volná VRAM stačí', () => {
  assert.equal(vramFits(VRAM_OK), true);
});

test('vramFits: DAG + rezerva se nevejde', () => {
  assert.equal(vramFits(VRAM_TIGHT), false);
});

/* ── orchestrátor ──────────────────────────────────────────────────── */

test('start: spawn s argumenty z configu', async () => {
  const sup = new FakeSupervisor();
  const store = makeStore();
  const orch = new MiningOrchestrator(sup, store, { vramBudget: () => VRAM_OK });
  const res = await orch.start();
  assert.equal(res.success, true);
  assert.equal(sup.spawnCalls.length, 1);
  assert.deepEqual(sup.spawnCalls[0].args.slice(0, 2), ['--pool', '127.0.0.1:8444']);
  assert.equal(orch.currentState, 'running');
});

test('start: invocation (edice) dodá args i env', async () => {
  const sup = new FakeSupervisor();
  const orch = new MiningOrchestrator(sup, makeStore(), {
    vramBudget: () => VRAM_OK,
    invocation: (): MinerInvocation => ({
      args: ['--pool', 'p', '--custom'],
      env: { ZION_AUTONOMOUS: '0' },
    }),
  });
  await orch.start();
  assert.deepEqual(sup.spawnCalls[0].args, ['--pool', 'p', '--custom']);
  assert.equal(sup.spawnCalls[0].env.ZION_AUTONOMOUS, '0');
});

test('start: odmítne dvojité spuštění (jeden miner na stroj)', async () => {
  const sup = new FakeSupervisor();
  const orch = new MiningOrchestrator(sup, makeStore(), { vramBudget: () => VRAM_OK });
  await orch.start();
  const second = await orch.start();
  assert.equal(second.success, false);
  assert.match(second.error ?? '', /already running/);
});

test('start: stream přeskočen, když se VRAM nevejde (varování, ne pád)', async () => {
  const sup = new FakeSupervisor();
  const store = makeStore();
  const orch = new MiningOrchestrator(sup, store, {
    vramBudget: (s) => (s.id === 'zion' ? VRAM_OK : VRAM_TIGHT),
  });
  await orch.start();
  assert.equal(store.current.streams.find((s) => s.id === 'gpu')?.enabled, false);
  assert.equal(store.current.streams.find((s) => s.id === 'zion')?.enabled, true);
});

test('start: quarantined karta se do spawnu nedostane', async () => {
  const sup = new FakeSupervisor();
  const store = makeStore(makeConfig({ gpuQuarantine: { gpu0: Date.now() } }));
  const orch = new MiningOrchestrator(sup, store, { vramBudget: () => VRAM_OK });
  await orch.start();
  assert.equal(sup.spawnCalls[0].args.join(' ').includes('gpu0'), false);
});

test('pád: strike se přičte, restart s backoffem naplánován', async () => {
  const sup = new FakeSupervisor();
  const store = makeStore();
  const orch = new MiningOrchestrator(sup, store, { vramBudget: () => VRAM_OK });
  await orch.start();
  sup.crash();
  assert.equal((store.current.gpuStrikes ?? {})['gpu0'], 1);
  assert.equal(orch.currentState, 'idle'); // backoff timer naplánován
  orch.dispose(); // netestujeme reálný timer
});

test('pád: 3. strike = karta do karantény', async () => {
  const sup = new FakeSupervisor();
  const store = makeStore();
  const orch = new MiningOrchestrator(sup, store, { vramBudget: () => VRAM_OK });
  await orch.start();
  sup.crash();
  orch.dispose();
  await orch.start();
  sup.crash();
  orch.dispose();
  await orch.start();
  sup.crash();
  orch.dispose();
  assert.ok((store.current.gpuQuarantine ?? {})['gpu0'], 'gpu0 quarantined');
  assert.equal(store.current.gpuStrikes?.['gpu0'], 3);
});

test('apply během běhu: explicitní re-volba smaže karanténu i striky', async () => {
  const sup = new FakeSupervisor();
  const store = makeStore(
    makeConfig({ gpuQuarantine: { gpu0: Date.now() }, gpuStrikes: { gpu0: 3 } }),
  );
  const orch = new MiningOrchestrator(sup, store, { vramBudget: () => VRAM_OK });
  const res = await orch.applyMiningConfig({ gpuDevices: ['gpu0'] });
  assert.equal(res.applied, 'saved');
  assert.equal((store.current.gpuQuarantine ?? {})['gpu0'], undefined);
  assert.equal(store.current.gpuStrikes?.['gpu0'], 0);
});

test('apply souběžně: druhý jen uloží (queued), žádný dvojitý hot-swap', async () => {
  const sup = new FakeSupervisor();
  const store = makeStore();
  const orch = new MiningOrchestrator(sup, store, { vramBudget: () => VRAM_OK });
  await orch.start();
  const first = orch.applyMiningConfig({ threads: 2 });
  const second = await orch.applyMiningConfig({ threads: 3 });
  const firstRes = await first;
  assert.equal(second.applied, 'queued');
  assert.equal(firstRes.applied, 'restarted');
  assert.equal(store.current.threads, 3); // poslední volba vyhrává
});

/* ── GPU probe: reálné výstupy mineru ──────────────────────────────── */

/** Reálný JSON z `zion-miner --print-hardware-json` (mimo jiné i M1). */
const HW_JSON = `[auto-tune] CPU: Apple "Apple M1" | physical=8 logical=8 arch=AppleSilicon | threads=7 nonce_count=5000000
{
  "build_id": "9a9e9dd9c",
  "cpu": { "arch": "AppleSilicon", "logical_cores": 8, "model": "Apple M1", "physical_cores": 8, "simd": ["NEON","AES","SHA2"] },
  "gpu": [ { "backend": "Metal", "compute_units": 8, "index": 0, "name": "Apple M1", "vram_mb": 5461 } ],
  "gpu_backend": "metal",
  "has_gpu": true,
  "plan": { "ext_cpu_threads": 7, "gpu_count": 1, "gpu_work_size": 4096, "miner_threads": 4,
            "mode_name": "Triple Parallel (Metal + CPU)", "stream1_enabled": true,
            "stream2_enabled": true, "stream3_enabled": true },
  "ram_bytes": 8589934592,
  "version": "3.2.0"
}`;

/** Reálný box z `auto_detect` (dvě karty). */
const HUMAN_BOX = [
  '  ╔══════════════════════════════════════════════════════════╗',
  '  ║          ZION MINER — HARDWARE DETECTION                 ║',
  '  ║  CPU:  AMD Ryzen 5 3600                                  ║',
  '  ║        cores=6/12 arch=AMD Zen ram=32 GB                  ║',
  '  ║  GPU:  AMD Radeon RX 5600 XT                             ║',
  '  ║        backend=OpenCL CUs=36 VRAM=6 GB                   ║',
  '  ║        AMD Radeon RX 6600                                ║',
  '  ║        backend=OpenCL CUs=28 VRAM=8 GB                   ║',
  '  ╚══════════════════════════════════════════════════════════╝',
];

test('parseHardwareJson: karty, backend a plán z JSONu', () => {
  const parsed = parseHardwareJson(HW_JSON);
  assert.ok(parsed);
  assert.equal(parsed.hasGpu, true);
  assert.equal(parsed.gpuBackend, 'metal');
  assert.equal(parsed.devices.length, 1);
  assert.deepEqual(
    { name: parsed.devices[0].name, cus: parsed.devices[0].cus, vram: parsed.devices[0].vramMb },
    { name: 'Apple M1', cus: 8, vram: 5461 },
  );
  assert.equal(parsed.plan?.modeName, 'Triple Parallel (Metal + CPU)');
  assert.equal(parsed.cpuModel, 'Apple M1');
});

test('parseHumanOutput: reálný box (ne fiktivní banner) dá obě karty', () => {
  const devices = parseHumanOutput(HUMAN_BOX);
  assert.equal(devices.length, 2);
  assert.equal(devices[0].name, 'AMD Radeon RX 5600 XT');
  assert.equal(devices[0].cus, 36);
  assert.equal(devices[0].vramMb, 6144);
  assert.equal(devices[1].name, 'AMD Radeon RX 6600');
  assert.equal(devices[1].vramMb, 8192);
});

test('parseHumanOutput: "GPU: none detected" = žádná karta (ne falešná)', () => {
  const devices = parseHumanOutput([
    '  ║  GPU:  none detected                                     ║',
    '  ║  Mode: CPU-only mining                                   ║',
  ]);
  assert.equal(devices.length, 0);
});

test('GpuProbeCache: prázdný průzkum nevymaže last-good (stale)', async () => {
  let lines = [HW_JSON];
  const cache = new GpuProbeCache(async () => lines);
  const first = await cache.list();
  assert.equal(first.devices.length, 1);
  assert.equal(first.stale, false);

  lines = []; // transient prázdný průzkum (restart mineru)
  const second = await cache.list(true);
  assert.equal(second.devices.length, 1, 'last-good drží');
  assert.equal(second.stale, true);
});

/* ── stream plán / invocation ──────────────────────────────────────── */

const baseInvocation = {
  poolAddr: 'stratum.zionterranova.com:8444',
  walletAddress: 'zion1test',
  workerName: 'desktop',
  threads: 4,
  gpuBackend: 'auto' as const,
  gpuDevices: null,
};

test('defaultPlan(public): pevné QTU + VRSC, žádný stream 4, router off', () => {
  const plan = defaultPlan(EDITIONS.public, { gpuAvailable: true });
  assert.deepEqual(
    plan.streams.map((s) => [s.id, s.coin]),
    [
      ['zion', 'ZION'],
      ['gpu', PUBLIC_FIXED.gpu],
      ['cpu', PUBLIC_FIXED.cpu],
    ],
  );
  assert.equal(plan.streams.some((s) => s.id === 'gpu2'), false);
  assert.equal(plan.autonomous, false);
});

test('invocation(public): i když config podstrčí jiné coiny, edice vyhraje', () => {
  const inv = buildInvocation({
    ...baseInvocation,
    edition: EDITIONS.public,
    plan: [
      { id: 'zion', coin: 'ZION', enabled: true },
      { id: 'gpu', coin: 'ZANO', enabled: true },
      { id: 'cpu', coin: 'XMR', enabled: true },
      { id: 'gpu2', coin: 'KAS', enabled: true },
    ],
    autonomous: true,
  });
  assert.equal(inv.env.ZION_STREAM2_FORCE_COIN, PUBLIC_FIXED.gpu);
  assert.equal(inv.env.ZION_STREAM3_FORCE_COIN, PUBLIC_FIXED.cpu);
  assert.equal(inv.env.ZION_STREAM4_ENABLED, '0');
  assert.equal(inv.env.ZION_AUTONOMOUS, '0');
  assert.equal(inv.args.includes('--autonomous'), false);
  // Public nikdy nezapne quad stream, ani když ho config nabídne.
  assert.equal(inv.env.ZION_STREAM4_FORCE_COIN, undefined);
});

test('invocation(vip): výběr coinů, druhý GPU stream a router projdou', () => {
  const inv = buildInvocation({
    ...baseInvocation,
    edition: EDITIONS.vip,
    plan: [
      { id: 'zion', coin: 'ZION', enabled: true },
      { id: 'gpu', coin: 'ZANO', enabled: true },
      { id: 'cpu', coin: 'VRSC', enabled: true },
      { id: 'gpu2', coin: 'KAS', enabled: true },
    ],
    autonomous: true,
  });
  assert.equal(inv.env.ZION_STREAM2_FORCE_COIN, 'ZANO');
  assert.equal(inv.env.ZION_STREAM4_ENABLED, '1');
  assert.equal(inv.env.ZION_STREAM4_FORCE_COIN, 'KAS');
  assert.equal(inv.env.ZION_AUTONOMOUS, '1');
  assert.equal(inv.args.includes('--autonomous'), true);
});

test('invocation: bez GPU se stream 2 vypne (--no-gpu), CPU stream běží', () => {
  const inv = buildInvocation({
    ...baseInvocation,
    edition: EDITIONS.public,
    plan: [
      { id: 'zion', coin: 'ZION', enabled: true },
      { id: 'gpu', coin: 'QTU', enabled: false },
      { id: 'cpu', coin: 'VRSC', enabled: true },
    ],
  });
  assert.equal(inv.args.includes('--no-gpu'), true);
  assert.equal(inv.args.includes('--no-cpu'), false);
  assert.equal(inv.env.ZION_STREAM3_ENABLED, '1');
});

test('invocation: GPU pin jde do --gpu-id', () => {
  const inv = buildInvocation({
    ...baseInvocation,
    edition: EDITIONS.vip,
    gpuDevices: ['0', 'vega'],
    plan: [{ id: 'zion', coin: 'ZION', enabled: true }],
    autonomous: false,
  });
  const index = inv.args.indexOf('--gpu-id');
  assert.ok(index >= 0, '--gpu-id chybí');
  assert.equal(inv.args[index + 1], '0,vega');
});

/* ── reaper: parsování cizích minerů ───────────────────────────────── */

test('parseMinerPids (posix): najde zion-miner, ignoruje jiné procesy', () => {
  const out = [
    '  501 /Applications/ZION Desktop.app/Contents/Resources/zion-miner --pool x',
    '  502 /usr/bin/node server.js',
    '  503 /opt/zion/bin/zion-miner --pool y --worker z',
    '  504 /Users/x/zion-miner-wrapper.sh',
  ].join('\n');
  const pids = parseMinerPids(out, 'darwin').map((p) => p.pid);
  assert.deepEqual(pids, [501, 503]);
});

test('parseMinerPids (win): CSV z tasklist', () => {
  const out = '"zion-miner.exe","4242","Console","1","12,345 K"\n';
  const pids = parseMinerPids(out, 'win32').map((p) => p.pid);
  assert.deepEqual(pids, [4242]);
});

test('parseMinerPids: prázdný výstup = žádný miner', () => {
  assert.deepEqual(parseMinerPids('', 'darwin'), []);
});
