/**
 * VRAM budget (F9c) — kolik paměti potřebuje stream navíc nad base kontext.
 *
 * Čísla jsou z 3.2 (`desktop-agent/src/main.js` `_coinGpuMemMib`), konzervativní:
 * DAG rodiny + rezerva pro kernel/scratch. Volná VRAM se čte z OS nástrojů;
 * když ji neumíme zjistit, vracíme `null` a preflight se **nepředstírá**
 * (žádné „prošlo“, jen „nevíme“).
 */

import { execFile } from 'node:child_process';

/** Ticker → algoritmus (stejné mapování jako 3.2). */
export function coinAlgo(coin: string): string {
  const c = (coin || '').toUpperCase();
  if (c === 'ZION') return 'ekam_deeksha';
  if (c === 'QTU' || c === 'QUANTUS') return 'qpow-poseidon2';
  if (c === 'PRL' || c === 'PEARL') return 'pearlhash';
  const ALGO: Record<string, string> = {
    ZANO: 'progpowz', KAS: 'kheavyhash', ALPH: 'blake3_alph', DCR: 'blake3_dcr',
    BEAM: 'beamhash', CFX: 'octopus', CKB: 'eaglesong', CLORE: 'kawpow',
    DNX: 'dynexsolve', EPIC: 'progpow', ERG: 'autolykos', ETC: 'etchash',
    EVR: 'evrprogpow', FLUX: 'zelhash', IRON: 'fishhash', KLS: 'karlsenhash',
    KRX: 'keryxhash', MEWC: 'meowpow', NEXA: 'nexapow', NEOX: 'kawpow',
    PHX: 'neoscrypt', QTC: 'qhash', QUAI: 'kawpow', RVN: 'kawpow',
    VTC: 'verthash', ZCL: 'equihashzero', ZEC: 'equihash',
    VRSC: 'verushash', XMR: 'randomx', RTM: 'ghostrider',
  };
  return ALGO[c] ?? '';
}

/** DAG / kernel paměť pro algo (MiB). */
const ALGO_MIB: Record<string, number> = {
  progpowz: 2300, progpow: 2300, kawpow: 3300, evrprogpow: 2300,
  etchash: 3100, ethash: 4700, autolykos: 2400, meowpow: 3300,
  dynexsolve: 3300, verthash: 1300, zelhash: 1700, fishhash: 4800,
  karlsenhash: 2000, octopus: 5200, beamhash: 600,
};

/** Odhad paměti, kterou stream potřebuje nad base kontext mineru. */
export function streamNeedMib(coin: string): number {
  const algo = coinAlgo(coin);
  if (!algo) return 0;
  return ALGO_MIB[algo] ?? 500;
}

/** Base kontext mineru (ZION + QTU/QPoW kernely) — měřeno v 3.2. */
export const BASE_CONTEXT_MIB = 1600;
/** Rezerva pro desktop/prohlížeč/inferenci. */
export const RESERVE_MIB = 300;

/** Celková potřeba pro kombinaci coinů na jedné kartě. */
export function planNeedMib(coins: readonly string[]): number {
  return coins.reduce((sum, c) => sum + streamNeedMib(c), BASE_CONTEXT_MIB + RESERVE_MIB);
}

function run(cmd: string, args: string[], timeoutMs = 4000): Promise<string | null> {
  return new Promise((resolve) => {
    execFile(cmd, args, { timeout: timeoutMs, windowsHide: true }, (err, stdout) => {
      if (err) resolve(null);
      else resolve(String(stdout));
    });
  });
}

/** Volná VRAM první karty v MiB, nebo `null` když ji neumíme zjistit. */
export async function freeVramMib(): Promise<number | null> {
  if (process.platform === 'darwin') {
    // Unified memory: system_profiler dá celkovou VRAM, ne volnou.
    const out = await run('system_profiler', ['SPDisplaysDataType', '-json']);
    if (!out) return null;
    try {
      const parsed = JSON.parse(out) as { SPDisplaysDataType?: Array<Record<string, unknown>> };
      const first = parsed.SPDisplaysDataType?.[0];
      const vram = Number(
        (first?.['spdisplays_vram'] as string | undefined)?.replace(/[^0-9]/g, '') ??
          (first?.['spdisplays_vram_shared'] as string | undefined)?.replace(/[^0-9]/g, ''),
      );
      // VRAM u Apple Silicon je sdílená; bereme cca 60 % jako rozumný strop.
      return Number.isFinite(vram) && vram > 0 ? Math.round(vram * 0.6) : null;
    } catch {
      return null;
    }
  }

  // NVIDIA
  const nv = await run('nvidia-smi', [
    '--query-gpu=memory.free',
    '--format=csv,noheader,nounits',
  ]);
  if (nv) {
    const nums = nv
      .trim()
      .split(/\r?\n/)
      .map((l) => Number.parseInt(l.trim(), 10))
      .filter((n) => Number.isFinite(n));
    if (nums.length > 0) return Math.min(...nums);
  }

  // AMD (ROCm)
  const rocm = await run('rocm-smi', ['--showmeminfo', 'vram', '--json']);
  if (rocm) {
    try {
      const parsed = JSON.parse(rocm) as Record<string, Record<string, string>>;
      const frees = Object.values(parsed)
        .map((card) => Number.parseInt(card['VRAM Total Free Memory (B)'] ?? '0', 10))
        .filter((n) => Number.isFinite(n) && n > 0)
        .map((bytes) => Math.round(bytes / 1024 / 1024));
      if (frees.length > 0) return Math.min(...frees);
    } catch {
      /* jiný formát — necháme null */
    }
  }

  return null;
}

/** Teplota a vytížení karty, kde to OS umí (jinak `null`). */
export interface GpuHealth {
  index: number;
  tempC: number | null;
  utilizationPct: number | null;
}

export async function gpuHealth(): Promise<GpuHealth[]> {
  const nv = await run('nvidia-smi', [
    '--query-gpu=index,temperature.gpu,utilization.gpu',
    '--format=csv,noheader,nounits',
  ]);
  if (!nv) return [];
  return nv
    .trim()
    .split(/\r?\n/)
    .map((line) => line.split(',').map((v) => Number.parseFloat(v.trim())))
    .filter((row) => row.length >= 3 && row.every((n) => Number.isFinite(n)))
    .map(([index, tempC, utilizationPct]) => ({ index, tempC, utilizationPct }));
}
