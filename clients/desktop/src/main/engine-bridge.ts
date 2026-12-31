/**
 * Sestavení bezpečného stavového payloadu pro `window.zionMiner` (D-103).
 *
 * Posílá jen veřejné adresy, hashrate a stav. Nikdy neposílá seed, privátní klíče,
 * licence klíč, ZIS session token ani libovolné podnikové tajnosti.
 */

import type { DesktopMinerBridgeState, DesktopTheme } from '@zion/desktop-bridge';
import { isDesktopTheme } from '@zion/desktop-bridge';

export interface BridgeStateSource {
  version: string;
  edition: { edition: 'vip' | 'public' };
  miner: unknown;
  mining: {
    currentState: string;
    currentConfig: () => { walletAddress?: string; poolAddr?: string; workerName?: string };
  };
  wallets: {
    list: () => Array<{ id: string; label: string; address: string }>;
  };
  snapshot: {
    current: {
      reachable: boolean;
      uptimeSec: number;
      totalHashrate: number;
      streams: Array<{
        id: number;
        coin: string;
        algo: string;
        hashrate: number;
        accepted: number;
        rejected: number;
        pool: string;
        wallet: string;
        engine?: string;
      }>;
    };
  };
  hardware: { current: { devices: Array<{ name: string; vramMb?: number }> } | null };
  node?: { status: () => Promise<{ running: boolean; height?: number | null }> };
  settings: { load: () => { theme?: string; language?: string } };
  session?: { has: () => boolean };
}

export async function buildBridgeState(ctx: BridgeStateSource): Promise<DesktopMinerBridgeState> {
  const cfg = ctx.mining.currentConfig();
  const snap = ctx.snapshot.current;
  let nodeStatus = { running: false, height: null as number | null };
  if (ctx.node) {
    try {
      const st = await ctx.node.status();
      nodeStatus = { running: st.running === true, height: st.height ?? null };
    } catch {
      /* node status je informativní — nesmí shodit stav mostu */
    }
  }
  const settings = ctx.settings.load();
  const theme: DesktopTheme = isDesktopTheme(settings.theme) ? settings.theme : 'dark';
  return {
    ok: true,
    platform: 'zion-desktop',
    version: ctx.version,
    edition: ctx.edition.edition,
    minerState: ctx.mining.currentState,
    config: {
      walletAddress: cfg.walletAddress ?? '',
      poolAddr: cfg.poolAddr ?? '',
      workerName: cfg.workerName ?? '',
    },
    stats: {
      state: ctx.mining.currentState,
      reachable: snap.reachable === true,
      totalHashrate: Number.isFinite(snap.totalHashrate) ? snap.totalHashrate : 0,
      zionHashrate: snap.streams
        .filter((s) => (s.coin ?? '').toUpperCase() === 'ZION' || (!s.coin && s.algo === 'ekam_deeksha'))
        .reduce((acc, s) => acc + (Number.isFinite(s.hashrate) && s.hashrate > 0 ? s.hashrate : 0), 0),
      uptimeSec: snap.uptimeSec ?? 0,
      accepted: snap.streams.reduce((acc, s) => acc + (s.accepted || 0), 0),
      rejected: snap.streams.reduce((acc, s) => acc + (s.rejected || 0), 0),
      streams: snap.streams.map((s) => ({
        id: s.id,
        coin: s.coin,
        algo: s.algo,
        hashrate: s.hashrate,
        accepted: s.accepted,
        rejected: s.rejected,
        wallet: s.wallet,
        pool: s.pool,
        engine: s.engine,
      })),
      gpus: (ctx.hardware.current?.devices ?? []).map((d) => ({ name: d.name, vramMb: d.vramMb ?? 0 })),
    },
    wallets: ctx.wallets.list().map((w) => ({ id: w.id, label: w.label, address: w.address })),
    node: nodeStatus,
    theme,
    language: settings.language ?? 'cs',
    zisLoggedIn: ctx.session ? ctx.session.has() : false,
    at: Date.now(),
  };
}
