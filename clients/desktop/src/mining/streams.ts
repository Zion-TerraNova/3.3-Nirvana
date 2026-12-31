/**
 * Stream plán per edice + překlad do miner invocation (args + env).
 *
 * Jeden zdroj pravdy pro to, co se mineru předá (CLIENTS.md §2: edice se
 * nesmí rozejít v kódu). Testy: `test/mining.test.ts` (defaultPlan/buildInvocation).
 *
 * Public  = ZION + BOOST 1 (GPU, pevně QTU) + BOOST 2 (CPU, pevně VRSC),
 *           stream 4 nikdy, autonomous nikdy (3.2 chování).
 * VIP     = ZION + volitelný GPU coin (stream 2) + volitelný CPU coin
 *           (stream 3) + volitelný druhý GPU coin (stream 4) + profit router.
 */

import type { EditionConfig } from '../shared/contract';
import type { MinerStream } from './supervisor';

/** Pevná sestava Public edice (nesmí se změnit bez rozhodnutí 👤). */
export const PUBLIC_FIXED = { gpu: 'QTU', cpu: 'VRSC' } as const;

export const MINER_METRICS_ADDR = '127.0.0.1:9116';
export const MINER_API_PORT = 21550;

export interface MiningPlan {
  streams: MinerStream[];
  autonomous: boolean;
}

/** Výchozí plán pro edici (bez uživatelských voleb). */
export function defaultPlan(
  edition: EditionConfig,
  opts: { gpuAvailable: boolean; gpuCoins?: readonly string[]; cpuCoin?: string },
): MiningPlan {
  if (edition.edition === 'public') {
    return {
      streams: [
        { id: 'zion', coin: 'ZION', enabled: true },
        { id: 'gpu', coin: PUBLIC_FIXED.gpu, enabled: opts.gpuAvailable },
        { id: 'cpu', coin: PUBLIC_FIXED.cpu, enabled: true },
      ],
      autonomous: false,
    };
  }
  const gpuCoin = opts.gpuCoins?.[0] ?? 'QTU';
  return {
    streams: [
      { id: 'zion', coin: 'ZION', enabled: true },
      { id: 'gpu', coin: gpuCoin, enabled: opts.gpuAvailable },
      { id: 'cpu', coin: opts.cpuCoin ?? 'VRSC', enabled: true },
      // Druhý GPU stream (stream 4) pro VIP musí existovat v plánu jako položka,
      // jinak ho UI checkbox vůbec nevypíše (slíbená VIP funkce). Default OFF —
      // zapne se výběrem zapnutí v UI; coin musí být odlišný od streamu 2.
      { id: 'gpu2', coin: gpuCoin === 'ZANO' ? 'QTU' : 'ZANO', enabled: false },
    ],
    autonomous: true,
  };
}

/** Najde stream podle id (vždy existuje — plán je normalizovaný). */
function stream(plan: readonly MinerStream[], id: MinerStream['id']): MinerStream | undefined {
  return plan.find((s) => s.id === id);
}

const upper = (v: string | undefined): string => (v ?? '').trim().toUpperCase();

export interface MinerInvocation {
  args: string[];
  env: Record<string, string>;
}

/**
 * Přeloží konfiguraci + edici na argumenty a env mineru.
 *
 * `public` edice **přebíjí** uživatelské volby: i kdyby config nesl jiné
 * coiny, Public pojede pevnou sestavu. To je záměr (UI ani config nesmí
 * rozejít edici), a je to testované.
 */
