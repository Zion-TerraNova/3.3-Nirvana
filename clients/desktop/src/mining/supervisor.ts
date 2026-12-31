/**
 * Mining orchestrace (F9c).
 *
 * Invarianty (CLIENTS.md §4):
 * 1. Miner je samostatný proces — klient ho spawnuje a čte jeho výstup.
 * 2. Jeden miner na stroj — před spawnem reaper zamedzí cizím `zion-miner`
 *    procesům (dva mineři si rozbijí VRAM).
 * 3. VRAM rozpočet před startem — když se DAG nevejde, stream se přeskočí
 *    a uživatel dostane varování, ne pád.
 * 4. GPU pin je explicitní volba (`gpuDevices`), ne automatika.
 */

import { execFile, spawn, type ChildProcess } from 'node:child_process';
import { existsSync, readdirSync, readlinkSync } from 'node:fs';

export type StreamId = 'zion' | 'gpu' | 'cpu' | 'gpu2';

export interface MinerStream {
  id: StreamId;
  /** Coin/algo stream (zion | QTU | VRSC | …). */
  coin: string;
  enabled: boolean;
}

export interface VramBudget {
  /** MB volné VRAM na kartě před startem. */
  freeMib: number;
  /** Odhad DAG + scratchpad pro algo rodinu. */
  dagMib: number;
  /** Rezerva (desktop, inference, …). */
  reserveMib: number;
}

export function vramFits(budget: VramBudget): boolean {
  return budget.freeMib >= budget.dagMib + budget.reserveMib;
}

/** PIDy cizích `zion-miner` procesů (Linux: /proc/<pid>/exe). */
export function foreignMinerPids(excludePids: readonly number[]): number[] {
  const pids: number[] = [];
  if (!existsSync('/proc')) return pids;
  for (const entry of readdirSync('/proc')) {
    if (!/^\d+$/.test(entry)) continue;
    const pid = Number(entry);
    if (excludePids.includes(pid)) continue;
    try {
      const exe = readlinkSync(`/proc/${entry}/exe`);
      if (exe.endsWith('/zion-miner')) pids.push(pid);
    } catch {
      /* práva nebo proces zmizel mezitím */
    }
  }
  return pids;
}

/**
 * Naparsuje PIDy minerů z výstupu OS nástrojů (testovatelné bez procesů).
 *
 * - `ps -axo pid=,command=` (macOS/Linux): `<pid> <command…>`
 * - `tasklist /FO CSV /NH` (Windows): `"image","pid",…`
 */
export function parseMinerPids(
  output: string,
  platform: NodeJS.Platform = process.platform,
): Array<{ pid: number; command: string }> {
  const found: Array<{ pid: number; command: string }> = [];
  for (const line of output.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    if (platform === 'win32') {
      const cols = trimmed.split('","').map((c) => c.replace(/^"|"$/g, ''));
      const pid = Number(cols[1]);
      if (Number.isFinite(pid) && /zion-miner/i.test(cols[0] ?? '')) {
        found.push({ pid, command: cols[0] ?? '' });
      }
      continue;
    }
    const match = trimmed.match(/^(\d+)\s+(.+)$/);
    if (!match) continue;
    const [, pidText, command] = match;
    // Cesta může obsahovat mezery („ZION Desktop.app“), takže hledáme
    // `zion-miner` jako samostatný token, ne jako první slovo řádku.
    if (/(^|[\s/])zion-miner(\s|$)/.test(command)) {
      found.push({ pid: Number(pidText), command });
    }
  }
  return found;
}

function run(cmd: string, args: string[], timeoutMs = 4000): Promise<string | null> {
  return new Promise((resolve) => {
    execFile(cmd, args, { timeout: timeoutMs, windowsHide: true, maxBuffer: 2 * 1024 * 1024 }, (err, stdout) => {
      resolve(err ? null : String(stdout));
    });
  });
}

/**
 * Najde cizí `zion-miner` procesy (jeden miner na stroj — CLIENTS.md §4).
 * Vylučuje vlastní PID a rodiče (aby appka nezabila sama sebe).
 */
