/**
 * Volitelný lokální node (VIP).
 *
 * Pravidla:
 *  - **default off** — node žere disk a bandwidth; zapíná ho uživatel vědomě.
 *  - RPC jen na `127.0.0.1` (nikdy `0.0.0.0` z desktopu).
 *  - Když je port obsazený (typicky systémový node), start se **odmítne**
 *    s jasnou hláškou — dva nody na jednom portu se navzájem rozbijí.
 *  - Proces se ukončuje celý strom (stejná logika jako miner).
 */

import { spawn, type ChildProcess } from 'node:child_process';
import { existsSync } from 'node:fs';
import { createConnection } from 'node:net';
import { join } from 'node:path';

export interface NodeConfig {
  binaryPath: string;
  dataDir: string;
  rpcAddr: string;
  p2pAddr: string;
  peers: string[];
  nodeId: string;
}

export interface NodeStatus {
  running: boolean;
  pid: number | null;
  rpcAddr: string;
  height: number | null;
  error?: string;
}

function portFree(rpcAddr: string, timeoutMs = 400): Promise<boolean> {
  const [host, portText] = rpcAddr.split(':');
  const port = Number(portText);
  if (!Number.isFinite(port)) return Promise.resolve(false);
  return new Promise((resolve) => {
    const socket = createConnection({ host: host || '127.0.0.1', port });
    const done = (free: boolean): void => {
      socket.removeAllListeners();
      socket.destroy();
      resolve(free);
    };
    socket.setTimeout(timeoutMs);
    socket.once('connect', () => done(false));
    socket.once('timeout', () => done(true));
    socket.once('error', () => done(true));
  });
}

/** Zjistí výšku řetězu z RPC (JSON-RPC 2.0 `getChainInfo`). */
export async function chainHeight(rpcUrl: string, timeoutMs = 2000): Promise<number | null> {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), timeoutMs);
  try {
    const res = await fetch(rpcUrl, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      signal: controller.signal,
      body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'getChainInfo', params: [] }),
    });
    if (!res.ok) return null;
    const body = (await res.json()) as { result?: { chain_height?: number } };
    return body.result?.chain_height ?? null;
  } catch {
    return null;
  } finally {
    clearTimeout(timer);
  }
}

export class LocalNode {
  private proc: ChildProcess | null = null;
  private lastError: string | undefined;

  constructor(private readonly config: NodeConfig) {}

  get running(): boolean {
    return this.proc !== null && this.proc.exitCode === null;
  }

  async start(onLine?: (line: string) => void): Promise<{ success: boolean; error?: string }> {
    if (this.running) return { success: false, error: 'node už běží' };
    if (!existsSync(this.config.binaryPath)) {
      return { success: false, error: `chybí binárka ${this.config.binaryPath}` };
    }
    if (!(await portFree(this.config.rpcAddr))) {
      return {
        success: false,
        error: `RPC port ${this.config.rpcAddr} je obsazený — vypni jiný node, nebo změň port`,
      };
    }

    const args = [
      '--db-path', join(this.config.dataDir, 'node.db'),
      '--rpc', this.config.rpcAddr,
      '--p2p', this.config.p2pAddr,
      '--node-id', this.config.nodeId,
    ];
    for (const peer of this.config.peers) args.push('--peer', peer);

    this.lastError = undefined;
    this.proc = spawn(this.config.binaryPath, args, {
      stdio: ['ignore', 'pipe', 'pipe'],
      windowsHide: true,
      detached: process.platform !== 'win32',
    });
    const wire = (chunk: Buffer): void => {
      for (const line of chunk.toString('utf8').split(/\r?\n/)) {
        if (!line) continue;
        // Node píše chyby na stderr; první řádek si držíme pro UI.
        if (!this.lastError && /error|panic|failed/i.test(line)) this.lastError = line.slice(0, 300);
        onLine?.(line);
      }
    };
    this.proc.stdout?.on('data', wire);
    this.proc.stderr?.on('data', wire);
    this.proc.on('exit', () => {
      this.proc = null;
    });
    return { success: true };
  }

