/**
 * Čtení statistik z běžícího mineru (F9c).
 *
 * Primární zdroj: SRBMiner-shape HTTP API (`--api-enable --api-port 21550`,
 * `GET /`) — JSON s `algorithms[]`, `gpu_devices[]`, `mining_time`.
 * Doplňkový zdroj: Prometheus `/metrics` na `127.0.0.1:9116` pro countery
 * (submitted/accepted/rejected), když JSON ještě není k dispozici.
 *
 * Žádný Electron — jen `fetch` s timeoutem, takže se dá testovat s lokálním
 * HTTP serverem.
 */

export const MINER_API_URL = 'http://127.0.0.1:21550/';
export const MINER_METRICS_URL = 'http://127.0.0.1:9116/metrics';

export interface StreamSnapshot {
  id: number;
  /** Algoritmus (např. `ekam_deeksha`, `qpow-poseidon2`, `verushash`). */
  algo: string;
  /** Ticker coinu, pokud ho miner zná (`QTU`, `VRSC`, `ZION`). */
  coin: string;
  hashrate: number;
  accepted: number;
  rejected: number;
  pool: string;
  wallet: string;
  /** `srbminer` = externí sidecar (QTU/PRL), jinak interní zion-miner. */
  engine?: string;
}

export interface MinerSnapshot {
  reachable: boolean;
  rigName: string;
  version: string;
  buildId: string;
  uptimeSec: number;
  totalHashrate: number;
  streams: StreamSnapshot[];
  devices: Array<{ id: number; model: string; vendor: string; device: string }>;
  /**
   * Hasrate per GPU z miner API (`hashrate.gpu{gpu0..N}`) — H/s.
   * Klíč = index karty (`gpu0` → 0). Prázdné = miner tohle nehlásí.
   */
  gpuHashrate: Record<string, number>;
  /** CPU hashrate (`hashrate.cpu.total`), když miner hlásí. */
  cpuHashrate: number;
  /** Kdy byl snapshot pořízen (ms). */
  at: number;
}

export const EMPTY_SNAPSHOT: MinerSnapshot = {
  reachable: false,
  rigName: '',
  version: '',
  buildId: '',
  uptimeSec: 0,
  totalHashrate: 0,
  streams: [],
  devices: [],
  gpuHashrate: {},
  cpuHashrate: 0,
  at: 0,
};

async function fetchText(url: string, timeoutMs: number): Promise<string | null> {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), timeoutMs);
  try {
    const res = await fetch(url, { signal: controller.signal, headers: { accept: '*/*' } });
    if (!res.ok) return null;
    return await res.text();
  } catch {
    return null;
  } finally {
    clearTimeout(timer);
  }
}

interface RawApi {
  rig_name?: string;
  miner_version?: string;
  build_id?: string;
  mining_time?: number;
  gpu_devices?: Array<{ id?: number; model?: string; vendor?: string; device?: string }>;
  algorithms?: Array<{
    id?: number;
    name?: string;
    coin?: string;
    pool?: { pool?: string; wallet?: string };
    shares?: { accepted?: number; rejected?: number; total?: number };
    hashrate?: {
      '1min'?: number;
      gpu?: Record<string, number>;
      cpu?: { total?: number } | number;
    };
  }>;
  /** Globální hashrate mimo algoritmy (některé buildy SRBMineru). */
  hashrate?: {
    '1min'?: number;
    gpu?: Record<string, number>;
    cpu?: { total?: number } | number;
  };
}