export async function listForeignMiners(): Promise<Array<{ pid: number; command: string }>> {
  const exclude = new Set<number>([process.pid, process.ppid]);
  if (existsSync('/proc')) {
    return foreignMinerPids([...exclude]).map((pid) => ({ pid, command: '' }));
  }
  if (process.platform === 'win32') {
    const out = await run('tasklist', ['/FI', 'IMAGENAME eq zion-miner.exe', '/FO', 'CSV', '/NH']);
    return out ? parseMinerPids(out, 'win32').filter((p) => !exclude.has(p.pid)) : [];
  }
  const out = await run('ps', ['-axo', 'pid=,command=']);
  return out ? parseMinerPids(out).filter((p) => !exclude.has(p.pid)) : [];
}

/**
 * Uklidí cizí minery před spawnem. `kill=false` jen detekuje (pro UI dotaz).
 * Vrací PIDy, které byly ukončeny (nebo nalezené).
 */
export async function reapForeignMiners(kill = true): Promise<Array<{ pid: number; command: string }>> {
  const found = await listForeignMiners();
  if (!kill) return found;
  for (const { pid } of found) {
    try {
      if (process.platform === 'win32') {
        execFile('taskkill', ['/pid', String(pid), '/T', '/F'], () => undefined);
      } else {
        process.kill(pid, 'SIGTERM');
      }
    } catch {
      /* už mrtvý / bez práv */
    }
  }
  return found;
}

export interface SupervisorEvents {
  onLine?: (line: string) => void;
  onExit?: (code: number | null, signal: NodeJS.Signals | null) => void;
}

/** Běžící miner proces — jen jeden na stroj (invariant). */
export class MinerSupervisor {
  private proc: ChildProcess | null = null;

  constructor(
    /** Absolutní cesta k binárce (resources/zion-miner). */
    private readonly minerPath: string,
    private readonly events: SupervisorEvents = {},
  ) {}

  get running(): boolean {
    return this.proc !== null && this.proc.exitCode === null && !this.proc.killed;
  }

  get pid(): number | null {
    return this.proc?.pid ?? null;
  }

  spawn(args: readonly string[], env: NodeJS.ProcessEnv = {}): void {
    if (this.running) throw new Error('miner already running — stop first (one miner per machine)');
    this.proc = spawn(this.minerPath, args, {
      stdio: ['ignore', 'pipe', 'pipe'],
      windowsHide: true,
      // Vlastní process group, aby šel ukončit celý strom (GPU child procesy).
      detached: process.platform !== 'win32',
      env: { ...process.env, ...env },
    });
    this.proc.stdout?.on('data', (chunk: Buffer) => {
      for (const line of chunk.toString('utf8').split(/\r?\n/)) {
        if (line) this.events.onLine?.(line);
      }
    });
    this.proc.stderr?.on('data', (chunk: Buffer) => {
      for (const line of chunk.toString('utf8').split(/\r?\n/)) {
        if (line) this.events.onLine?.(line);
      }
    });
    this.proc.on('error', (err) => {
      this.events.onLine?.(`spawn error: ${err.message}`);
    });
    this.proc.on('exit', (code, signal) => {
      this.proc = null;
      this.events.onExit?.(code, signal);
    });
  }

  /** SIGTERM → čekání → SIGKILL (ETXTBSY ochrana při výměně binárky). */
  stop(timeoutMs = 5000): Promise<void> {
    const proc = this.proc;
    if (!proc) return Promise.resolve();
    return new Promise((resolve) => {
      const timer = setTimeout(() => {
        this.killTree(proc, 'SIGKILL');
      }, timeoutMs);
      proc.once('exit', () => {
        clearTimeout(timer);
        this.proc = null;
        resolve();
      });
      this.killTree(proc, 'SIGTERM');
    });
  }

  /**
   * Ukončí celý procesní strom. Na POSIX posíláme signál do vlastní process
   * group (`-pid`), protože miner může mít GPU child procesy; na Windows
   * `taskkill /T` (SIGTERM tam neexistuje).
   */
  private killTree(proc: ChildProcess, signal: NodeJS.Signals): void {
    if (proc.pid === undefined) return;
    try {
      if (process.platform === 'win32') {
        // eslint-disable-next-line @typescript-eslint/no-var-requires
        const { execFile } = require('node:child_process') as typeof import('node:child_process');
        execFile('taskkill', ['/pid', String(proc.pid), '/T', '/F'], () => undefined);
      } else {
        process.kill(-proc.pid, signal);
      }
    } catch {
      try {
        proc.kill(signal);
      } catch {
        /* už mrtvý */
      }
    }
  }
}
