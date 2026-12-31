/**
 * SRBMiner sidecar — životní cyklus a telemetrie (F9c).
 *
 * Jeden proces na GPU (samostatný stratum session), API polling co 20 s,
 * restart s rozpočtem (max 3 za sebou; po 10 min stabilního běhu se rozpočet
 * obnoví). Modul záměrně nezná Electron — procesy, fetch i timery jdou
 * injektovat, takže testy nepotřebují GPU ani síť.
 */

import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readFileSync } from "node:fs";
import { spawn as nodeSpawn } from "node:child_process";
import { EventEmitter } from "node:events";

import type { MinerSnapshot, StreamSnapshot } from "./stats";
import {
  buildSrbArgs,
  buildSrbLaunchSpecs,
  type SrbLaunchSpec,
  type SrbPlan,
  type SrbStreamId,
} from "./srb-config";

export interface SrbGpuSnapshot {
  index: number;
  model: string;
  hashrate: number;
  tempC: number | null;
  fanRpm: number | null;
  powerW: number | null;
  coreClockMhz: number | null;
  memClockMhz: number | null;
}

export interface SrbStreamSnapshot {
  streamId: SrbStreamId;
  /** Index streamu v zion-mineru: gpu = 2, gpu2 = 4. */
  id: number;
  coin: string;
  algo: string;
  hashrate: number;
  accepted: number;
  rejected: number;
  pool: string;
  wallet: string;
  engine: "srbminer";
}

export interface SrbSnapshot {
  running: boolean;
  reachable: boolean;
  totalHashrate: number;
  accepted: number;
  rejected: number;
  streams: SrbStreamSnapshot[];
  gpus: SrbGpuSnapshot[];
  at: number;
  errors: string[];
}

export const EMPTY_SRB_SNAPSHOT: SrbSnapshot = {
  running: false,
  reachable: false,
  totalHashrate: 0,
  accepted: 0,
  rejected: 0,
  streams: [],
  gpus: [],
  at: 0,
  errors: [],
};

interface ChildLike {
  pid?: number;
  exitCode?: number | null;
  stdout?: EventEmitter | null;
  stderr?: EventEmitter | null;
  kill: (signal?: NodeJS.Signals) => boolean;
  on: (event: string, listener: (...args: unknown[]) => void) => unknown;
}

type SpawnFn = (cmd: string, args: string[], opts: Record<string, unknown>) => ChildLike;
type FetchJsonFn = (url: string, timeoutMs: number) => Promise<unknown | null>;

export interface SrbSidecarOptions {
  binaryPath: string;
  /** Uživatelem zadaná binárka = SHA256 mismatch jen varuje. */
  binaryCustom?: boolean;
  logDir: string;
  extraArgs?: string;
  spawnFn?: SpawnFn;
  fetchJson?: FetchJsonFn;
  now?: () => number;
  log?: (line: string) => void;
  maxRestarts?: number;
  pollMs?: number;
  restartDelayMs?: number;
  stableRearmMs?: number;
  setIntervalFn?: (fn: () => void, ms: number) => unknown;
  clearIntervalFn?: (handle: unknown) => void;
  setTimeoutFn?: (fn: () => void, ms: number) => unknown;
  clearTimeoutFn?: (handle: unknown) => void;
}

interface Instance {
  spec: SrbLaunchSpec;
  proc: ChildLike;
  startedAt: number;
  stats: { hashrate: number; accepted: number; rejected: number; gpus: SrbGpuSnapshot[] } | null;
}

const DEFAULT_MAX_RESTARTS = 3;
const DEFAULT_POLL_MS = 20_000;
const DEFAULT_RESTART_DELAY_MS = 15_000;
const DEFAULT_STABLE_REARM_MS = 10 * 60 * 1000;

const num = (value: unknown): number => {
  const n = Number(value);
  return Number.isFinite(n) ? n : 0;
};
const numOrNull = (value: unknown): number | null => {
  if (value == null || value === "") return null;
  const n = Number(value);
  return Number.isFinite(n) ? n : null;
};

