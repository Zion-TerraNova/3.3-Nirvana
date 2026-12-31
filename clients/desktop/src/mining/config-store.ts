/**
 * Perzistence mining konfigurace (F9c).
 *
 * Jedno místo, kde se čte/ukládá `mining.json` (atomic). Defaults se dopočítají
 * per edice a aktuální hardware (GPU ano/ne), takže první start není prázdný.
 */

import { existsSync, readFileSync } from 'node:fs';
import { writeFileAtomic } from '../shared/atomic';
import type { EditionConfig } from '../shared/contract';
import type { ConfigStore, MiningConfig } from './orchestrator';
import { defaultPlan } from './streams';

export function defaultMiningConfig(params: {
  edition: EditionConfig;
  walletAddress: string;
  workerName: string;
  gpuAvailable: boolean;
  threads: number;
  gpuCoins?: readonly string[];
}): MiningConfig {
  const plan = defaultPlan(params.edition, {
    gpuAvailable: params.gpuAvailable,
    gpuCoins: params.gpuCoins,
  });
  return {
    poolAddr: params.edition.defaultPool,
    walletAddress: params.walletAddress,
    workerName: params.workerName,
    threads: params.threads,
    gpuBackend: 'auto',
    gpuDevices: null,
    streams: plan.streams,
    autonomous: plan.autonomous,
    gpuStrikes: {},
    gpuQuarantine: {},
    // SRBMiner sidecar: auto = použij, když je binárka v resources.
    srb: { enabled: true, engine: 'auto', gpuIds: null, gpuIds2: null, pool: '', wallet: '', extraArgs: '' },
    gpuWorkSize: 4096,
    zionGpuDutyPct: 100,
  };
}

/**
 * Lock pro Public edici — zero-config miner.
 *
 * I když `mining.json` nese staré uživatelské hodnoty (vlastní pool,
 * pin GPU, vypnutý stream, jiný backend), `load()` vrátí vždy kanonické.
 * Tekutost a růst = všichni na stejném poolu se stejnou sestavou.
 * VRAM karanténa/strikes se zachovávají (jsou to interní stavy, ne config).
 */
export function publicConfigSanitize(edition: EditionConfig) {
  return (merged: MiningConfig, base: MiningConfig): MiningConfig => ({
    ...merged,
    poolAddr: edition.defaultPool,
    workerName: base.workerName,
    threads: base.threads,
    gpuBackend: 'auto',
    gpuDevices: null,
    streams: base.streams,
    // Public Boost Miner má boost pevně nastavený podle edice — starý soubor
    // mining.json nesmí vypnout SRB sidecar ani podstrčit vlastní extraArgs/pool.
    srb: base.srb ? { ...base.srb } : { enabled: true, engine: 'auto' },
    autonomous: false,
    gpuStrikes: merged.gpuStrikes ?? {},
    gpuQuarantine: merged.gpuQuarantine ?? {},
  });
}

export class MiningConfigStore implements ConfigStore {
  constructor(
    private readonly file: string,
    private readonly defaults: () => MiningConfig,
    /**
     * Volitelný lock pro edice s uzamčenou těžbou (Public = zero-config).
     * Aplikuje se na VÝSLEDEK merge — i když `mining.json` nese staré
     * uživatelské hodnoty, Public vždy dostane kanonické.
     */
    private readonly sanitize?: (merged: MiningConfig, base: MiningConfig) => MiningConfig,
  ) {}

  load(): MiningConfig {
    const base = this.defaults();
    let merged: MiningConfig = base;
    if (existsSync(this.file)) {
      try {
        const raw = JSON.parse(readFileSync(this.file, 'utf8')) as Partial<MiningConfig>;
        // Merge: neznámá/chybějící pole doplní defaults (forward compatible).
        merged = {
          ...base,
          ...raw,
          streams: Array.isArray(raw.streams) && raw.streams.length > 0 ? raw.streams : base.streams,
        };
      } catch {
        merged = base;
      }
    }
    return this.sanitize ? this.sanitize(merged, base) : merged;
  }

  save(config: MiningConfig): void {
    writeFileAtomic(this.file, JSON.stringify(config, null, 2));
  }
}
