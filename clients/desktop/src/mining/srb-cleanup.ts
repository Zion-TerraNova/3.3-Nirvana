/**
 * Úklid po pádu klienta — osiřelé SRBMiner procesy a uvolněný API port.
 *
 * Proč: když klient spadne (SIGKILL), jeho SRBMiner dědictví přežije a drží
 *  (a) API port 21650/21660 — nový SRB pak skončí na „API daemon failed to
 *  start" a telemetry/telemetrie streamu zmizí,
 *  (b) GPU — nový SRB by o ni zápasil.
 *
 * Pravidlo „jeden proces na GPU" z `srb-config.ts` platí i po restartu:
 * klient před startem sidecaru ukončí cizí (osiřelé) instance a počká, až
 * se port uvolní.
 *
 * Modul je čistý (bez Electronu), takže jde testovat.
 */

import { readFileSync, readdirSync } from 'node:fs';
import { createServer } from 'node:net';

/** PID procesů, které patří k dané binárce (a nejsou to my). */
export function findStaleSrbProcesses(
  binaryPath: string,
  opts: { pid?: number; procRoot?: string; readCmdline?: (pid: string) => string | null } = {},
): string[] {
  const procRoot = opts.procRoot ?? '/proc';
  const self = opts.pid ?? process.pid;
  const readCmdline =
    opts.readCmdline ??
    ((pid: string): string | null => {
      try {
        return readFileSync(`${procRoot}/${pid}/cmdline`, 'utf8').replace(/\0/g, ' ');
      } catch {
        return null;
      }
    });
  const found: string[] = [];
  let entries: string[] = [];
  try {
    entries = readdirSync(procRoot);
  } catch {
    return found;
  }
  for (const entry of entries) {
    if (!/^\d+$/.test(entry)) continue;
    const pid = Number(entry);
    if (pid === self) continue;
    const cmd = readCmdline(entry);
    if (!cmd || !cmd.includes(binaryPath)) continue;
    found.push(entry);
  }
  return found;
}

/**
 * Ukončí osiřelé SRBMiner procesy (SIGTERM, pak SIGKILL po 2 s).
 * Vrací se PID, která byla ukončena.
 */
export function killStaleSrbProcesses(
  binaryPath: string | undefined,
  opts: {
    pid?: number;
    procRoot?: string;
    readCmdline?: (pid: string) => string | null;
    kill?: (pid: number, signal: NodeJS.Signals) => void;
    sleep?: (ms: number) => Promise<void>;
  } = {},
): string[] {
  if (!binaryPath) return [];
  const stale = findStaleSrbProcesses(binaryPath, opts);
  if (stale.length === 0) return [];
  const kill =
    opts.kill ??
    ((pid: number, signal: NodeJS.Signals): void => {
      try {
        process.kill(pid, signal);
      } catch {
        /* proces už nežije */
      }
    });
  const sleep = opts.sleep ?? ((ms: number) => new Promise<void>((r) => setTimeout(r, ms)));
  for (const pid of stale) kill(Number(pid), 'SIGTERM');
  return stale;
}

/** Je port volný? (bind test na 127.0.0.1) */
export function isPortFree(port: number): Promise<boolean> {
  return new Promise((resolve) => {
    const server = createServer();
    const done = (free: boolean): void => {
      try {
        server.close();
      } catch {
        /* ignore */
      }
      resolve(free);
    };
    server.once('error', () => done(false));
    server.once('listening', () => done(true));
    try {
      server.listen(port, '127.0.0.1');
    } catch {
      done(false);
    }
  });
}

/**
 * Počká, až jsou všechny porty volné (max `timeoutMs`).
 * `true` = volné, `false` = timeout (port ještě obsazený).
 */
export async function waitForPortFree(ports: readonly number[], timeoutMs = 10_000): Promise<boolean> {
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    const states = await Promise.all(ports.map((p) => isPortFree(p)));
    if (states.every(Boolean)) return true;
    if (Date.now() >= deadline) return false;
    await new Promise((r) => setTimeout(r, 500));
  }
}