/** SHA256 z `VERSION.txt` vedle binárky; bez záznamu = nic k ověření. */
export function verifySrbIntegrity(binaryPath: string): {
  ok: boolean;
  expected: string | null;
  actual: string | null;
  reason?: string;
} {
  try {
    const versionFile = binaryPath.replace(/[^/\\]+$/, "VERSION.txt");
    if (!existsSync(versionFile)) return { ok: true, expected: null, actual: null };
    const meta = readFileSync(versionFile, "utf8");
    const match = meta.match(/Binary SHA256:\s*([0-9a-f]{64})/i);
    if (!match) return { ok: true, expected: null, actual: null };
    const actual = createHash("sha256").update(readFileSync(binaryPath)).digest("hex");
    const expected = match[1].toLowerCase();
    return {
      ok: actual === expected,
      expected,
      actual,
      reason: actual === expected ? undefined : "sha256_mismatch",
    };
  } catch (error) {
    return {
      ok: true,
      expected: null,
      actual: null,
      reason: `integrity_unreadable: ${error instanceof Error ? error.message : String(error)}`,
    };
  }
}

/** Naparsuje odpověď SRBMiner API (`GET /`) na souhrn streamu + karty. */
export function parseSrbApi(
  raw: unknown,
  fallback: { coin: string; algo: string; pool: string; wallet: string },
): {
  hashrate: number;
  accepted: number;
  rejected: number;
  gpus: SrbGpuSnapshot[];
} | null {
  if (!raw || typeof raw !== "object") return null;
  const doc = raw as {
    algorithms?: Array<{
      hashrate?: { gpu?: Record<string, number>; total?: number; "1min"?: number };
      shares?: { accepted?: number; rejected?: number };
    }>;
    gpu_devices?: Array<{
      id?: number;
      model?: string;
      temperature?: number;
      core_clock?: number;
      memory_clock?: number;
      fan_speed_rpm?: number;
      asic_power?: number;
    }>;
  };
  const algo = Array.isArray(doc.algorithms) ? doc.algorithms[0] : null;
  if (!algo && !Array.isArray(doc.gpu_devices)) return null;
  const gpuMap = algo?.hashrate?.gpu ?? {};
  const gpuTotal = num(gpuMap.total);
  const hashrate = gpuTotal > 0 ? gpuTotal : num(algo?.hashrate?.total ?? algo?.hashrate?.["1min"]);
  const gpus: SrbGpuSnapshot[] = (doc.gpu_devices ?? []).map((device, index) => {
    const id = Number.isFinite(Number(device.id)) ? Number(device.id) : index;
    return {
      index: id,
      model: String(device.model ?? "").replace(/_/g, " "),
      hashrate: num(gpuMap[`gpu${id}`]),
      tempC: numOrNull(device.temperature),
      fanRpm: numOrNull(device.fan_speed_rpm),
      powerW: numOrNull(device.asic_power),
      coreClockMhz: numOrNull(device.core_clock),
      memClockMhz: numOrNull(device.memory_clock),
    };
  });
  void fallback;
  return {
    hashrate,
    accepted: num(algo?.shares?.accepted),
    rejected: num(algo?.shares?.rejected),
    gpus,
  };
}

/**
 * Sloučí SRB streamy do snapshotu zion-mineru.
 *
 * Stream 2/4 se **nahradí** (když SRB daný stream převzal, zion-miner ho
 * nemá otevírat); ostatní streamy zůstanou. Total hashrate se přepočítá
 * ze streamů, aby se nikdy nescítal dvakrát.
 */
export function mergeSrbSnapshot(base: MinerSnapshot, srb: SrbSnapshot | null): MinerSnapshot {
  if (!srb || (!srb.running && srb.streams.length === 0)) return base;
  const replaced = new Set(srb.streams.map((s) => s.id));
  const streams: StreamSnapshot[] = [
    ...base.streams.filter((s) => !replaced.has(s.id)),
    ...srb.streams.map((s) => ({
      id: s.id,
      algo: s.algo,
      coin: s.coin,
      hashrate: s.hashrate,
      accepted: s.accepted,
      rejected: s.rejected,
      pool: s.pool,
      wallet: s.wallet,
      engine: s.engine,
    })),
  ].sort((a, b) => a.id - b.id);

  const gpuHashrate = { ...(base.gpuHashrate ?? {}) };
  for (const gpu of srb.gpus) gpuHashrate[`gpu${gpu.index}`] = gpu.hashrate;

  return {
    ...base,
    reachable: base.reachable || srb.reachable,
    totalHashrate: streams.reduce((sum, s) => sum + (Number.isFinite(s.hashrate) ? s.hashrate : 0), 0),
    streams,
    gpuHashrate,
    devices: base.devices,
    at: Math.max(base.at, srb.at),
  };
}