export function buildInvocation(params: {
  edition: EditionConfig;
  plan: readonly MinerStream[];
  poolAddr: string;
  walletAddress: string;
  workerName: string;
  threads: number;
  gpuBackend: 'auto' | 'metal' | 'opencl' | 'cuda' | 'cpu';
  gpuDevices: readonly string[] | null;
  autonomous?: boolean;
  profitIntervalSec?: number;
  watchdogSec?: number;
  /**
   * Override streamů, které převzal externí sidecar (SRBMiner).
   * `false` = zion-miner tento stream neotevře, i když je v plánu zapnutý.
   */
  gpuStreamEnabled?: boolean;
  gpu2StreamEnabled?: boolean;
  /** Workspace pro ZION OpenCL kernel (`ZION_GPU_WORK_SIZE`); menší = víc VRAM pro SRB. */
  gpuWorkSize?: number;
  /** % GPU času pro ZION stream, když kartu sdílí se sidecarem (1–100). */
  zionGpuDutyPct?: number;
}): MinerInvocation {
  const { edition, plan } = params;
  const isPublic = edition.edition === 'public';

  const zion = stream(plan, 'zion');
  const gpu = stream(plan, 'gpu');
  const cpu = stream(plan, 'cpu');
  const gpu2 = stream(plan, 'gpu2');

  const gpuCoin = isPublic ? PUBLIC_FIXED.gpu : upper(gpu?.coin) || 'QTU';
  const cpuCoin = isPublic ? PUBLIC_FIXED.cpu : upper(cpu?.coin) || 'VRSC';
  const gpu2Coin = isPublic ? '' : upper(gpu2?.coin);
  const gpuOn =
    params.gpuStreamEnabled ??
    (isPublic ? gpu !== undefined && gpu.enabled : (gpu?.enabled ?? false));
  const cpuOn = isPublic ? true : (cpu?.enabled ?? false);
  const gpu2On =
    params.gpu2StreamEnabled ??
    (!isPublic && gpu2?.enabled === true && gpu2Coin !== '' && gpu2Coin !== gpuCoin);

  const args: string[] = [
    '--pool', params.poolAddr,
    '--wallet', params.walletAddress,
    '--worker', params.workerName,
    '--threads', String(params.threads),
    '--metrics', MINER_METRICS_ADDR,
    '--log-interval', '30',
    // Klient čte strukturovaná data z HTTP API, TUI by jen mátl výstup.
    '--no-tui',
    '--api-enable',
    '--api-port', String(MINER_API_PORT),
    '--api-rig-name', params.workerName,
  ];

  // Explicitní backend ZION streamu 1 (cli --gpu). Když SRB sidecar přebírá
  // GPU boost, main předá `gpuBackend: 'cpu'` aby ZION neběžel na stejné kartě
  // a nekradl VRAM / GPU čas rychlému SRBMineru.
  args.push('--gpu', params.gpuBackend);

  if (zion && !zion.enabled) args.push('--no-zion');
  if (!gpuOn) args.push('--no-gpu');
  if (!cpuOn) args.push('--no-cpu');
  if (gpuOn || cpuOn || gpu2On) args.push('--v3-trinity');
  if (params.gpuDevices && params.gpuDevices.length > 0) {
    args.push('--gpu-id', params.gpuDevices.join(','));
  }
  if (!isPublic && (params.autonomous ?? true)) args.push('--autonomous');

  const env: Record<string, string> = {
    // Bez interaktivního režimu i v případě, že někdo pustí binárku ručně.
    ZION_INTERACTIVE: '0',
    ZION_POOL_ADDR: params.poolAddr,
    ZION_WORKER: params.workerName,
    ZION_WORKER_NAME: params.workerName,
    ZION_MINER_THREADS: String(params.threads),
    ZION_GPU_BACKEND: params.gpuBackend,
    ZION_BACKEND: params.gpuBackend,
    // info, aby klient uměl fallback parsování, když HTTP API ještě neběží
    RUST_LOG: 'info',
    ZION_WATCHDOG_TIMEOUT_SEC: String(params.watchdogSec ?? 300),
  };
  if (params.gpuWorkSize != null) {
    env.ZION_GPU_WORK_SIZE = String(params.gpuWorkSize);
  }
  if (params.zionGpuDutyPct != null) {
    env.ZION_GPU_TIME_DUTY_PCT = String(Math.min(100, Math.max(1, Math.floor(params.zionGpuDutyPct))));
  }

  if (gpuOn) {
    env.ZION_STREAM2_FORCE_COIN = gpuCoin;
    env.ZION_STREAM2_ENABLED = '1';
  } else {
    env.ZION_STREAM2_ENABLED = '0';
  }
  if (cpuOn) {
    env.ZION_STREAM3_FORCE_COIN = cpuCoin;
    env.ZION_STREAM3_ENABLED = '1';
  } else {
    env.ZION_STREAM3_ENABLED = '0';
  }
  if (gpu2On) {
    env.ZION_STREAM4_ENABLED = '1';
    env.ZION_STREAM4_FORCE_COIN = gpu2Coin;
  } else {
    // Public: quad stream je zakázaný vždy (3.2 záměr — DAG coin by sežral
    // propustnost QTU). VIP: vypnuto, dokud uživatel nevybere druhý coin.
    env.ZION_STREAM4_ENABLED = '0';
  }

  if (isPublic) {
    env.ZION_AUTONOMOUS = '0';
  } else {
    env.ZION_AUTONOMOUS = (params.autonomous ?? true) ? '1' : '0';
    env.ZION_PROFIT_INTERVAL = String(params.profitIntervalSec ?? 300);
  }

  return { args, env };
}
