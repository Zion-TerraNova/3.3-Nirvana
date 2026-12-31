/**
 * Mining orchestrátor (F9c) — stavový automat nad `MinerSupervisor`.
 *
 * Port vzorů z 3.2 `desktop-agent` (10 100 řádků) do čisté, testovatelné
 * vrstvy — **bez importu Electronu**, vše injektované (spawn, config store,
 * hodiny). Chování dle 3.2:
 *
 * 1. **Hot-swap configu** — změna během běhu = stop → čekání na exit →
 *    spawn s čerstvou konfigurací (nová volba „vyhrává“, čte se z disku
 *    těsně před spawnem).
 * 2. **Coalescing** — dva souběžné apply = druhý se jen uloží („queued“).
 * 3. **GPU quarantine se striky** — 3 pády karty = karta mimo; explicitní
 *    re-volba = jedna čistá šance (striky se mažou).
 * 4. **Restart s backoffem** — neočekávaný exit během `running` = auto-restart
 *    (1 s → 2 s → 4 s, cap 30 s); při `stopping` se nereklamuje.
 * 5. **VRAM preflight** — stream, který se nevejde, se přeskočí s varováním,
 *    ne pádem (CLIENTS.md §4).
 */

import { MinerSupervisor, vramFits, type MinerStream, type VramBudget } from './supervisor';
import type { SrbConfig } from './srb-config';

export type GpuBackend = 'auto' | 'metal' | 'opencl' | 'cuda' | 'cpu';

export interface MiningConfig {
  poolAddr: string;
  walletAddress: string;
  workerName: string;
  threads: number;
  gpuBackend: GpuBackend;
  /** Explicitní GPU pin (tokeny z JSON probe). `null` = auto. */
  gpuDevices: string[] | null;
  /** Streamy (ZION + GPU + CPU [+ druhý GPU]) — plán per edice. */
  streams: MinerStream[];
  /** Profit router (VIP). Public ho v `buildInvocation` vynutí na `false`. */
  autonomous: boolean;
  /** GPU token → počet pádů. */
  gpuStrikes?: Record<string, number>;
  /** GPU token → quarantined timestamp. */
  gpuQuarantine?: Record<string, number>;
  /** SRBMiner sidecar pro QTU/PRL (viz `srb-config.ts`). */
  srb?: SrbConfig;
  /**
   * Work size pro ZION GPU stream, když GPU stream přebírá SRB sidecar.
   * Menší = méně scratchpadu (1024 → 512 MiB), ale nižší hashrate.
   */
  gpuWorkSize?: number;
  /**
   * Kolik % GPU času dostane ZION stream, když o kartu sdílí s externím
   * streamem (1–100). `15` = ZION ustoupí QTU (3.2 `gpuZionDutyPct`).
   */
  zionGpuDutyPct?: number;
  /**
   * Rig režim: těžba jen na payout adresu bez privkey v klientu.
   * Používá se při migraci starého agenta, kdy nový vault neumí starý
   * šifrovaný formát. Nikdy neumožňuje podepisovat transakce.
   */
  rigMode?: boolean;
}

export interface ConfigStore {
  load(): MiningConfig;
  save(config: MiningConfig): void;
}

export interface MinerInvocation {
  args: string[];
  env: Record<string, string>;
}

export interface OrchestratorDeps {
  /** VRAM budget per stream (per-GPU) — volá se před každým spawnem streamu. */
  vramBudget: (stream: MinerStream) => VramBudget;
  /** Kompletní invocation (args + env) — edice se láme tady, ne v kódu. */
  invocation?: (config: MiningConfig) => MinerInvocation;
  /** Zpětná kompatibilita testů: jen argumenty. */
  argv?: (config: MiningConfig) => string[];
  /**
   * Volitelný sidecar (SRBMiner) — start po spawnu zion-mineru, stop při
   * zastavení. Když chybí, chování je beze změny (testy, CPU-only buildy).
   */
  sidecar?: {
    start: (config: MiningConfig) => void;
    stop: () => void;
  };
}

export type OrchestratorState = 'idle' | 'starting' | 'running' | 'stopping';

const MAX_STRIKES = 3;
const BACKOFF_BASE_MS = 1000;
const BACKOFF_CAP_MS = 30_000;

export class MiningOrchestrator {
  private state: OrchestratorState = 'idle';
  private applyInFlight = false;
  private backoffMs = BACKOFF_BASE_MS;
  private restartTimer: NodeJS.Timeout | null = null;

  constructor(
    private readonly supervisor: MinerSupervisor,
    private readonly store: ConfigStore,
    private readonly deps: OrchestratorDeps,
    private readonly onEvent: (event: string, payload?: Record<string, unknown>) => void = () => {},
  ) {
    // Orchestrátor vlastní exit-event supervisoru (jediný konzument).
    const events = (supervisor as unknown as { events: { onExit?: (code: number | null, signal: NodeJS.Signals | null) => void } }).events;
    events.onExit = (code, signal) => this.handleExit(code, signal);
  }

  get currentState(): OrchestratorState {
    return this.state;
  }

  /** Aktuální konfigurace (pro UI; čte store, ne kopii v paměti). */
  currentConfig(): MiningConfig {
    return this.store.load();
  }

  /** Argumenty pro miner binárku (soubory s GPU pinem a streamy). */
  private argv(config: MiningConfig): string[] {
    if (this.deps.argv) return this.deps.argv(config);
    const args = [
      '--pool', config.poolAddr,
      '--wallet', config.walletAddress,
      '--worker', config.workerName,
      '--threads', String(config.threads),
    ];
    if (config.gpuDevices?.length) args.push('--gpu-id', config.gpuDevices.join(','));
    return args;
  }