export class SrbSidecar {
  private instances: Instance[] = [];
  private pollTimer: unknown = null;
  private restartTimer: unknown = null;
  private stopping = false;
  private restarts = 0;
  private setStartedAt = 0;
  private last: SrbSnapshot = { ...EMPTY_SRB_SNAPSHOT };
  private readonly errors: string[] = [];
  private currentExtraArgs: string | undefined;
  private pendingPlans: readonly SrbPlan[] = [];
  private pendingWorker = "";
  private readonly spawnFn: SpawnFn;
  private readonly fetchJson: FetchJsonFn;
  private readonly now: () => number;
  private readonly log: (line: string) => void;
  private readonly setIntervalFn: (fn: () => void, ms: number) => unknown;
  private readonly clearIntervalFn: (handle: unknown) => void;
  private readonly setTimeoutFn: (fn: () => void, ms: number) => unknown;
  private readonly clearTimeoutFn: (handle: unknown) => void;

  constructor(private readonly options: SrbSidecarOptions) {
    this.spawnFn = options.spawnFn ?? ((cmd, args, opts) => nodeSpawn(cmd, args, opts) as unknown as ChildLike);
    this.fetchJson = options.fetchJson ?? defaultFetchJson;
    this.now = options.now ?? (() => Date.now());
    this.log = options.log ?? (() => undefined);
    this.setIntervalFn = options.setIntervalFn ?? ((fn, ms) => setInterval(fn, ms));
    this.clearIntervalFn = options.clearIntervalFn ?? ((handle) => clearInterval(handle as NodeJS.Timeout));
    this.setTimeoutFn = options.setTimeoutFn ?? ((fn, ms) => setTimeout(fn, ms));
    this.clearTimeoutFn = options.clearTimeoutFn ?? ((handle) => clearTimeout(handle as NodeJS.Timeout));
  }

  get running(): boolean {
    return this.instances.length > 0;
  }

  snapshot(): SrbSnapshot {
    return {
      ...this.last,
      running: this.running,
      reachable: this.last.reachable || this.instances.length > 0,
      streams: [...this.last.streams],
      gpus: [...this.last.gpus],
      errors: [...this.errors],
    };
  }

  /** Ověří binárku a spustí jeden proces na každou plánovanou kartu. */
  start(plans: readonly SrbPlan[], workerBase: string, extraArgs?: string): { started: boolean; error?: string } {
    this.pendingPlans = plans;
    this.pendingWorker = workerBase;
    if (extraArgs !== undefined) this.currentExtraArgs = extraArgs;
    if (this.instances.length > 0) return { started: true };
    if (!existsSync(this.options.binaryPath)) {
      return { started: false, error: `SRBMiner nenalezen: ${this.options.binaryPath}` };
    }
    // `cwd` i `--log-file` potřebují existující adresář; Electron ho před
    // prvním logem ještě nemusí mít (spawn by jinak vrátil ENOENT).
    try {
      mkdirSync(this.options.logDir, { recursive: true });
    } catch {
      /* práva — spawn níže dá konkrétní chybu */
    }
    const integrity = verifySrbIntegrity(this.options.binaryPath);
    if (!integrity.ok && !this.options.binaryCustom) {
      const message = `SRBMiner SHA256 mismatch (expected ${integrity.expected}, got ${integrity.actual})`;
      this.pushError(message);
      return { started: false, error: message };
    }
    if (!integrity.ok) {
      this.log(`[SRB] ${integrity.reason ?? "sha256_mismatch"} — custom binárka, spouštím`);
    }

    this.stopping = false;
    this.setStartedAt = this.now();
    const specs = plans.flatMap((plan) =>
      buildSrbLaunchSpecs(plan, workerBase, this.options.logDir),
    );
    for (const spec of specs) {
      this.spawnInstance(spec);
    }
    if (this.instances.length === 0) {
      return { started: false, error: "SRBMiner se nepodařilo spustit" };
    }
    this.startPolling();
    return { started: true };
  }