  async status(): Promise<NodeStatus> {
    const height = this.running ? await chainHeight(`http://${this.config.rpcAddr}`) : null;
    return {
      running: this.running,
      pid: this.proc?.pid ?? null,
      rpcAddr: this.config.rpcAddr,
      height,
      error: this.lastError,
    };
  }

  /**
   * Detail stavu běžícího node — výška, peery, mempool.
   * Volá lokální JSON-RPC (`getChainInfo`/`getPeerInfo`/`getMempoolInfo`).
   * Když node neběží nebo RPC neodpovídá, vrací `null` na daném poli —
   * UI ukáže „—", ne výpadek.
   */
  async detail(): Promise<{
    running: boolean;
    rpcAddr: string;
    height: number | null;
    peers: number | null;
    peerList: Array<{ address?: string; height?: number | null }> | null;
    mempoolSize: number | null;
    mempoolBytes: number | null;
  }> {
    const base = `http://${this.config.rpcAddr}`;
    const call = async (method: string): Promise<Record<string, unknown> | null> => {
      if (!this.running) return null;
      const controller = new AbortController();
      const timer = setTimeout(() => controller.abort(), 3000);
      try {
        const res = await fetch(base, {
          method: 'POST',
          headers: { 'content-type': 'application/json' },
          signal: controller.signal,
          body: JSON.stringify({ jsonrpc: '2.0', id: 1, method, params: [] }),
        });
        if (!res.ok) return null;
        const body = (await res.json()) as { result?: Record<string, unknown> };
        return body.result ?? null;
      } catch {
        return null;
      } finally {
        clearTimeout(timer);
      }
    };

    const [chain, peers, mempool] = await Promise.all([
      call('getChainInfo'),
      call('getPeerInfo'),
      call('getMempoolInfo'),
    ]);

    const peerListRaw = peers?.peers ?? peers?.peer_list ?? peers;
    const peerList = Array.isArray(peerListRaw)
      ? (peerListRaw as Array<Record<string, unknown>>).slice(0, 12).map((p) => ({
          address: (p.address ?? p.addr ?? p.peer ?? null) as string | undefined,
          height: typeof p.height === 'number' ? p.height : null,
        }))
      : null;

    return {
      running: this.running,
      rpcAddr: this.config.rpcAddr,
      height:
        typeof chain?.chain_height === 'number'
          ? chain.chain_height
          : typeof chain?.height === 'number'
            ? chain.height
            : null,
      peers: peerList ? peerList.length : typeof peers?.count === 'number' ? peers.count : null,
      peerList,
      mempoolSize:
        typeof mempool?.size === 'number'
          ? mempool.size
          : typeof mempool?.tx_count === 'number'
            ? mempool.tx_count
            : Array.isArray(mempool?.transactions)
              ? mempool.transactions.length
              : null,
      mempoolBytes: typeof mempool?.bytes === 'number' ? mempool.bytes : null,
    };
  }

  async stop(): Promise<void> {
    const proc = this.proc;
    if (!proc?.pid) {
      this.proc = null;
      return;
    }
    await new Promise<void>((resolve) => {
      const timer = setTimeout(() => {
        try {
          if (process.platform === 'win32') {
            // eslint-disable-next-line @typescript-eslint/no-var-requires
            const { execFile } = require('node:child_process') as typeof import('node:child_process');
            execFile('taskkill', ['/pid', String(proc.pid), '/T', '/F'], () => undefined);
          } else {
            process.kill(-proc.pid!, 'SIGKILL');
          }
        } catch {
          /* už mrtvý */
        }
        resolve();
      }, 8000);
      proc.once('exit', () => {
        clearTimeout(timer);
        resolve();
      });
      try {
        if (process.platform !== 'win32' && proc.pid) process.kill(-proc.pid, 'SIGTERM');
        else proc.kill('SIGTERM');
      } catch {
        clearTimeout(timer);
        resolve();
      }
    });
    this.proc = null;
  }
}