  private invocation(config: MiningConfig): MinerInvocation {
    if (this.deps.invocation) return this.deps.invocation(config);
    return { args: this.argv(config), env: {} };
  }

  /** Čisté tokeny — quarantined karty se do spawnu nedostanou. */
  private effectiveDevices(config: MiningConfig): string[] | null {
    if (!config.gpuDevices) return null;
    const quarantine = config.gpuQuarantine ?? {};
    const kept = config.gpuDevices.filter((t) => !quarantine[t]);
    if (kept.length === 0) return null; // všechny v karanténě → nech auto rozhodnout s varováním
    return kept;
  }

  private vramGate(config: MiningConfig): { skipped: MinerStream[] } {
    const skipped: MinerStream[] = [];
    for (const stream of config.streams) {
      if (!stream.enabled) continue;
      // ZION stream neběží na DAG rodině — preflight má smysl jen pro externí.
      // CPU stream VRAM nepotřebuje vůbec (dřív ho gate omylem vypínal).
      if (stream.id === 'zion' || stream.id === 'cpu') continue;
      if (!vramFits(this.deps.vramBudget(stream))) {
        skipped.push(stream);
        stream.enabled = false;
        this.onEvent('stream-skipped', { stream: stream.coin, budget: this.deps.vramBudget(stream) });
      }
    }
    return { skipped };
  }

  async start(requested?: Partial<MiningConfig>): Promise<{ success: boolean; error?: string }> {
    if (this.state === 'running' || this.state === 'starting') {
      return { success: false, error: 'already running — use applyMiningConfig for hot-swap' };
    }
    if (this.state === 'stopping') {
      return { success: false, error: 'still stopping — wait for exit' };
    }
    const config = { ...this.store.load(), ...requested };
    this.state = 'starting';
    try {
      this.vramGate(config);
      config.gpuDevices = this.effectiveDevices(config);
      this.store.save(config);
      const inv = this.invocation(config);
      this.supervisor.spawn(inv.args, inv.env);
      this.deps.sidecar?.start(config);
      this.backoffMs = BACKOFF_BASE_MS;
      this.state = 'running';
      this.onEvent('started', { devices: config.gpuDevices });
      return { success: true };
    } catch (err) {
      this.state = 'idle';
      this.deps.sidecar?.stop();
      return { success: false, error: err instanceof Error ? err.message : String(err) };
    }
  }

  /**
   * Apply konfigurace (3.2 vzor): uložení; když běží → hot-swap s coalescingem.
   * Explicitní re-volba quarantined karty = smaže striky („uživatel zkusil znovu“).
   */
  async applyMiningConfig(patch?: Partial<MiningConfig>): Promise<{ success: boolean; applied: 'saved' | 'restarted' | 'queued'; error?: string }> {
    if (this.applyInFlight) {
      if (patch) this.store.save({ ...this.store.load(), ...patch });
      return { success: true, applied: 'queued' };
    }
    this.applyInFlight = true;
    try {
      const merged: Partial<MiningConfig> = { ...(patch ?? {}) };
      // Re-volba karty v karanténě = jedna čistá šance (3.2 vzor).
      if (merged.gpuDevices && this.store.load().gpuQuarantine) {
        const base = this.store.load();
        const quarantine = { ...base.gpuQuarantine! };
        const strikes = { ...base.gpuStrikes };
        for (const token of merged.gpuDevices) {
          if (quarantine[token]) {
            delete quarantine[token];
            strikes[token] = 0;
          }
        }
        merged.gpuQuarantine = quarantine;
        merged.gpuStrikes = strikes;
      }
      if (Object.keys(merged).length > 0) this.store.save({ ...this.store.load(), ...merged });

      if (this.state !== 'running') return { success: true, applied: 'saved' };

      // Hot-swap: čistý stop → spawn s čerstvou konfigurací (čte se ze store).
      this.state = 'stopping';
      await this.supervisor.stop(); // handleExit: state stopping → idle (bez strike)
      const res = await this.start();
      return { success: res.success, applied: 'restarted', error: res.error };
    } finally {
      this.applyInFlight = false;
    }
  }

  async stop(): Promise<{ success: boolean; error?: string }> {
    if (this.state === 'idle') return { success: true };
    this.state = 'stopping';
    this.deps.sidecar?.stop();
    await this.supervisor.stop();
    this.state = 'idle';
    this.onEvent('stopped');
    return { success: true };
  }

  /** Kamera na pád: stop-požadavek = čistý exit; jinak strike + restart s backoffem. */
  private handleExit(_code: number | null, _signal: NodeJS.Signals | null): void {
    if (this.state === 'stopping') {
      this.state = 'idle';
      return;
    }
    if (this.state !== 'running') return;

    const config = this.store.load();
    const crashedDevice = config.gpuDevices?.[0];
    if (crashedDevice) {
      const strikes = (config.gpuStrikes ?? {});
      strikes[crashedDevice] = (strikes[crashedDevice] ?? 0) + 1;
      config.gpuStrikes = strikes;
      if (strikes[crashedDevice] >= MAX_STRIKES) {
        config.gpuQuarantine = { ...(config.gpuQuarantine ?? {}), [crashedDevice]: Date.now() };
        this.onEvent('gpu-quarantined', { device: crashedDevice, strikes: strikes[crashedDevice] });
      }
      this.store.save(config);
    }

    const delay = Math.min(this.backoffMs, BACKOFF_CAP_MS);
    this.backoffMs = this.backoffMs * 2;
    this.state = 'idle';
    this.onEvent('restart-scheduled', { delayMs: delay });
    this.restartTimer = setTimeout(() => {
      this.restartTimer = null;
      void this.start();
    }, delay);
  }

  dispose(): void {
    if (this.restartTimer) clearTimeout(this.restartTimer);
    this.restartTimer = null;
  }
}