  private spawnInstance(spec: SrbLaunchSpec): void {
    const args = buildSrbArgs(spec, this.currentExtraArgs);
    let proc: ChildLike;
    try {
      proc = this.spawnFn(this.options.binaryPath, args, {
        cwd: this.options.logDir,
        env: process.env,
        stdio: ["ignore", "ignore", "pipe"],
        windowsHide: true,
      });
    } catch (error) {
      this.pushError(`spawn ${spec.plan.coin} gpu=${spec.gpuId ?? "auto"}: ${String(error)}`);
      return;
    }
    const instance: Instance = { spec, proc, startedAt: this.now(), stats: null };
    this.instances.push(instance);
    this.log(
      `[SRB] spawned pid=${proc.pid ?? "?"} ${spec.plan.coin} gpu=${spec.gpuId ?? "auto"} api=${spec.apiPort} worker=${spec.worker}`,
    );
    this.log(`[SRB] cmd ${this.options.binaryPath} ${args.join(" ")}`);

    proc.on("error", (error: unknown) => {
      this.pushError(`[SRB] spawn error: ${error instanceof Error ? error.message : String(error)}`);
    });

    let stderrBuffer = "";
    proc.stderr?.on("data", (chunk: unknown) => {
      stderrBuffer += String(chunk).replace(/\x1b\[[0-9;?]*[A-Za-z]/g, "");
      let index: number;
      while ((index = stderrBuffer.indexOf("\n")) >= 0) {
        const line = stderrBuffer.slice(0, index).trim();
        stderrBuffer = stderrBuffer.slice(index + 1);
        if (line && /error|failed|cannot|unable|reject/i.test(line)) {
          this.pushError(`[SRB] ${line.slice(0, 240)}`);
        }
      }
    });

    proc.on("exit", (code: unknown) => {
      this.instances = this.instances.filter((i) => i !== instance);
      this.log(`[SRB] exit code=${String(code)} gpu=${spec.gpuId ?? "auto"}`);
      if (this.stopping) return;
      if (this.instances.length === 0) {
        if (this.now() - this.setStartedAt > (this.options.stableRearmMs ?? DEFAULT_STABLE_REARM_MS)) {
          this.restarts = 0;
        }
        const max = this.options.maxRestarts ?? DEFAULT_MAX_RESTARTS;
        if (this.restarts < max) {
          this.restarts += 1;
          this.log(`[SRB] restart ${this.restarts}/${max} za ${this.options.restartDelayMs ?? DEFAULT_RESTART_DELAY_MS} ms`);
          if (this.restartTimer != null) this.clearTimeoutFn(this.restartTimer);
          this.restartTimer = this.setTimeoutFn(() => {
            this.restartTimer = null;
            if (!this.stopping && this.pendingPlans.length > 0) {
              this.start(this.pendingPlans, this.pendingWorker);
            }
          }, this.options.restartDelayMs ?? DEFAULT_RESTART_DELAY_MS);
        } else {
          this.pushError(`SRBMiner se po ${max} restarts vzdal — zkontroluj log`);
        }
      }
    });
  }

  private startPolling(): void {
    if (this.pollTimer != null) this.clearIntervalFn(this.pollTimer);
    const ms = this.options.pollMs ?? DEFAULT_POLL_MS;
    this.pollTimer = this.setIntervalFn(() => void this.poll(), ms);
    // První data až po pár sekundách, kdy SRB otevře API — ale ne blokujíc start.
    this.setTimeoutFn(() => void this.poll(), 8_000);
  }

  /** Přečte API všech instancí a přepočítá snapshot. */
  async poll(): Promise<SrbSnapshot> {
    try {
      return await this.pollOnce();
    } catch (error) {
      this.pushError(`poll selhal: ${error instanceof Error ? error.message : String(error)}`);
      this.log(`[SRB] poll selhal: ${error instanceof Error ? error.message : String(error)}`);
      return this.snapshot();
    }
  }

  private async pollOnce(): Promise<SrbSnapshot> {
    if (this.instances.length === 0) {
      this.last = { ...EMPTY_SRB_SNAPSHOT, at: this.now(), errors: [...this.errors] };
      return this.snapshot();
    }
    const byStream = new Map<SrbStreamId, SrbStreamSnapshot>();
    const gpus: SrbGpuSnapshot[] = [];
    let any = false;
    for (const instance of this.instances) {
      const raw = await this.fetchJson(`http://127.0.0.1:${instance.spec.apiPort}/`, 5_000);
      const parsed = parseSrbApi(raw, {
        coin: instance.spec.plan.coin,
        algo: instance.spec.plan.algo,
        pool: instance.spec.plan.pool,
        wallet: instance.spec.plan.wallet,
      });
      if (!parsed) continue;
      any = true;
      instance.stats = parsed;
      const previous = byStream.get(instance.spec.plan.streamId);
      const stream: SrbStreamSnapshot = previous ?? {
        streamId: instance.spec.plan.streamId,
        id: instance.spec.plan.streamId === "gpu2" ? 3 : 1,
        coin: instance.spec.plan.coin,
        algo: instance.spec.plan.algo,
        hashrate: 0,
        accepted: 0,
        rejected: 0,
        pool: instance.spec.plan.pool,
        wallet: instance.spec.plan.wallet,
        engine: "srbminer",
      };
      stream.hashrate += parsed.hashrate;
      stream.accepted += parsed.accepted;
      stream.rejected += parsed.rejected;
      byStream.set(instance.spec.plan.streamId, stream);
      gpus.push(...parsed.gpus);
    }
    if (any) {
      const streams = [...byStream.values()];
      if (this.last.streams.length === 0) {
        this.log(
          `[SRB] poll OK: ${streams.length} stream(ů), ${streams.map((x) => `${x.coin}:${Math.round(x.hashrate)}`).join(' ')}`,
        );
      }
      this.last = {
        running: true,
        reachable: true,
        totalHashrate: streams.reduce((sum, s) => sum + s.hashrate, 0),
        accepted: streams.reduce((sum, s) => sum + s.accepted, 0),
        rejected: streams.reduce((sum, s) => sum + s.rejected, 0),
        streams,
        gpus,
        at: this.now(),
        errors: [...this.errors],
      };
    } else {
      this.last = { ...this.last, running: true, at: this.now(), errors: [...this.errors] };
    }
    return this.snapshot();
  }

  stop(): void {
    this.stopping = true;
    if (this.pollTimer != null) {
      this.clearIntervalFn(this.pollTimer);
      this.pollTimer = null;
    }
    if (this.restartTimer != null) {
      this.clearTimeoutFn(this.restartTimer);
      this.restartTimer = null;
    }
    const procs = this.instances.map((i) => i.proc);
    this.instances = [];
    for (const proc of procs) {
      try {
        proc.kill("SIGTERM");
      } catch {
        /* už mrtvý */
      }
    }
    if (procs.length > 0) {
      this.setTimeoutFn(() => {
        for (const proc of procs) {
          try {
            proc.kill("SIGKILL");
          } catch {
            /* už mrtvý */
          }
        }
      }, 4_000);
    }
    this.last = { ...EMPTY_SRB_SNAPSHOT, at: this.now() };
    this.errors.length = 0;
    this.restarts = 0;
    this.pendingPlans = [];
    this.pendingWorker = "";
  }

  /** Uloží plán pro restart (volá se před startem). */
  rememberPlan(plans: readonly SrbPlan[], workerBase: string): void {
    this.pendingPlans = plans;
    this.pendingWorker = workerBase;
  }

  private pushError(message: string): void {
    this.errors.push(message);
    if (this.errors.length > 12) this.errors.shift();
    this.log(message);
  }
}

async function defaultFetchJson(url: string, timeoutMs: number): Promise<unknown | null> {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), timeoutMs);
  try {
    const res = await fetch(url, { signal: controller.signal, headers: { accept: "application/json" } });
    if (!res.ok) return null;
    return (await res.json()) as unknown;
  } catch {
    return null;
  } finally {
    clearTimeout(timer);
  }
}