/** Naparsuje JSON z `GET /` mineru. */
export function parseMinerApi(text: string, now = Date.now()): MinerSnapshot | null {
  let raw: RawApi;
  try {
    raw = JSON.parse(text) as RawApi;
  } catch {
    return null;
  }
  const streams: StreamSnapshot[] = (raw.algorithms ?? []).map((a, i) => ({
    id: a.id ?? i,
    algo: a.name ?? '',
    // ZION stream nemá v API ticker (je to nativní stream, ne aux coin).
    coin: (a.coin ?? '').toUpperCase() || ((a.id ?? i) === 0 ? 'ZION' : ''),
    hashrate: a.hashrate?.['1min'] ?? 0,
    accepted: a.shares?.accepted ?? 0,
    rejected: a.shares?.rejected ?? 0,
    pool: a.pool?.pool ?? '',
    wallet: a.pool?.wallet ?? '',
  }));

  // Per-GPU hashrate: globální `hashrate.gpu` + per-stream `hashrate.gpu`
  // (některé buildy dělí hashrate podle streamu, jiné globálně — bereme
  // globální, když existuje, jinak součet per-stream map).
  const gpuMap: Record<string, number> = { ...(raw.hashrate?.gpu ?? {}) };
  if (Object.keys(gpuMap).length === 0) {
    for (const a of raw.algorithms ?? []) {
      for (const [k, v] of Object.entries(a.hashrate?.gpu ?? {})) {
        const n = Number(v);
        if (Number.isFinite(n)) gpuMap[k] = (gpuMap[k] ?? 0) + n;
      }
    }
  }
  const cpuRaw = raw.hashrate?.cpu;
  const cpuHashrate =
    typeof cpuRaw === 'number'
      ? cpuRaw
      : typeof cpuRaw === 'object' && cpuRaw !== null
        ? (cpuRaw.total ?? 0)
        : (raw.algorithms ?? []).reduce((sum, a) => {
            const c = a.hashrate?.cpu;
            return sum + (typeof c === 'number' ? c : (c?.total ?? 0));
          }, 0);

  return {
    reachable: true,
    rigName: raw.rig_name ?? '',
    version: raw.miner_version ?? '',
    buildId: raw.build_id ?? '',
    uptimeSec: raw.mining_time ?? 0,
    totalHashrate: streams.reduce((sum, s) => sum + s.hashrate, 0),
    streams,
    devices: (raw.gpu_devices ?? []).map((d, i) => ({
      id: d.id ?? i,
      model: d.model ?? '',
      vendor: d.vendor ?? '',
      device: d.device ?? `gpu${i}`,
    })),
    gpuHashrate: gpuMap,
    cpuHashrate,
    at: now,
  };
}

/** Naparsuje Prometheus `/metrics` (součty přes labely). */
export function parseMinerMetrics(text: string, now = Date.now()): MinerSnapshot | null {
  if (!text.includes('zion_miner_')) return null;
  const sum = (metric: string): number => {
    let total = 0;
    const re = new RegExp(`^${metric}(?:\\{[^}]*\\})?\\s+([0-9.eE+-]+)$`, 'gm');
    let m: RegExpExecArray | null;
    while ((m = re.exec(text)) !== null) {
      const v = Number.parseFloat(m[1]);
      if (Number.isFinite(v)) total += v;
    }
    return total;
  };
  const hashrate = sum('zion_miner_hash_rate');
  const accepted = sum('zion_miner_shares_accepted');
  const rejected = sum('zion_miner_shares_rejected');
  return {
    ...EMPTY_SNAPSHOT,
    reachable: true,
    totalHashrate: hashrate,
    streams: [
      {
        id: 0,
        algo: '',
        coin: '',
        hashrate,
        accepted,
        rejected,
        pool: '',
        wallet: '',
      },
    ],
    gpuHashrate: {},
    cpuHashrate: 0,
    at: now,
  };
}

/**
 * Jeden snapshot: zkusí JSON API, při neúspěchu metrics. Když neodpovídá nic,
 * vrátí `reachable: false` (volající si drží poslední dobrou hodnotu).
 */
export async function readMinerSnapshot(timeoutMs = 1200): Promise<MinerSnapshot> {
  const api = await fetchText(MINER_API_URL, timeoutMs);
  if (api) {
    const parsed = parseMinerApi(api);
    if (parsed) return parsed;
  }
  const metrics = await fetchText(MINER_METRICS_URL, timeoutMs);
  if (metrics) {
    const parsed = parseMinerMetrics(metrics);
    if (parsed) return parsed;
  }
  return { ...EMPTY_SNAPSHOT, at: Date.now() };
}

/** Lidsky čitelný hashrate (H/s → kH/s → MH/s → GH/s). */
export function formatHashrate(hps: number): string {
  if (!Number.isFinite(hps) || hps <= 0) return '0 H/s';
  const units = ['H/s', 'kH/s', 'MH/s', 'GH/s', 'TH/s'];
  let value = hps;
  let unit = 0;
  while (value >= 1000 && unit < units.length - 1) {
    value /= 1000;
    unit += 1;
  }
  return `${value.toFixed(value >= 100 ? 0 : value >= 10 ? 1 : 2)} ${units[unit]}`;
}

/** Accept rate v procentech (0–100), `null` když ještě nejsou share. */
export function acceptRate(snapshot: MinerSnapshot): number | null {
  const accepted = snapshot.streams.reduce((s, x) => s + x.accepted, 0);
  const rejected = snapshot.streams.reduce((s, x) => s + x.rejected, 0);
  const total = accepted + rejected;
  if (total === 0) return null;
  return (accepted / total) * 100;
}
