/**
 * Preload — kontextové API pro renderer.
 * Renderer nemá `node` a nemá `require` — tady je jediná mostní vrstva.
 * Kanály se berou ze `shared/contract.ts` (jediný zdroj, stejný jako main).
 */

import { contextBridge, ipcRenderer } from 'electron';
import { IPC } from '../shared/contract';

export interface ShareEventPayload {
  kind: 'accepted' | 'rejected' | 'block';
  coin: string;
  algo?: string;
  height?: number;
  latencyMs?: number;
  reason?: string;
  text: string;
  ts: number;
}

export interface StatsEvent {
  totalHashrate: number;
  totalHashrateLabel: string;
  reachable: boolean;
  state: string;
  streams: Array<{
    id: number;
    coin: string;
    algo: string;
    hashrate: number;
    accepted: number;
    rejected: number;
    pool: string;
    wallet: string;
  }>;
  devices: Array<{ id: number; model: string; vendor: string; device: string }>;
  gpuHashrate: Record<string, number>;
  cpuHashrate: number;
  uptimeSec: number;
  version: string;
  buildId: string;
  at: number;
}

const api = {
  config: {
    get: () => ipcRenderer.invoke(IPC.configGet),
    save: (patch: unknown) => ipcRenderer.invoke(IPC.configSave, patch),
  },
  mining: {
    start: (config?: unknown) => ipcRenderer.invoke(IPC.miningStart, config ?? {}),
    applyConfig: (patch: unknown) => ipcRenderer.invoke(IPC.miningConfigApply, patch),
    stop: () => ipcRenderer.invoke(IPC.miningStop),
    stats: () => ipcRenderer.invoke(IPC.statsGet),
    onStats: (cb: (stats: StatsEvent) => void): (() => void) => {
      const listener = (_event: unknown, stats: StatsEvent): void => cb(stats);
      ipcRenderer.on('stats-update', listener);
      return () => ipcRenderer.removeListener('stats-update', listener);
    },
  },
  gpus: {
    info: (force = false) => ipcRenderer.invoke(IPC.gpuInfo, { force }),
    devices: () => ipcRenderer.invoke(IPC.gpuDevices),
    benchmark: () => ipcRenderer.invoke(IPC.gpuBenchmark),
  },
  /** Poslední share/block události z miner stdout (hlásí main). */
  shareEventsTail: (limit = 50) => ipcRenderer.invoke(IPC.shareEventsTail, { limit }),
  onShareEvent: (cb: (event: ShareEventPayload) => void): (() => void) => {
    const listener = (_e: unknown, ev: ShareEventPayload): void => cb(ev);
    ipcRenderer.on('share-event', listener);
    return () => ipcRenderer.removeListener('share-event', listener);
  },
  telemetry: {
    read: () => ipcRenderer.invoke(IPC.telemetryRead),
  },
  settings: {
    get: () => ipcRenderer.invoke(IPC.settingsGet),
    save: (patch: Record<string, unknown>) => ipcRenderer.invoke(IPC.settingsSave, patch),
  },
  theme: {
    set: (theme: 'dark' | 'parchment') => ipcRenderer.invoke(IPC.engineThemeSet, { theme }),
  },
  coins: {
    addresses: (id: string) => ipcRenderer.invoke(IPC.coinsAddresses, { id }),
    qtcBalance: (address: string) => ipcRenderer.invoke(IPC.coinsQtcBalance, { address }),
  },
  wallet: {
    list: () => ipcRenderer.invoke(IPC.walletList),
    generate: (label: string) => ipcRenderer.invoke(IPC.walletGenerate, { label }),
    importMnemonic: (label: string, mnemonic: string) =>
      ipcRenderer.invoke(IPC.walletImport, { label, mnemonic }),
    importSecretKey: (label: string, secretKey: string) =>
      ipcRenderer.invoke(IPC.walletImport, { label, secretKey }),
    revealSeed: (id: string) => ipcRenderer.invoke(IPC.walletRevealSeed, { id }),
    balance: (id: string) => ipcRenderer.invoke(IPC.walletBalance, { id }),
    qr: (id: string) => ipcRenderer.invoke(IPC.walletQr, { id }),
    backup: (id: string) => ipcRenderer.invoke(IPC.walletBackup, { id }),
    /** Potvrzení řeší renderer (dialog) — main `confirmed` znovu vynucuje. */
    send: (req: { id: string; to: string; amount: number; memo?: string; confirmed: boolean }) =>
      ipcRenderer.invoke(IPC.walletSend, req),
    consolidate: (req: { id: string; rounds?: number; confirmed: boolean }) =>
      ipcRenderer.invoke(IPC.walletConsolidate, req),
    validate: (address: string) => ipcRenderer.invoke(IPC.addressValidate, { address }),
    history: (id: string, limit = 50) =>
      ipcRenderer.invoke(IPC.walletHistory, { id, limit }),
    tx: (txid: string) => ipcRenderer.invoke(IPC.walletTx, { txid }),
  },
  pool: {
    info: () => ipcRenderer.invoke(IPC.poolInfo),
    miner: (address: string) => ipcRenderer.invoke(IPC.poolMiner, { address }),
  },
  coinsExtra: {
    qtcDetail: (address: string) => ipcRenderer.invoke(IPC.coinQtcDetail, { address }),
    prlDetail: (address: string) => ipcRenderer.invoke(IPC.coinPrlDetail, { address }),
    qtcSend: (req: { id: string; to: string; amountQtc: number; confirmed: boolean }) =>
      ipcRenderer.invoke(IPC.coinQtcSend, req),
  },
  nodeExtra: {
    detail: () => ipcRenderer.invoke(IPC.nodeDetail),
  },
  ai: {
    status: () => ipcRenderer.invoke(IPC.aiChatStatus),
    chat: (prompt: string) => ipcRenderer.invoke(IPC.aiChat, { prompt }),
  },
  node: {
    start: () => ipcRenderer.invoke(IPC.nodeStart),
    stop: () => ipcRenderer.invoke(IPC.nodeStop),
    status: () => ipcRenderer.invoke(IPC.nodeStatus),
  },
  // Most do hlavního okna ZionEngine pro vedlejší nativní panel (D-103).
  engine: {
    backToEngine: () => ipcRenderer.invoke(IPC.engineBackToEngine),
    onTheme: (cb: (theme: 'dark' | 'parchment') => void): (() => void) => {
      const listener = (_e: unknown, theme: unknown): void => {
        if (theme === 'dark' || theme === 'parchment') cb(theme);
      };
      ipcRenderer.on('zion-theme-change', listener);
      return () => ipcRenderer.removeListener('zion-theme-change', listener);
    },
    onNavigate: (cb: (tab: string) => void): (() => void) => {
      const listener = (_e: unknown, tab: unknown): void => {
        if (typeof tab === 'string') cb(tab);
      };
      ipcRenderer.on('native-navigate', listener);
      return () => ipcRenderer.removeListener('native-navigate', listener);
    },
  },
  zis: {
    loginUrl: () => ipcRenderer.invoke(IPC.zisLoginUrl),
    me: () => ipcRenderer.invoke(IPC.zisMe),
    logout: () => ipcRenderer.invoke(IPC.zisLogout),
  },
  update: {
    check: () => ipcRenderer.invoke(IPC.updateCheck),
    download: () => ipcRenderer.invoke(IPC.updateDownload),
    install: () => ipcRenderer.invoke(IPC.updateInstall),
    settings: () => ipcRenderer.invoke(IPC.updateSettings),
    onEvent: (cb: (event: { event: string; payload?: unknown }) => void): (() => void) => {
      const listener = (_e: unknown, data: { event: string; payload?: unknown }): void => cb(data);
      ipcRenderer.on('update-event', listener);
      return () => ipcRenderer.removeListener('update-event', listener);
    },
  },
  licence: {
    get: () => ipcRenderer.invoke(IPC.licenceGet),
    set: (key: string) => ipcRenderer.invoke(IPC.licenceSet, { key }),
    validate: () => ipcRenderer.invoke(IPC.licenceValidate),
  },
  app: {
    logs: () => ipcRenderer.invoke(IPC.logsOpen),
    logsTail: (limit = 300) => ipcRenderer.invoke(IPC.logsGet, { limit }),
    openExternal: (url: string) => ipcRenderer.invoke(IPC.openExternal, { url }),
    openApp: (url: string) => ipcRenderer.invoke(IPC.openApp, { url }),
    autostart: {
      get: () => ipcRenderer.invoke(IPC.autostartGet),
      set: (enabled: boolean) => ipcRenderer.invoke(IPC.autostartSet, { enabled }),
    },
    confirm: (opts: {
      title?: string;
      message?: string;
      detail?: string;
      confirmLabel?: string;
      destructive?: boolean;
    }) => ipcRenderer.invoke(IPC.dialogConfirm, opts),
  },
} as const;

contextBridge.exposeInMainWorld('zion', api);

export type ZionApi = typeof api;
