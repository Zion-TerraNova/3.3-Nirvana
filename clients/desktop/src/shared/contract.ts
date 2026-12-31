/**
 * Jediný zdroj kontraktu klienta: edice + IPC kanály.
 *
 * Pravidlo (CLIENTS.md §2): jedna codebase, dvě edice — rozdíl JEN v configu.
 * Když se edice rozejdou v kódu (ne tady), je to bug.
 */

export type Edition = 'vip' | 'public';

/** Build flag → konfigurace edice (CLIENTS.md §2 tabulka). */
export interface EditionConfig {
  edition: Edition;
  /** Balíček (electron-builder productName). */
  productName: string;
  appId: string;
  /** Coiny dostupné v BOOST volbě. */
  boostCoins: readonly string[];
  /** Profit router: zapnutý s výběrem coinu (VIP) vs pevná sestava (Public). */
  profitRouter: 'selectable' | 'fixed';
  /** Update kanál: licence-gated + GitHub fallback vs GitHub feed. */
  updateChannel: 'licence-gated' | 'github';
  /** Zjednodušené UI (Public). */
  simplifiedUi: boolean;
  /** Výchozí stratum pool (DNS, ne IP — přežije migraci serveru). */
  defaultPool: string;
  /** Výchozí RPC pro peněženku/node (JSON-RPC URL). */
  defaultRpc: string;
  /**
   * RPC pro `zion` CLI — `--rpc` bere URL i `host:port` (CLI si schéma
   * stripuje sama; ověřeno `zion wallet send --help`, 2026-11-18).
   * Používá se pro `wallet send` a `wallet consolidate`.
   */
  cliRpc: string;
}

const POOL = 'stratum.zionterranova.com:8444';
const RPC = 'https://rpc.zionterranova.com/jsonrpc';

export const EDITIONS: Record<Edition, EditionConfig> = {
  vip: {
    edition: 'vip',
    productName: 'ZION Desktop',
    appId: 'com.zionterranova.desktop',
    // Jen coiny, které veřejný pool reálně servíruje (ověřeno proti /public/v1/coins).
    boostCoins: ['QTU', 'PRL', 'ZANO', 'VRSC'],
    profitRouter: 'selectable',
    updateChannel: 'licence-gated',
    simplifiedUi: false,
    defaultPool: POOL,
    defaultRpc: RPC,
    cliRpc: RPC,
  },
  public: {
    edition: 'public',
    productName: 'ZION Boost Miner',
    appId: 'com.zionterranova.public-miner',
    boostCoins: ['QTU', 'VRSC'],
    profitRouter: 'fixed',
    updateChannel: 'github',
    simplifiedUi: true,
    defaultPool: POOL,
    defaultRpc: RPC,
    cliRpc: RPC,
  },
};

export function resolveEdition(raw: string | undefined): EditionConfig {
  return EDITIONS[(raw as Edition) ?? 'vip'] ?? EDITIONS.vip;
}

/* ── IPC kanály (kontrakt; jediný zdroj pro main i preload) ── */

export const IPC = {
  // mining
  miningStart: 'start-mining',
  miningStop: 'stop-mining',
  miningConfigApply: 'apply-mining-config',
  statsGet: 'get-stats',
  gpuInfo: 'get-gpu-info',
  gpuDevices: 'get-gpu-devices',
  gpuBenchmark: 'run-gpu-benchmark',
  // wallet
  walletList: 'list-wallets',
  walletGenerate: 'generate-wallet',
  walletImport: 'import-wallet',
  walletBalance: 'wallet-get-balance',
  walletSend: 'wallet-send-transaction',
  walletConsolidate: 'wallet-consolidate-utxos',
  walletRevealSeed: 'wallet-reveal-seed',
  walletBackup: 'wallet-backup',
  walletQr: 'wallet-qr',
  addressValidate: 'validate-address',
  // node (volitelné — VIP)
  nodeStart: 'node-start',
  nodeStop: 'node-stop',
  nodeStatus: 'node-get-status',
  // ZIS (volitelná session přes systémový prohlížeč)
  zisLoginUrl: 'zis-login-url',
  zisMe: 'zis-me',
  zisLogout: 'zis-logout',
  // update + licence
  updateCheck: 'check-for-updates',
  updateDownload: 'download-update',
  updateInstall: 'install-update',
  updateSettings: 'get-update-settings',
  licenceGet: 'get-license-key',
  licenceSet: 'set-license-key',
  licenceValidate: 'validate-license',
  // misc
  configGet: 'get-config',
  configSave: 'save-config',
  // zúžený most pro ZionEngine hlavní okno (D-103) — jen mining/stav, bez klíčů
  engineStateGet: 'engine-bridge-state-get',
  engineStartMining: 'engine-bridge-mining-start',
  engineStopMining: 'engine-bridge-mining-stop',
  engineOpenNative: 'engine-bridge-open-native',
  engineBackToEngine: 'engine-bridge-back-to-engine',
  engineRetry: 'engine-bridge-retry',
  engineThemeSet: 'engine-bridge-theme-set',
  telemetryRead: 'telemetry-read',
  settingsGet: 'settings-get',
  settingsSave: 'settings-save',
  coinsAddresses: 'coins-addresses',
  coinsQtcBalance: 'coins-qtc-balance',
  // nativní sítě (QTC/PRL) — balance, historie, QTC send
  coinQtcDetail: 'coins-qtc-detail',
  coinPrlDetail: 'coins-prl-detail',
  coinQtcSend: 'coins-qtc-send',
  // pool / síť (veřejné API)
  poolInfo: 'pool-info',
  poolMiner: 'pool-miner',
  // peněženka — historie a lookup
  walletHistory: 'wallet-history',
  walletTx: 'wallet-tx',
  // node detail (VIP)
  nodeDetail: 'node-get-detail',
  // share/block události z miner stdout (push + tail)
  shareEventsTail: 'share-events-tail',
  // AI chat (Hiran)
  aiChat: 'ai-chat',
  aiChatStatus: 'ai-chat-status',
  logsOpen: 'open-logs',
  logsGet: 'get-logs',
  dialogConfirm: 'dialog-confirm',
  openExternal: 'open-external',
  openApp: 'open-app',
  autostartGet: 'autostart-get',
  autostartSet: 'autostart-set',
} as const;

export type IpcChannel = (typeof IPC)[keyof typeof IPC];
