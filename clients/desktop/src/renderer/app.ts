/**
 * Renderer — UI bez node. Veškeré I/O jde přes `window.zion` (preload).
 *
 * Pravidla:
 * - žádný `window.confirm` (v Electronu v rendereru nefunguje) — potvrzení
 *   řeší main přes `app.confirm` (nativní dialog),
 * - seed se zobrazuje jen na explicitní vyžádání (main se ještě jednou zeptá),
 * - čísla se berou ze statů mineru, ne z odhadů.
 */

import { applyI18n, initUiLang, isUiLang, setUiLang, startI18nObserver, t, type UiLang } from './i18n';

export {};

interface MiningStream {
  id: 'zion' | 'gpu' | 'cpu' | 'gpu2';
  coin: string;
  enabled: boolean;
}

interface MiningConfig {
  poolAddr: string;
  walletAddress: string;
  workerName: string;
  threads: number;
  gpuBackend: 'auto' | 'metal' | 'opencl' | 'cuda' | 'cpu';
  gpuDevices: string[] | null;
  streams: MiningStream[];
  autonomous: boolean;
  gpuStrikes?: Record<string, number>;
  gpuQuarantine?: Record<string, number>;
  srb?: { enabled?: boolean; [key: string]: unknown };
}

interface AppConfig {
  edition: 'vip' | 'public';
  productName: string;
  simplifiedUi: boolean;
  profitRouter: 'selectable' | 'fixed';
  updateChannel: 'licence-gated' | 'github';
  boostCoins: string[];
  defaultPool: string;
  defaultRpc: string;
  version: string;
  mining: string;
  miningConfig: MiningConfig;
  licence: { masked: string; valid: boolean; graceEndsAt: number | null };
}

interface StatsEvent {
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
    /** `srbminer` = externí sidecar (QTU/PRL), jinak interní zion-miner. */
    engine?: string;
    /** Výška bloku (pokud ji miner hlásí). */
    height?: number;
  }>;
  devices: Array<{ id: number; model: string; vendor: string; device: string }>;
  gpuHashrate: Record<string, number>;
  cpuHashrate: number;
  uptimeSec: number;
  version: string;
  buildId: string;
  at: number;
}

interface ShareEventPayload {
  kind: 'accepted' | 'rejected' | 'block';
  coin: string;
  algo?: string;
  height?: number;
  latencyMs?: number;
  reason?: string;
  text: string;
  ts: number;
}

interface PoolInfo {
  stats: {
    hashrateLive: number;
    hashrate1h: number;
    activeMiners: number;
    minersOnline: number;
    sharesAccepted: number;
    sharesRejected: number;
    servedDifficulty: number;
    payouts24hFlowers: string | null;
    blocksFound: number;
    blocksConfirmed: number;
    blocksPending: number;
    blocksOrphaned: number;
    luck100: number | null;
    luck500: number | null;
  } | null;
  pplns: {
    feeSplit: { miner: number; pool: number; humanitarian: number; issobella: number } | null;
    minersInWindow: number | null;
    minersWithUnpaid: number | null;
    payoutRounds: number | null;
    topMinerSharePct: number | null;
  } | null;
  ok: boolean;
}

interface MinerPoolInfo {
  address: string;
  unpaidFlowers: string | null;
  unpaidZion: number | null;
  estDailyFlowers: string | null;
  sharesAccepted: number | null;
  sharesRejected: number | null;
  workers: number | null;
  payouts: Array<{
    height?: number | null;
    amountFlowers?: string | number | null;
    amountZion?: number | null;
    ts?: number | string | null;
    txid?: string | null;
    status?: string | null;
  }>;
  ok: boolean;
  error?: string;
}

interface GpuDevice {
  index: number;
  name: string;
  backend: string;
  cus: number;
  vramMb: number;
}

interface HardwareProfile {
  cpuModel: string;
  cpuPhysical: number;
  cpuLogical: number;
  arch: string;
  gpuBackend: string;
  hasGpu: boolean;
  devices: GpuDevice[];
  plan: { modeName: string } | null;
}

interface GpuInfo {
  profile: HardwareProfile | null;
  health: Array<{ index: number; tempC: number | null; utilizationPct: number | null }>;
  devices: GpuDevice[];
}

interface WalletRecord {
  id: string;
  label: string;
  address: string;
  createdAt: string;
}

interface GpuTelemetry {
  source: 'nvidia' | 'rocm' | 'mixed' | 'unavailable';
  note: string | null;
  gpus: Array<{
    index: number;
    name: string;
    tempC: number | null;
    utilPct: number | null;
    powerW: number | null;
    fanPct: number | null;
    fanRpm: number | null;
    clockMhz: number | null;
    memClockMhz: number | null;
    memUsedMb: number | null;
    memTotalMb: number | null;
  }>;
  at: number;
}

interface AppSettings {
  startMiningOnLaunch: boolean;
  minimizeToTray: boolean;
  updateChannel: 'stable' | 'beta';
  notifications: boolean;
  language?: UiLang;
}

interface ZionApi {
  config: { get: () => Promise<AppConfig>; save: (patch: unknown) => Promise<unknown> };
  mining: {
    start: (config?: unknown) => Promise<{ success: boolean; error?: string }>;
    applyConfig: (patch: unknown) => Promise<{ success: boolean; applied: string; error?: string }>;
    stop: () => Promise<{ success: boolean }>;
    stats: () => Promise<StatsEvent>;
    onStats: (cb: (stats: StatsEvent) => void) => () => void;
  };
  gpus: { info: (force?: boolean) => Promise<GpuInfo>; devices: () => Promise<GpuDevice[]>; benchmark: () => Promise<unknown> };
  shareEventsTail: (limit?: number) => Promise<{ events: ShareEventPayload[] }>;
  onShareEvent: (cb: (event: ShareEventPayload) => void) => () => void;
  telemetry: { read: () => Promise<GpuTelemetry> };
  coins: {
    addresses: (id: string) => Promise<{
      ok: boolean;
      zion?: string | null;
      evm?: string | null;
      bitcoin?: string | null;
      solana?: string | null;
      qtc?: string | null;
      prl?: string | null;
      error?: string;
    }>;
    qtcBalance: (address: string) => Promise<{ ok: boolean; balance?: number; error?: string }>;
  };
  settings: {
    get: () => Promise<AppSettings>;
    save: (patch: Partial<AppSettings>) => Promise<{ success: boolean; settings: AppSettings }>;
  };
  wallet: {
    list: () => Promise<WalletRecord[]>;
    generate: (label: string) => Promise<WalletRecord>;
    importMnemonic: (label: string, mnemonic: string) => Promise<WalletRecord>;
    importSecretKey: (label: string, secretKey: string) => Promise<WalletRecord>;
    revealSeed: (id: string) => Promise<{ success: boolean; secret?: string; error?: string }>;
    qr: (id: string) => Promise<{ success: boolean; dataUrl?: string; address?: string; error?: string }>;
    backup: (id: string) => Promise<{ success: boolean; path?: string; error?: string }>;
    balance: (id: string) => Promise<{
      ok: boolean;
      balanceZion?: number;
      flowers?: number;
      utxos?: number;
      error?: string;
    }>;
    history: (id: string, limit?: number) => Promise<{ ok: boolean; result?: unknown; error?: string }>;
    tx: (txid: string) => Promise<{ ok: boolean; result?: unknown; error?: string }>;
    send: (req: {
      id: string;
      to: string;
      amount: number;
      memo?: string;
      confirmed: boolean;
    }) => Promise<{ sent: boolean; txId: string | null; error?: string }>;
    consolidate: (req: {
      id: string;
      rounds?: number;
      confirmed: boolean;
    }) => Promise<{ sent: boolean; txId: string | null; error?: string }>;
    validate: (address: string) => Promise<{ valid: boolean }>;
  };
  pool: {
    info: () => Promise<PoolInfo>;
    miner: (address: string) => Promise<MinerPoolInfo>;
  };
  coinsExtra: {
    qtcDetail: (address: string) => Promise<{
      ok: boolean;
      balanceQtc?: number | null;
      nonce?: number | null;
      history?: Array<{
        direction: 'in' | 'out';
        counterparty: string | null;
        amountQtc: number;
        height: number | null;
        ts: number | string | null;
      }>;
      error?: string;
    }>;
    prlDetail: (address: string) => Promise<{
      ok: boolean;
      balancePrl?: number | null;
      utxoUnspent?: number | null;
      history?: Array<{
        txid: string | null;
        direction: 'in' | 'out';
        amountPrl: number;
        confirmations: number | null;
        ts: number | string | null;
      }>;
      error?: string;
    }>;
    qtcSend: (req: { id: string; to: string; amountQtc: number; confirmed: boolean }) => Promise<{
      ok: boolean;
      txHash?: string;
      error?: string;
    }>;
  };
  nodeExtra: {
    detail: () => Promise<{
      running: boolean;
      height: number | null;
      peers: number | null;
      peerList: Array<{ address?: string; height?: number | null }> | null;
      mempoolSize: number | null;
      mempoolBytes: number | null;
    }>;
  };
  ai: {
    status: () => Promise<{ available: boolean }>;
    chat: (prompt: string) => Promise<{
      ok: boolean;
      answer?: string;
      model?: string | null;
      offline?: boolean;
      error?: string;
    }>;
  };
  node: {
    start: () => Promise<{ success: boolean; error?: string }>;
    stop: () => Promise<{ success: boolean }>;
    status: () => Promise<{ running: boolean; pid: number | null; height: number | null; error?: string }>;
  };
  theme?: {
    set: (theme: 'dark' | 'parchment') => Promise<{ theme: 'dark' | 'parchment' }>;
  };
  engine?: {
    backToEngine: () => Promise<{ success: boolean }>;
    onTheme: (cb: (theme: 'dark' | 'parchment') => void) => () => void;
    onNavigate: (cb: (tab: string) => void) => () => void;
  };
  zis: {
    loginUrl: () => Promise<{ success: boolean; url?: string }>;
    me: () => Promise<{ authenticated: boolean; user?: { displayName?: string } }>;
    logout: () => Promise<unknown>;
  };
  update: {
    check: () => Promise<{ success: boolean; decision?: unknown; error?: string }>;
    download: () => Promise<{ success: boolean; error?: string }>;
    install: () => Promise<{ success: boolean; error?: string }>;
    settings: () => Promise<{
      channel: string;
      feed: string;
      licenceValid: boolean;
      licenceMasked: string;
      currentVersion: string;
      graceEndsAt: number | null;
    }>;
    onEvent: (cb: (event: { event: string; payload?: unknown }) => void) => () => void;
  };
  licence: {
    get: () => Promise<{ masked: string; valid: boolean; inGrace: boolean; graceEndsAt: number | null }>;
    set: (key: string) => Promise<{ success: boolean; error?: string; masked?: string; grace?: boolean }>;
    validate: () => Promise<{
      valid: boolean;
      online: boolean;
      reason?: string;
      inGrace: boolean;
      graceEndsAt: number | null;
    }>;
  };
  app: {
    logs: () => Promise<{ success: boolean }>;
    logsTail: (limit?: number) => Promise<{ lines: string[] }>;
    openExternal: (url: string) => Promise<{ success: boolean }>;
    openApp: (url: string) => Promise<{ success: boolean; error?: string }>;
    autostart: {
      get: () => Promise<{ enabled: boolean; supported?: boolean }>;
      set: (enabled: boolean) => Promise<{ success: boolean; enabled?: boolean; error?: string }>;
    };
    confirm: (opts: {
      title?: string;
      message?: string;
      detail?: string;
      confirmLabel?: string;
      destructive?: boolean;
    }) => Promise<{ confirmed: boolean }>;
  };
}

declare global {
  interface Window {
    zion: ZionApi;
  }
}

/* ── helpers ─────────────────────────────────────────────────────────── */

const $ = <T extends HTMLElement>(id: string): T => document.getElementById(id) as T;
const api = (): ZionApi => window.zion;

function msg(id: string, text: string, kind: 'ok' | 'err' | 'warn' | 'muted' = 'muted'): void {
  const el = document.getElementById(id);
  if (!el) return;
  el.textContent = text;
  el.className = `msg ${kind === 'muted' ? '' : kind}`;
}

function fmtUptime(sec: number): string {
  if (!sec || sec <= 0) return '';
  const h = Math.floor(sec / 3600);
  const m = Math.floor((sec % 3600) / 60);
  const s = Math.floor(sec % 60);
  return h > 0 ? `${h} h ${m} min` : m > 0 ? `${m} min ${s} s` : `${s} s`;
}

function fmtVram(mb: number): string {
  if (!mb) return '—';
  return mb >= 1024 ? `${(mb / 1024).toFixed(1)} GB` : `${mb} MB`;
}

function fmtHashrate(hps: number): string {
  if (!Number.isFinite(hps) || hps <= 0) return '0 H/s';
  const units = ['H/s', 'kH/s', 'MH/s', 'GH/s', 'TH/s'];
  let value = hps;
  let unit = 0;
  while (value >= 1000 && unit < units.length - 1) {
    value /= 1000;
    unit += 1;
  }
  return `${value.toFixed(value >= 100 ? 0 : value >= 10 ? 1 : 2)} ${units[unit]}`;
}

/** Formát hashrate s volitelnou vynucenou jednotkou (klik na KPI to cykluje). */
function fmtHashrateUnit(hps: number, unit: typeof hashrateUnit): string {
  if (unit === 'auto') return fmtHashrate(hps);
  const units = ['H/s', 'kH/s', 'MH/s', 'GH/s', 'TH/s'];
  const idx = units.indexOf(unit);
  if (idx < 0) return fmtHashrate(hps);
  const value = hps / Math.pow(1000, idx);
  return `${value.toFixed(value >= 100 ? 0 : value >= 10 ? 1 : 2)} ${unit}`;
}

/** Průměr hashrate za posledních `ms` milisekund z historie (vzorky ~2 s). */
function avgHashrate(ms: number, now = Date.now()): number | null {
  const cutoff = now - ms;
  const vals = hashrateHistory.filter((s) => s.t >= cutoff).map((s) => s.v);
  if (vals.length === 0) return null;
  return vals.reduce((a, b) => a + b, 0) / vals.length;
}

/** Načte perzistentní historii (posledních 24 h) — po restartu appky. */
function restoreHashrateHistory(): void {
  try {
    const raw = localStorage.getItem(HISTORY_STORE_KEY);
    if (!raw) return;
    const parsed = JSON.parse(raw) as { samples?: Array<{ t: number; v: number }>; max?: number };
    const cutoff = Date.now() - HISTORY_STORE_AGE_MS;
    for (const s of parsed.samples ?? []) {
      if (s && Number.isFinite(s.t) && Number.isFinite(s.v) && s.t >= cutoff) {
        hashrateHistory.push({ t: s.t, v: s.v });
      }
    }
    if (hashrateHistory.length > HISTORY_STORE_MAX) {
      hashrateHistory.splice(0, hashrateHistory.length - HISTORY_STORE_MAX);
    }
    hashrateMax = Math.max(hashrateMax, parsed.max ?? 0, ...hashrateHistory.map((s) => s.v));
  } catch {
    /* localStorage může být unavailable — historie je bonus, ne kritická */
  }
}

/** Uloží historii (throttled — nejvýš jednou za 30 s). */
function scheduleHistorySave(): void {
  if (historySaveTimer) return;
  historySaveTimer = setTimeout(() => {
    historySaveTimer = null;
    try {
      const cutoff = Date.now() - HISTORY_STORE_AGE_MS;
      const samples = hashrateHistory.filter((s) => s.t >= cutoff).slice(-HISTORY_STORE_MAX);
      localStorage.setItem(HISTORY_STORE_KEY, JSON.stringify({ samples, max: hashrateMax }));
    } catch {
      /* ignore */
    }
  }, 30_000);
}

/* ── stav ────────────────────────────────────────────────────────────── */

let config: AppConfig | null = null;
let wallets: WalletRecord[] = [];
let activeWallet: string | null = null;
let currentStats: StatsEvent | null = null;
/** Modely GPU z posledního `gpus.info()` — pro hint ve KPI, než dorazí stats. */
let gpuModelHint = '';
/** Historie hashrate pro sparkline + okna (vzorek každé ~2 s). */
const hashrateHistory: Array<{ t: number; v: number }> = [];
const HISTORY_LEN = 450; // ~15 min při 2s pollu
/** Perzistence: až 24 h historie v localStorage (přežije restart). */
const HISTORY_STORE_KEY = 'zion.hashrate.v1';
const HISTORY_STORE_MAX = 2000;
const HISTORY_STORE_AGE_MS = 24 * 60 * 60_000;
let hashrateMax = 0;
let historySaveTimer: NodeJS.Timeout | null = null;
/** Jednotka hashrate: 'auto' = automatická, jinak vynucená (H/s…TH/s). */
let hashrateUnit: 'auto' | 'H/s' | 'kH/s' | 'MH/s' | 'GH/s' | 'TH/s' = 'auto';
/** Historie hashrate per GPU (min/avg/max + sparkline v kartě karty). */
const gpuHrHistory = new Map<number, Array<{ t: number; v: number }>>();
/** Historie hashrate per stream (průměr 60 s v kartě streamu). */
const streamHrHistory = new Map<string, Array<{ t: number; v: number }>>();
/** Přijaté share v čase — pro „Rate" (share/min). */
const shareRateHistory: Array<{ t: number; accepted: number }> = [];
const GPU_HISTORY_LEN = 150;
/** Posledni nactena telemetrie GPU (pro mapovani hashrate na karty). */
let lastTelemetry: GpuTelemetry | null = null;
/** Výška posledního dotazu na lokální node (null = node neběží). */
let lastNodeHeight: number | null = null;
const STREAM_HISTORY_LEN = 90;
let poolInfoCache: PoolInfo | null = null;
const shareEvents: ShareEventPayload[] = [];
let logsTimer: NodeJS.Timeout | null = null;
let unsubscribeStats: (() => void) | null = null;
let unsubscribeShares: (() => void) | null = null;

/* ── first-run wizard ────────────────────────────────────────────────── */

const WIZARD_KEY = 'zion.wizard.v1';
let wizardStep = 1;

function openWizard(): void {
  wizardStep = 1;
  $('wizard').hidden = false;
  void renderWizard();
}

function closeWizard(): void {
  $('wizard').hidden = true;
  localStorage.setItem(WIZARD_KEY, '1');
}

async function renderWizard(): Promise<void> {
  for (const section of Array.from(document.querySelectorAll<HTMLElement>('#wizard [data-wiz]'))) {
    section.hidden = Number(section.dataset.wiz) !== wizardStep;
  }
  const dots = Array.from(document.querySelectorAll<HTMLElement>('#wiz-steps span'));
  dots.forEach((dot, i) => dot.classList.toggle('on', i < wizardStep));

  const titles = ['Vítej v ZIONu', 'Hardware', 'Peněženka', 'Plán těžby', 'Hotovo'];
  $('wiz-title').textContent = titles[wizardStep - 1] ?? '';
  $<HTMLButtonElement>('wiz-back').disabled = wizardStep === 1;
  $<HTMLButtonElement>('wiz-next').textContent =
    wizardStep === 5 ? 'Spustit těžbu' : wizardStep === 3 ? 'Pokračovat' : 'Pokračovat';

  if (wizardStep === 2) {
    const info = await api().gpus.info();
    const hw = info.profile;
    if (hw) {
      const gpuText = hw.devices.length
        ? hw.devices
            .map((d) => `${d.name} (${d.backend || hw.gpuBackend}, ${d.cus} CU, ${(d.vramMb / 1024).toFixed(1)} GB)`)
            .join(' · ')
        : 'žádná — těží se na CPU';
      const planText = hw.plan ? ` · plán: ${hw.plan.modeName}` : '';
      $('wiz-hw').textContent =
        `CPU: ${hw.cpuModel} (${hw.cpuPhysical}/${hw.cpuLogical} jader) · GPU: ${gpuText}${planText}`;
    } else {
      $('wiz-hw').textContent =
        'Hardware se nepodařilo zjistit — klient zkusí auto-detekci při startu.';
    }
  }

  if (wizardStep === 4) {
    const cfg = config?.miningConfig;
    const isPublic = config?.edition === 'public';
    $('wiz-plan').textContent = isPublic
      ? 'Boost edice: těžíš ZION a dostáváš ZION. Na pozadí běží dva boost streamy, které financují vývoj, liquiditu a odměny. Nejsou to tvoje coiny a nemusíš se o ně starat.'
      : 'VIP edice: ZION + GPU stream + CPU stream + volitelný druhý GPU stream. Coiny a profit router můžeš změnit v záložce Těžit.';
    $('wiz-streams').textContent = cfg
      ? cfg.streams.map((st) => `${st.coin}${st.enabled ? '' : ' (vypnuto)'}`).join(' · ')
      : '';
  }

  if (wizardStep === 5) {
    $('wiz-done-text').textContent = wallets.length
      ? `Peněženka ${wallets[0].label || wallets[0].address.slice(0, 10)}… je připravená.`
      : 'Bez peněženky těžba nezačne — můžeš ji vytvořit i později v záložce Peněženka.';
  }
}

async function wizardNext(): Promise<void> {
  if (wizardStep === 3 && wallets.length === 0) {
    msg('wiz-wallet-msg', 'Nejdřív vytvoř nebo importuj peněženku.', 'warn');
    return;
  }
  if (wizardStep === 5) {
    if (wallets.length > 0) {
      const res = await api().mining.start({ walletAddress: wallets[0].address });
      if (!res.success) msg('dash-msg', `Těžbu se nepodařilo spustit: ${res.error ?? ''}`, 'err');
    }
    closeWizard();
    switchTab('dash');
    return;
  }
  wizardStep = Math.min(5, wizardStep + 1);
  await renderWizard();
}

function wizardBack(): void {
  wizardStep = Math.max(1, wizardStep - 1);
  void renderWizard();
}

/* ── modální okno (text / seed) ──────────────────────────────────────── */

let modalCopyValue = '';
/** Akce tlačítka „Zavřít“ — `askText` si ji dočasně přepíše (jinak by
 *  sdílený handler smazal textarea dřív, než se stihne přečíst). */
let modalCloseAction: (() => void) | null = null;

function openModal(opts: {
  title: string;
  text?: string;
  secret?: string;
  copy?: boolean;
}): void {
  $('modal-title').textContent = opts.title;
  $('modal-text').textContent = opts.text ?? '';
  const secret = $<HTMLTextAreaElement>('modal-secret');
  const copy = $<HTMLButtonElement>('modal-copy');
  if (typeof opts.secret === 'string') {
    secret.hidden = false;
    secret.value = opts.secret;
    modalCopyValue = opts.secret;
    copy.hidden = opts.copy !== true;
  } else {
    secret.hidden = true;
    secret.value = '';
    modalCopyValue = '';
    copy.hidden = true;
  }
  $('modal').hidden = false;
}

function closeModal(): void {
  $('modal').hidden = true;
  $<HTMLTextAreaElement>('modal-secret').value = '';
  modalCopyValue = '';
}

/** Zeptá se na text (náhrada `window.prompt`, které v Electronu nefunguje). */
function askText(title: string, text: string): Promise<string | null> {
  return new Promise((resolve) => {
    const backdrop = $('modal');
    const area = $<HTMLTextAreaElement>('modal-secret');
    $('modal-title').textContent = title;
    $('modal-text').textContent = text;
    area.hidden = false;
    area.value = '';
    area.placeholder = 'sem vlož hodnotu';
    $('modal-copy').hidden = true;
    const button = $<HTMLButtonElement>('modal-close');
    button.textContent = 'Uložit';
    const done = (value: string | null): void => {
      modalCloseAction = null;
      button.textContent = 'Zavřít';
      area.placeholder = '';
      area.hidden = true;
      area.value = '';
      backdrop.hidden = true;
      backdrop.removeEventListener('click', onCancel);
      resolve(value);
    };
    const onCancel = (event: MouseEvent): void => {
      if (event.target === backdrop) done(null);
    };
    // Čte se **před** skrytím textarea (sdílený closeModal by ji vyprázdnil).
    modalCloseAction = () => done(area.value.trim() || null);
    backdrop.addEventListener('click', onCancel);
    backdrop.hidden = false;
    area.focus();
  });
}

/* ── dashboard helpery (Engine B, XMRig-style) ────────────────────────── */

/** Bezpečné nastavení textu (element nemusí v dané edici existovat). */
function setText(id: string, text: string): void {
  const el = document.getElementById(id);
  if (el) el.textContent = text;
}

/** HH:MM:SS (XMRig styl). */
function fmtClock(sec: number): string {
  const s = Math.max(0, Math.floor(sec || 0));
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const ss = s % 60;
  return [h, m, ss].map((v) => String(v).padStart(2, '0')).join(':');
}

/** Průměr vzorků za posledních `ms` (null = žádná data). */
function avgSamples(samples: Array<{ t: number; v: number }>, ms: number, now = Date.now()): number | null {
  const cutoff = now - ms;
  const vals = samples.filter((x) => x.t >= cutoff).map((x) => x.v);
  if (vals.length === 0) return null;
  return vals.reduce((a, b) => a + b, 0) / vals.length;
}

/** Minimum a maximum vzorků za posledních `ms`. */
function minMaxSamples(
  samples: Array<{ t: number; v: number }>,
  ms: number,
  now = Date.now(),
): { min: number; max: number } | null {
  const cutoff = now - ms;
  const vals = samples.filter((x) => x.t >= cutoff).map((x) => x.v);
  if (vals.length === 0) return null;
  return { min: Math.min(...vals), max: Math.max(...vals) };
}

/** Přidá vzorek do historie (drží posledních `len` bodů). */
function pushSample(
  history: Map<number, Array<{ t: number; v: number }>>,
  key: number,
  value: number,
  len: number,
): void {
  const list = history.get(key) ?? [];
  list.push({ t: Date.now(), v: value });
  if (list.length > len) list.splice(0, list.length - len);
  history.set(key, list);
}

/** Nakreslí sparkline do canvasu (bez knihovny). */
function drawSpark(
  canvas: HTMLCanvasElement | null,
  values: number[],
  opts: { fill: string; stroke: string; height?: number } = { fill: 'rgba(231,170,75,0.28)', stroke: '#e7aa4b' },
): void {
  if (!canvas) return;
  const ctx = canvas.getContext('2d');
  if (!ctx) return;
  const dpr = window.devicePixelRatio || 1;
  const cssWidth = canvas.clientWidth || 240;
  const cssHeight = canvas.clientHeight || opts.height || 40;
  if (canvas.width !== Math.round(cssWidth * dpr) || canvas.height !== Math.round(cssHeight * dpr)) {
    canvas.width = Math.round(cssWidth * dpr);
    canvas.height = Math.round(cssHeight * dpr);
  }
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.clearRect(0, 0, cssWidth, cssHeight);
  if (values.length < 2) return;
  const max = Math.max(...values) * 1.15 || 1;
  const stepX = cssWidth / Math.max(1, values.length - 1);
  const y = (v: number): number => cssHeight - (v / max) * (cssHeight - 6) - 3;
  const grad = ctx.createLinearGradient(0, 0, 0, cssHeight);
  grad.addColorStop(0, opts.fill);
  grad.addColorStop(1, 'rgba(231, 170, 75, 0.02)');
  ctx.beginPath();
  ctx.moveTo(0, cssHeight);
  values.forEach((v, i) => ctx.lineTo(i * stepX, y(v)));
  ctx.lineTo((values.length - 1) * stepX, cssHeight);
  ctx.closePath();
  ctx.fillStyle = grad;
  ctx.fill();
  ctx.beginPath();
  values.forEach((v, i) => (i === 0 ? ctx.moveTo(0, y(v)) : ctx.lineTo(i * stepX, y(v))));
  ctx.strokeStyle = opts.stroke;
  ctx.lineWidth = 1.5;
  ctx.lineJoin = 'round';
  ctx.stroke();
}

/* ── hlavička a přehled ─────────────────────────────────────────────── */

function renderHeader(): void {
  if (!config) return;
  $('product').textContent = config.productName;
  $('edition').textContent = config.edition === 'public' ? 'Public · Boost' : 'VIP';
  $('version').textContent = `v${config.version}`;
  $('footer-left').textContent = `ZION TerraNova · ${config.productName}`;
  $('footer-right').textContent =
    config.edition === 'public' ? 'BOOST streamy podporují rozvoj ZIONu' : 'VIP · plné GPU streamy';
  $('about-text').textContent =
    config.edition === 'public'
      ? 'Těžíš ZION a dostáváš ZION. Na pozadí běží dva pomocné (boost) streamy, které financují vývoj, liquiditu a odměny. Nejsou to tvoje coiny a nemusíš se o ně starat.'
      : 'VIP edice: plná sada GPU streamů, výběr coinů a profit router. Peněženka je non-custodial, seed zůstává v OS keychainu.';
  const heroBadge = document.getElementById('hero-badge-edition');
  if (heroBadge) heroBadge.textContent = config.edition === 'public' ? 'Boost' : 'VIP · plný přístup';
  const heroSub = document.getElementById('hero-sub');
  if (heroSub) {
    heroSub.textContent =
      config.edition === 'public'
        ? 'Těžíš ZION a dostáváš ZION. Boost streamy běží na pozadí a financují rozvoj sítě.'
        : 'VIP: plné GPU streamy, výběr coinů a profit router. Peněženka je non-custodial.';
  }
  syncCoinSelects();
  if (config.edition === 'vip') {
    $('tab-node').hidden = false;
    $('tab-more').hidden = false;
  } else {
    // Public: žádné detaily streamů ani GPU — jen „Boost je aktivní“.
    const streamCard = document.getElementById('stream-card');
    if (streamCard) streamCard.hidden = true;
    const gpuCard = document.getElementById('gpu-card-wrap');
    if (gpuCard) gpuCard.hidden = true;
    const boost = document.getElementById('boost-card');
    if (boost) boost.hidden = false;
  }
}

function renderStats(stats: StatsEvent | null): void {
  currentStats = stats;
  const state = stats?.state ?? config?.mining ?? 'idle';
  const pill = $('state-pill');
  const label: Record<string, string> = {
    running: 'těží',
    starting: 'spouští se',
    stopping: 'zastavuje se',
    idle: 'pauza',
    stopped: 'pauza',
  };
  // Stav = barevná tečka + text (ikona „play" u pauzy by mátla).
  const dot = `<span class="pill-dot${state === 'running' ? ' on' : ''}"></span>`;
  pill.innerHTML = `${dot}${label[state] ?? state}`;
  pill.className = `pill ${state === 'running' ? 'running' : state === 'idle' || state === 'stopped' ? 'stopped' : 'starting'}`;
  $('hashrate-top').textContent = stats?.reachable
    ? fmtHashrateUnit(primaryHashrate(stats), hashrateUnit)
    : '—';

  const running = state === 'running' || state === 'starting';
  const now = Date.now();
  const primaryHr = primaryHashrate(stats);
  if (stats?.reachable) {
    hashrateHistory.push({ t: now, v: primaryHr });
    if (hashrateHistory.length > HISTORY_STORE_MAX) hashrateHistory.splice(0, hashrateHistory.length - HISTORY_STORE_MAX);
    if (primaryHr > hashrateMax) hashrateMax = primaryHr;
    scheduleHistorySave();
  } else if (hashrateHistory.length > 0 && !running) {
    hashrateHistory.length = 0;
    hashrateMax = 0;
    try {
      localStorage.removeItem(HISTORY_STORE_KEY);
    } catch {
      /* ignore */
    }
  }

  /* ── Hashrate karta (XMRig: 10s / 60s / 15m / max + sparkline) ── */
  setText('st-hashrate', stats?.reachable ? fmtHashrateUnit(primaryHr, hashrateUnit) : '—');
  setText('st-hashrate-unit', hashrateUnit === 'auto' ? 'automaticky' : hashrateUnit);
  const w10 = avgHashrate(10_000, now);
  const w60 = avgHashrate(60_000, now);
  const w15 = avgHashrate(15 * 60_000, now);
  setText('st-hr-10s', stats?.reachable ? fmtHashrateUnit(w10 ?? primaryHr, hashrateUnit) : '—');
  setText('st-hr-60s', stats?.reachable ? fmtHashrateUnit(w60 ?? primaryHr, hashrateUnit) : '—');
  setText('st-hr-15m', stats?.reachable ? fmtHashrateUnit(w15 ?? primaryHr, hashrateUnit) : '—');
  setText('st-hr-max', hashrateMax > 0 ? fmtHashrateUnit(hashrateMax, hashrateUnit) : '—');
  drawSpark(document.getElementById('st-spark') as HTMLCanvasElement | null, hashrateHistory.slice(-HISTORY_LEN).map((x) => x.v));

  /* ── Shares ── */
  const accepted = stats?.streams.reduce((s, x) => s + x.accepted, 0) ?? 0;
  const rejected = stats?.streams.reduce((s, x) => s + x.rejected, 0) ?? 0;
  const total = accepted + rejected;
  const eff = total > 0 ? (accepted / total) * 100 : null;
  setText('st-shares', `${accepted} / ${rejected}`);
  setText('sess-accepted', String(accepted));
  setText('sess-rejected', String(rejected));
  setText('sess-efficiency', eff != null ? `${eff.toFixed(1)} %` : '—');

  // Rate (share/min) z historie přijatých share.
  shareRateHistory.push({ t: now, accepted });
  while (shareRateHistory.length > 0 && now - shareRateHistory[0].t > 5 * 60_000) shareRateHistory.shift();
  const first = shareRateHistory[0];
  const rate =
    first && now - first.t > 5000 && accepted > first.accepted
      ? ((accepted - first.accepted) / ((now - first.t) / 60_000)).toFixed(2)
      : '—';
  setText('st-share-rate', `${rate}/min`);

  // Latency = průměr posledních akceptovaných share (miner hlásí latency_ms).
  const latencies = shareEvents.filter((e) => e.kind === 'accepted' && e.latencyMs != null).slice(-20);
  const avgLatency =
    latencies.length > 0 ? latencies.reduce((a, e) => a + (e.latencyMs ?? 0), 0) / latencies.length : null;
  setText('st-latency', avgLatency != null ? `${avgLatency.toFixed(0)} ms` : '—');

  /* ── Uptime ── */
  setText('st-uptime', fmtClock(stats?.uptimeSec ?? 0));
  setText('sess-uptime', stats?.uptimeSec ? fmtClock(stats.uptimeSec) : '—');
  setText('st-shares-total', String(total));
  setText('st-streams', String(stats?.streams.length ?? 0));

  /* ── Difficulty / algoritmus / výška ── */
  const pool = poolInfoCache?.stats;
  setText('st-difficulty', pool?.servedDifficulty ? String(pool.servedDifficulty) : '—');
  setText('st-blocks', String(pool?.blocksFound ?? 0));
  setText('st-blocks-confirmed', String(pool?.blocksConfirmed ?? 0));
  setText('st-blocks-pending', String(pool?.blocksPending ?? 0));
  const algo = stats?.streams.find((x) => x.algo)?.algo ?? '';
  setText('st-algo', algo || '—');
  const shareHeight = [...shareEvents].reverse().find((e) => e.height != null)?.height ?? null;
  const height = stats?.streams.find((x) => x.height)?.height ?? shareHeight ?? lastNodeHeight;
  setText('st-height', height != null ? String(height) : '—');

  /* ── Hardware ── */
  const gpuEntries = Object.entries(stats?.gpuHashrate ?? {}).filter(
    ([k, v]) => /^gpu\d+$/i.test(k) && v > 0,
  );
  // Součet per karta (telemetrie ví, kdo je kdo — `gpuHashrate` se překrývá).
  const perCard = lastTelemetry?.gpus ?? [];
  const gpuSum =
    perCard.length > 0
      ? perCard.reduce((sum, card) => sum + gpuHashrateFor(card.index, stats), 0)
      : gpuEntries.reduce((a, [, v]) => a + v, 0);
  setText('st-threads', String(config?.miningConfig.threads ?? 0));
  setText('st-cpu-hr', stats?.cpuHashrate ? fmtHashrateUnit(stats.cpuHashrate, hashrateUnit) : '—');
  setText('st-gpu-hr', gpuSum > 0 ? fmtHashrateUnit(gpuSum, hashrateUnit) : '—');
  setText('st-device', gpuModelHint || stats?.devices?.map((d) => d.model).join(' · ') || '—');

  // Header stav + backend.
  const statusEl = document.getElementById('eb-status');
  if (statusEl) {
    statusEl.textContent = label[state] ?? state;
    statusEl.className = `eb-status${state === 'running' ? ' on' : state === 'idle' || state === 'stopped' ? '' : ' busy'}`;
  }
  setText('eb-backend', `Backend: ${config?.miningConfig.gpuBackend ?? 'auto'}`);
  setText('eb-chip', `ZION v${config?.version ?? '3.3'} · Mainnet`);
  const trinityStatus = document.getElementById('trinity-status');
  if (trinityStatus) {
    trinityStatus.textContent = running ? 'Těží' : 'Pauza';
    trinityStatus.className = `pill ${running ? 'running' : 'stopped'}`;
  }

  // Relace (karta) — zachováme původní rozložení, přidáme session metriky.
  const sess = $('session-stats');
  if (sess) {
    if (!stats?.reachable || total === 0) {
      sess.innerHTML = `<div class="muted">${running ? 'čekám na první share…' : 'Miner neběží.'}</div>`;
    } else {
      sess.innerHTML = [
        `<div class="kpi" style="font-size:18px">${fmtUptime(stats.uptimeSec)}</div><div class="hint">uptime</div>`,
        `<div class="kpi" style="font-size:18px">${eff != null ? `${eff.toFixed(1)} %` : '—'}</div><div class="hint">efektivita share</div>`,
        `<div class="kpi" style="font-size:18px">${total}</div><div class="hint">celkem share</div>`,
        ...(gpuEntries.length
          ? gpuEntries.map(
              ([k, v]) =>
                `<div class="kpi" style="font-size:18px">${fmtHashrateUnit(v, hashrateUnit)}</div><div class="hint">${k}</div>`,
            )
          : stats.cpuHashrate > 0
            ? [`<div class="kpi" style="font-size:18px">${fmtHashrateUnit(stats.cpuHashrate, hashrateUnit)}</div><div class="hint">CPU</div>`]
            : []),
      ].join('');
    }
  }

  renderTrinity(stats);
  renderGpuHashHistory(stats);
}

/* ── stream karty (Trinity) ─────────────────────────────────────────── */

const STREAM_CARDS: Array<{ id: MiningStream['id']; label: string }> = [
  { id: 'zion', label: 'Stream 1 · ZION' },
  { id: 'gpu', label: 'Stream 2 · GPU' },
  { id: 'cpu', label: 'Stream 3 · CPU' },
];

/** Najde stream v live statistikách podle coinu (nebo enginu). */
function findLiveStream(
  stats: StatsEvent | null,
  coin: string,
  engine?: string,
): StatsEvent['streams'][number] | undefined {
  if (!stats) return undefined;
  const upper = coin.toUpperCase();
  return (
    stats.streams.find((s) => (s.coin ?? '').toUpperCase() === upper) ??
    (engine ? stats.streams.find((s) => s.engine === engine) : undefined)
  );
}

/** Nastaví coin streamu (GPU = QTU/PRL, CPU = VRSC) a znovu aplikuje config. */
async function applyCoinSelection(id: 'gpu' | 'cpu', coin: string): Promise<void> {
  const cfg = config?.miningConfig;
  if (!cfg) return;
  const streams = cfg.streams.map((s) =>
    s.id === id
      ? { ...s, coin: coin || (id === 'gpu' ? 'QTU' : 'VRSC'), enabled: coin !== '' }
      : { ...s },
  );
  const patch: Record<string, unknown> = { streams };
  if (id === 'gpu') patch.srb = { ...(cfg.srb ?? {}), enabled: coin !== '' };
  const res = await api().mining.applyConfig(patch);
  if (!res.success) {
    msg('dash-msg', res.error ?? 'změna coinu se nepovedla', 'err');
    syncCoinSelects();
    return;
  }
  config = await api().config.get();
  syncCoinSelects();
  renderTrinity(currentStats);
  await refreshDashHardware();
}

/** Srovná selecty s aktuálním configem. */
function syncCoinSelects(): void {
  const cfg = config?.miningConfig;
  if (!cfg) return;
  const gpu = cfg.streams.find((s) => s.id === 'gpu');
  const cpu = cfg.streams.find((s) => s.id === 'cpu');
  const gpuSel = document.getElementById('eb-coin-gpu') as HTMLSelectElement | null;
  const cpuSel = document.getElementById('eb-coin-cpu') as HTMLSelectElement | null;
  if (gpuSel) {
    const value = gpu?.enabled === false ? '' : (gpu?.coin ?? 'QTU').toUpperCase();
    gpuSel.value = ['QTU', 'PRL'].includes(value) ? value : 'QTU';
  }
  if (cpuSel) {
    const value = cpu?.enabled === false ? '' : (cpu?.coin ?? 'VRSC').toUpperCase();
    cpuSel.value = value === 'VRSC' ? 'VRSC' : '';
  }
}

function renderTrinity(stats: StatsEvent | null): void {
  const holder = document.getElementById('trinity-grid');
  if (!holder) return;
  const cfg = config?.miningConfig;
  if (!cfg) return;
  const now = Date.now();

  const cards = STREAM_CARDS.map(({ id, label }) => {
    const cfgStream = cfg.streams.find((s) => s.id === id);
    const coin = (cfgStream?.coin ?? '').toUpperCase() || (id === 'zion' ? 'ZION' : '—');
    const enabled = cfgStream?.enabled !== false;
    const live = findLiveStream(stats, coin, id === 'gpu' ? 'srbminer' : undefined);
    const hr = live?.hashrate ?? 0;
    const accepted = live?.accepted ?? 0;
    const rejected = live?.rejected ?? 0;
    const streamEff = accepted + rejected > 0 ? (accepted / (accepted + rejected)) * 100 : null;

    // Historie streamu → Avg 60s.
    const key = coin || id;
    if (hr > 0) {
      const list = streamHrHistory.get(key) ?? [];
      list.push({ t: now, v: hr });
      if (list.length > STREAM_HISTORY_LEN) list.splice(0, list.length - STREAM_HISTORY_LEN);
      streamHrHistory.set(key, list);
    }
    const avg60 = avgSamples(streamHrHistory.get(key) ?? [], 60_000, now);

    const lastShare = shareEvents.filter((e) => (e.coin ?? '').toUpperCase() === coin).slice(-1)[0];
    // Zapnutý stream, ale zatím bez dat = miner/sidecar se teprve rozjíždí.
    const status = !enabled ? 'inactive' : hr > 0 ? 'active' : live ? 'skipped' : 'starting';
    const statusText =
      status === 'active'
        ? 'těží'
        : status === 'skipped'
          ? 'přeskočeno'
          : status === 'starting'
            ? 'startuje'
            : 'vypnuto';

    return `<div class="eb-stream${enabled ? '' : ' off'}">
      <div class="eb-stream-head">
        <span class="eb-stream-label">${label}</span>
        <label class="eb-switch" title="${label} — zapnout/vypnout">
          <input type="checkbox" data-stream-toggle="${id}" ${enabled ? 'checked' : ''} />
          <span class="track"></span><span class="knob"></span>
        </label>
      </div>
      <div class="eb-hr">${hr > 0 ? fmtHashrateUnit(hr, hashrateUnit) : '—'}</div>
      <div class="eb-algo">${live?.algo ?? '—'}${live?.pool ? ` · ${live.pool}` : ''}</div>
      <div class="eb-stream-foot">
        <span>${accepted} / ${rejected}</span>
        <span class="eb-stream-status">${statusText}</span>
      </div>
      <div class="eb-detail">
        <div><span class="k">Avg 60s</span><span class="v">${avg60 != null ? fmtHashrateUnit(avg60, hashrateUnit) : '—'}</span></div>
        <div><span class="k">Eff.</span><span class="v">${streamEff != null ? `${streamEff.toFixed(1)} %` : '—'}</span></div>
        <div><span class="k">Last</span><span class="v">${lastShare ? new Date(lastShare.ts).toLocaleTimeString('cs-CZ') : '—'}</span></div>
      </div>
    </div>`;
  });

  holder.innerHTML = cards.join('');
  const note = document.getElementById('trinity-note');
  if (note) {
    const cpuStream = cfg.streams.find((s) => s.id === 'cpu');
    note.textContent =
      cpuStream?.enabled === false
        ? 'CPU stream je vypnutý. Přepínač ho zapne a miner ho rovnou rozjede.'
        : 'Streamy běží paralelně (Trinity). Přepínač zapíná/vypíná daný stream a hot-restartuje miner.';
  }
  holder.querySelectorAll<HTMLInputElement>('input[data-stream-toggle]').forEach((box) => {
    box.addEventListener('change', () => {
      void toggleStream(box.dataset.streamToggle as MiningStream['id'], box.checked);
    });
  });
}

/** Zapne/vypne stream (a u GPU streamu i SRBMiner sidecar). */
async function toggleStream(id: MiningStream['id'], enabled: boolean): Promise<void> {
  const cfg = config?.miningConfig;
  if (!cfg) return;
  const streams = cfg.streams.map((s) => (s.id === id ? { ...s, enabled } : { ...s }));
  const patch: Record<string, unknown> = { streams };
  if (id === 'gpu') patch.srb = { ...(cfg.srb ?? {}), enabled };
  const res = await api().mining.applyConfig(patch);
  if (!res.success) {
    msg('dash-msg', res.error ?? 'změna streamu se nepovedla', 'err');
    return;
  }
  config = await api().config.get();
  await refreshDashHardware();
  renderTrinity(currentStats);
}

function renderGpus(info: GpuInfo): void {
  const devices = info.profile?.devices ?? [];
  gpuModelHint = devices.map((d) => d.name).filter(Boolean).join(' · ');
  const plan = info.profile?.plan?.modeName;
  $('gpu-note').textContent = plan
    ? `Plán: ${plan}${info.profile?.cpuModel ? ` · ${info.profile.cpuModel}` : ''}`
    : info.profile
      ? `CPU: ${info.profile.cpuModel}`
      : 'Hardware profil nedostupný.';
}

/** Je karta AMD? (nvidia-smi = NVIDIA, SRBMiner = AMD.) */
function isAmdCard(name: string): boolean {
  return /amd|radeon|\brx\b|gfx|navi|vega/i.test(name);
}

/** Krátký název karty do UI: „GTX 1070 Ti · RX 5600 XT“. */
function shortGpuName(name: string): string {
  return name
    .replace(/\b(nvidia|geforce|amd|radeon)\b/gi, '')
    .replace(/\s+/g, ' ')
    .trim();
}

/**
 * Hashrate per GPU karta.
 *
 * `stats.gpuHashrate` není použitelný 1:1 — zion-miner čísel karty jako
 * `gpu0` a SRBMiner taky (`gpu0`), takže se překrývají. Místo toho se hashrate
 * vezme ze streamu: ZION stream = CUDA karta (NVIDIA), SRBMiner stream = AMD.
 */
function gpuHashrateFor(index: number, stats: StatsEvent | null): number {
  if (!stats) return 0;
  const card = lastTelemetry?.gpus.find((g) => g.index === index);
  const name = card?.name ?? '';
  if (isAmdCard(name)) {
    // AMD = SRBMiner sidecar. Bez SRB streamu nemá hashrate — nepropadáme
    // na ZION (jinak by se hashrate NVIDIA připsal AMD kartě).
    const srb = stats.streams.find((s) => s.engine === 'srbminer');
    return srb?.hashrate ?? 0;
  }
  const zion = stats.streams.find((s) => (s.coin ?? '').toUpperCase() === 'ZION' || s.id === 0);
  if (zion) return zion.hashrate;
  return stats.gpuHashrate?.[`gpu${index}`] ?? 0;
}

/** Hlavní hashrate = ZION stream (jako v referenčním agentu), fallback total. */
function primaryHashrate(stats: StatsEvent | null): number {
  if (!stats) return 0;
  const zion = stats.streams.find((s) => (s.coin ?? '').toUpperCase() === 'ZION' || s.id === 0);
  if (zion && zion.hashrate > 0) return zion.hashrate;
  const gpu = Object.values(stats.gpuHashrate ?? {}).reduce((a, b) => a + b, 0);
  return gpu > 0 ? gpu : stats.totalHashrate;
}

/** Uloží hashrate do historie per karta (min/avg/max + sparkline). */
function renderGpuHashHistory(stats: StatsEvent | null): void {
  if (!lastTelemetry) return;
  for (const card of lastTelemetry.gpus) {
    const hr = gpuHashrateFor(card.index, stats);
    if (hr > 0) pushSample(gpuHrHistory, card.index, hr, GPU_HISTORY_LEN);
  }
}

/** Nastavení: načte hodnoty (settings.json + autostart z OS) a vykreslí je. */
async function refreshSettings(): Promise<void> {
  const [settings, autostart] = await Promise.all([
    api().settings.get(),
    api().app.autostart.get(),
  ]);
  const set = (id: string, checked: boolean): void => {
    const el = document.getElementById(id) as HTMLInputElement | null;
    if (el) el.checked = checked;
  };
  set('set-autostart', autostart.enabled === true);
  set('set-start-mining', settings.startMiningOnLaunch);
  set('set-tray', settings.minimizeToTray);
  set('set-notifications', settings.notifications);
  const channel = document.getElementById('set-channel') as HTMLSelectElement | null;
  if (channel) channel.value = settings.updateChannel;
  const lang = document.getElementById('set-language') as HTMLSelectElement | null;
  if (lang) lang.value = isUiLang(settings.language) ? settings.language : 'cs';

  $('diag-version').textContent = config?.version ?? '—';
  $('diag-build').textContent = currentStats?.buildId || '—';
  $('diag-edition').textContent = config?.edition === 'vip' ? 'VIP (plný přístup)' : 'Public (Boost)';
  $('diag-licence').textContent = licenceOk() ? 'aktivní' : 'bez licence / grace';
  void refreshTelemetry();
  void refreshZisCard();
}

/** Stav ZIS účtu v Nastavení (přihlášení se propisuje do oken appek). */
async function refreshZisCard(): Promise<void> {
  const el = document.getElementById('zis-state');
  if (!el) return;
  try {
    const me = await api().zis.me();
    el.textContent = me.authenticated
      ? `přihlášen jako ${me.user?.displayName ?? 'uživatel'}`
      : 'nepřihlášen — Market a OASIS se otevřou v anonymním režimu';
  } catch {
    el.textContent = 'stav se nepodařilo zjistit';
  }
}

/** `true` když je licence validní (nebo v grace) — jen pro diagnostiku. */
function licenceOk(): boolean {
  const state = document.getElementById('licence-state')?.textContent ?? '';
  return state.length > 0 && !/bez licence/i.test(state);
}

/** Telemetrie GPU: `nvidia-smi` / `rocm-smi`; na macOS vrátí důvod. */
async function refreshTelemetry(): Promise<void> {
  const holder = document.getElementById('telemetry-cards');
  if (!holder) return;
  const data = await api().telemetry.read();
  const source = document.getElementById('telemetry-source');
  if (source) {
    source.textContent =
      data.source === 'unavailable'
        ? (data.note ?? 'nedostupné')
        : `zdroj: ${data.source === 'nvidia' ? 'nvidia-smi' : data.source === 'mixed' ? 'nvidia-smi + SRBMiner' : 'rocm-smi'} · ${data.gpus.length} karet`;
  }
  holder.innerHTML =
    data.gpus.length === 0
      ? '<div class="muted">—</div>'
      : data.gpus
          .map(
            (g) => `<div class="gpu-card">
              <h4>#${g.index} ${g.name || 'GPU'}</h4>
              <div class="meta">
                <span>${g.tempC != null ? `${g.tempC} °C` : 'teplota —'}</span>
                <span>${g.utilPct != null ? `${g.utilPct} %` : 'util —'}</span>
                <span>${g.powerW != null ? `${g.powerW.toFixed(0)} W` : 'příkon —'}</span>
                <span>${g.fanRpm != null ? `${g.fanRpm} rpm` : g.fanPct != null ? `${g.fanPct} % fan` : ''}</span>
                <span>${g.clockMhz != null ? `${Math.round(g.clockMhz)} MHz` : ''}</span>
                <span>${g.memUsedMb != null && g.memTotalMb ? `${(g.memUsedMb / 1024).toFixed(1)}/${(g.memTotalMb / 1024).toFixed(0)} GB` : ''}</span>
              </div>
            </div>`,
          )
          .join('');
}

/** Sparkline hashrate (canvas 2D, žádná knihovna). */

/* ── formulář těžby ──────────────────────────────────────────────────── */

const STREAM_LABEL: Record<MiningStream['id'], string> = {
  zion: 'ZION (stream 1)',
  gpu: 'GPU stream (BOOST 1)',
  cpu: 'CPU stream (BOOST 2)',
  gpu2: 'Druhý GPU stream (BOOST 3)',
};

function renderMineForm(cfg: MiningConfig, devices: GpuDevice[] = []): void {
  const isPublic = config?.edition === 'public';

  // Public = zero-config: žádné inputy — jen vysvětlující card.
  // Hlavní zapínání je na Přehledu (btn-start/btn-stop).
  $('mine-connection-card').hidden = isPublic;
  $('stream-config-card').hidden = isPublic;
  $('mine-locked-card').hidden = !isPublic;
  const heroSub = document.getElementById('mine-hero-sub');
  if (heroSub) {
    heroSub.textContent = isPublic
      ? 'ZION Boost Miner (zdarma): ZION stream těží na tvoji peněženku, boost streamy podporují ZION revenue a likviditu.'
      : 'Jeden proces, až čtyři streamy. Změny se projeví po restartu těžby.';
  }
  if (isPublic) return;

  $<HTMLInputElement>('pool').value = cfg.poolAddr;
  $<HTMLInputElement>('worker').value = cfg.workerName;
  $<HTMLInputElement>('threads').value = String(cfg.threads);
  $<HTMLSelectElement>('backend').value = cfg.gpuBackend;

  const holder = $('stream-toggles');
  holder.innerHTML = '';

  for (const stream of cfg.streams) {
    const wrap = document.createElement('div');
    wrap.className = 'switch';
    const box = document.createElement('input');
    box.type = 'checkbox';
    box.checked = stream.enabled;
    box.dataset.stream = stream.id;
    const label = document.createElement('span');
    label.textContent = STREAM_LABEL[stream.id] ?? stream.id;
    wrap.append(box, label);

    if (stream.id !== 'zion') {
      const select = document.createElement('select');
      select.dataset.coin = stream.id;
      for (const coin of config?.boostCoins ?? []) {
        const opt = document.createElement('option');
        opt.value = coin;
        opt.textContent = coin;
        if (coin.toUpperCase() === stream.coin.toUpperCase()) opt.selected = true;
        select.appendChild(opt);
      }
      wrap.appendChild(select);
    } else {
      const tag = document.createElement('span');
      tag.className = 'tag';
      tag.textContent = stream.coin;
      wrap.appendChild(tag);
    }
    holder.appendChild(wrap);
  }

  $('stream-note').textContent =
    'VIP edice: vyber coiny pro GPU/CPU stream; druhý GPU stream (stream 4) se zapíná výběrem coinu.';

  // GPU pin: explicitní volba karty (CLIENTS.md §4 — ne automatika).
  const pinHolder = $('gpu-pin');
  pinHolder.innerHTML = '';
  if (devices.length === 0) {
    pinHolder.innerHTML = '<span class="hint">Žádná GPU (těží se na CPU).</span>';
    return;
  }
  const pinned = cfg.gpuDevices;
  for (const device of devices) {
    const wrap = document.createElement('label');
    wrap.className = 'switch';
    const box = document.createElement('input');
    box.type = 'checkbox';
    box.dataset.gpu = String(device.index);
    box.checked = pinned === null || pinned.includes(String(device.index));
    const text = document.createElement('span');
    text.textContent = `#${device.index} ${device.name}`;
    wrap.append(box, text);
    pinHolder.appendChild(wrap);
  }
  const note = document.createElement('div');
  note.className = 'hint';
  note.textContent = 'Nech zaškrtnuté karty, na kterých má miner těžit. Odškrtnutí všech = auto.';
  pinHolder.appendChild(note);

  const quarantine = cfg.gpuQuarantine ?? {};
  if (Object.keys(quarantine).length > 0) {
    const row = document.createElement('div');
    row.className = 'row';
    row.style.marginTop = '8px';
    const label = document.createElement('span');
    label.className = 'hint';
    label.textContent = `Karty v karanténě: ${Object.keys(quarantine).join(', ')}`;
    const reset = document.createElement('button');
    reset.className = 'btn ghost';
    reset.textContent = 'Zrušit karanténu';
    reset.addEventListener('click', async () => {
      // Jedna čistá šance pro všechny karty (3.2 vzor).
      await api().mining.applyConfig({ gpuQuarantine: {}, gpuStrikes: {} });
      msg('mine-msg', 'Karanténa zrušena — karty dostanou novou šanci.', 'ok');
      const fresh = await api().config.get();
      config = fresh;
      renderMineForm(fresh.miningConfig, devices);
    });
    row.append(label, reset);
    pinHolder.appendChild(row);
  }
}

function readMineForm(): Partial<MiningConfig> {
  const streams: MiningStream[] = [];
  for (const box of Array.from(document.querySelectorAll<HTMLInputElement>('#stream-toggles input[data-stream]'))) {
    const id = box.dataset.stream as MiningStream['id'];
    const select = document.querySelector<HTMLSelectElement>(`#stream-toggles select[data-coin="${id}"]`);
    streams.push({
      id,
      coin: select?.value ?? (id === 'zion' ? 'ZION' : id === 'gpu' ? 'QTU' : 'VRSC'),
      enabled: box.checked,
    });
  }
  // Druhý GPU stream není v defaults — když ho uživatel nevybral, zůstává off.
  const pinned: string[] = [];
  const boxes = Array.from(document.querySelectorAll<HTMLInputElement>('#gpu-pin input[data-gpu]'));
  for (const box of boxes) if (box.checked) pinned.push(box.dataset.gpu ?? '');
  const allSelected = boxes.length > 0 && pinned.length === boxes.length;
  return {
    poolAddr: $<HTMLInputElement>('pool').value.trim() || config?.defaultPool,
    workerName: $<HTMLInputElement>('worker').value.trim() || 'desktop',
    threads: Math.max(1, Number($<HTMLInputElement>('threads').value) || 2),
    gpuBackend: $<HTMLSelectElement>('backend').value as MiningConfig['gpuBackend'],
    gpuDevices: boxes.length === 0 || allSelected ? null : pinned,
    streams,
  };
}

/* ── peněženka ───────────────────────────────────────────────────────── */

/** Načte hero art, když je v `assets/` — jinak zůstane emblém (fallback). */
async function applyHeroArt(): Promise<void> {
  const edition = config?.edition ?? 'vip';
  const heroes = Array.from(document.querySelectorAll<HTMLElement>('.hero[data-slot]'));
  for (const hero of heroes) {
    const slot = hero.dataset.slot ?? '';
    const candidates =
      slot === 'dash' && edition === 'public'
        ? ['./assets/hero-dash-public.webp', './assets/hero-dash.webp']
        : [`./assets/hero-${slot}.webp`];
    for (const src of candidates) {
      if (await imageLoads(src)) {
        hero.style.setProperty('--art', `url("${src}")`);
        hero.dataset.art = '1';
        break;
      }
    }
  }
}

/** `true` když se obrázek skutečně načte (žádné 404 v konzoli jako chyba). */
function imageLoads(src: string): Promise<boolean> {
  return new Promise((resolve) => {
    const img = new Image();
    img.onload = () => resolve(true);
    img.onerror = () => resolve(false);
    img.src = src;
  });
}

async function refreshBalance(): Promise<void> {
  if (!activeWallet) {
    $('wallet-balance-zion').textContent = '—';
    $('wallet-balance-detail').textContent = 'vyber peněženku';
    return;
  }
  $('wallet-balance-detail').textContent = 'načítám zůstatek…';
  const res = await api().wallet.balance(activeWallet);
  if (res.ok) {
    const zion = res.balanceZion ?? 0;
    $('wallet-balance-zion').textContent = `${zion.toLocaleString('cs-CZ', {
      minimumFractionDigits: 2,
      maximumFractionDigits: 6,
    })} ZION`;
    $('wallet-balance-detail').textContent = `${res.utxos ?? 0} UTXO · adresa níže`;
  } else {
    $('wallet-balance-zion').textContent = '—';
    $('wallet-balance-detail').textContent = `zůstatek nedostupný: ${res.error ?? 'chyba RPC'}`;
  }
}

/** Adresy dalších sítí (QTC/PRL/BTC/EVM/SOL) + QTC zůstatek z RPC. */
async function refreshCoins(): Promise<void> {
  const holder = document.getElementById('coins-list');
  if (!holder) return;
  if (!activeWallet) {
    holder.innerHTML = '<li class="muted">vyber peněženku</li>';
    return;
  }
  holder.innerHTML = '<li class="muted">odvozuji adresy…</li>';
  const res = await api().coins.addresses(activeWallet);
  if (!res.ok) {
    holder.innerHTML = `<li class="muted">${res.error ?? 'nepodařilo se odvodit adresy'}</li>`;
    return;
  }
  const rows: Array<[string, string | null]> = [
    ['QTC · Quantus', res.qtc ?? null],
    ['PRL · Pearl', res.prl ?? null],
    ['BTC · taproot', res.bitcoin ?? null],
    ['EVM · Base', res.evm ?? null],
    ['SOL · Solana', res.solana ?? null],
  ];
  holder.innerHTML = rows
    .filter(([, address]) => Boolean(address))
    .map(
      ([label, address]) => `<li>
        <span class="label">${label}</span>
        <button class="btn ghost" data-copy="${address}" style="padding:2px 8px;font-size:11px">kopírovat</button>
        <span class="addr">${address}</span>
      </li>`,
    )
    .join('');
  for (const btn of Array.from(holder.querySelectorAll<HTMLButtonElement>('[data-copy]'))) {
    btn.addEventListener('click', async () => {
      await navigator.clipboard.writeText(btn.dataset.copy ?? '');
      msg('coins-msg', 'Adresa zkopírována.', 'ok');
    });
  }
  if (res.qtc) {
    void api()
      .coins.qtcBalance(res.qtc)
      .then((balance) => {
        if (!balance.ok) return;
        const label = holder.querySelector('li .label');
        if (label && balance.balance != null) {
          label.insertAdjacentHTML(
            'beforeend',
            ` <span class="bal">${balance.balance.toLocaleString('cs-CZ', { maximumFractionDigits: 4 })} QTC</span>`,
          );
        }
      })
      .catch(() => undefined);
  }
}

async function reloadWallets(): Promise<void> {
  wallets = await api().wallet.list();
  const list = $('wallet-list');
  list.innerHTML = '';
  if (wallets.length === 0) {
    list.innerHTML = '<li class="muted" style="cursor:default">Zatím žádná peněženka.</li>';
    activeWallet = null;
    return;
  }
  if (!activeWallet || !wallets.some((w) => w.id === activeWallet)) activeWallet = wallets[0].id;

  const active = wallets.find((w) => w.id === activeWallet) ?? null;
  const receive = document.getElementById('receive-address');
  if (receive) receive.textContent = active?.address ?? '—';
  const qr = document.getElementById('wallet-qr') as HTMLImageElement | null;
  if (qr && active) {
    const res = await api().wallet.qr(active.id);
    if (res.success && res.dataUrl) {
      qr.src = res.dataUrl;
      qr.hidden = false;
    } else {
      qr.hidden = true;
    }
  }
  if (active) {
    void refreshBalance();
    void refreshCoins();
    void refreshHistory();
    void refreshPayouts();
    void refreshCoinDetails();
  }

  for (const wallet of wallets) {
    const li = document.createElement('li');
    li.className = wallet.id === activeWallet ? 'active' : '';
    li.innerHTML = `<span>${wallet.label || 'peněženka'}</span><code title="${wallet.address}">${wallet.address.slice(0, 10)}…${wallet.address.slice(-6)}</code>`;
    li.addEventListener('click', () => {
      activeWallet = wallet.id;
      void reloadWallets();
      $('wallet-balance').textContent = `Adresa: ${wallet.address}`;
    });
    list.appendChild(li);
  }
}

async function withActiveWallet<T>(fn: (id: string) => Promise<T>): Promise<T | null> {
  if (!activeWallet) {
    msg('wallet-msg', 'Vyber nebo vytvoř peněženku.', 'warn');
    return null;
  }
  return fn(activeWallet);
}

/* ── licence + update ────────────────────────────────────────────────── */

async function refreshLicence(): Promise<void> {
  const state = await api().licence.get();
  $('licence-state').textContent = state.masked === '—'
    ? 'Bez licence (VIP funkce omezené).'
    : `Licence ${state.masked} · ${state.valid ? 'platná' : 'neověřená'}${
        state.graceEndsAt ? ` · grace do ${new Date(state.graceEndsAt).toLocaleDateString('cs-CZ')}` : ''
      }`;
}

async function refreshUpdate(): Promise<void> {
  const settings = await api().update.settings();
  $('update-state').textContent = `Kanál ${settings.channel} · feed ${settings.feed} · verze ${settings.currentVersion}`;
}

/* ── pool / síť ──────────────────────────────────────────────────────── */

/** Načte veřejné statistiky poolu + PPLNS fee split (obě edice — veřejná data). */
async function refreshPoolInfo(): Promise<void> {
  const holder = document.getElementById('pool-stats');
  if (!holder) return;
  const info = await api().pool.info();
  poolInfoCache = info;
  const s = info.stats;
  if (!s) {
    holder.innerHTML = '<div class="muted">Pool API nedostupné.</div>';
    $('pool-fee').textContent = '';
    return;
  }
  const cell = (label: string, value: string): string =>
    `<div><div class="kpi" style="font-size:16px">${value}</div><div class="hint">${label}</div></div>`;
  holder.innerHTML = [
    cell('hashrate live', fmtHashrate(s.hashrateLive)),
    cell('hashrate 1h', fmtHashrate(s.hashrate1h)),
    cell('mineři online', String(s.minersOnline || s.activeMiners)),
    cell('bloky nalezeno', String(s.blocksFound)),
    cell('luck 100', s.luck100 != null ? `${s.luck100.toFixed(1)} %` : '—'),
    cell('potvrzeno / pending', `${s.blocksConfirmed} / ${s.blocksPending}`),
  ].join('');
  const fee = info.pplns?.feeSplit;
  $('pool-fee').textContent = fee
    ? `PPLNS split: miner ${fee.miner} % · pool ${fee.pool} % · humanitární ${fee.humanitarian} % · Issobella ${fee.issobella} %`
    : '';
}

/* ── share log ───────────────────────────────────────────────────────── */

function renderShareLog(): void {
  const holder = document.getElementById('share-log');
  if (!holder) return;
  if (shareEvents.length === 0) {
    holder.innerHTML = '<div class="muted">Žádné události — share se objeví při těžbě.</div>';
    return;
  }
  const label = (kind: string): string =>
    kind === 'block' ? 'BLOCK' : kind === 'accepted' ? 'OK' : 'REJ';
  holder.innerHTML = shareEvents
    .slice(-50)
    .reverse()
    .map((ev) => {
      const time = new Date(ev.ts).toLocaleTimeString('cs-CZ', { hour12: false });
      return `<div class="eb-log-row ${ev.kind}">
        <span class="t">${time}</span>
        <span class="k">${label(ev.kind)}</span>
        <span class="mono" style="flex:0 0 46px">${ev.coin || ''}</span>
        <span class="muted" style="overflow:hidden;text-overflow:ellipsis;white-space:nowrap">${ev.text}</span>
      </div>`;
    })
    .join('');
}

function pushShareEvent(ev: ShareEventPayload): void {
  shareEvents.push(ev);
  if (shareEvents.length > 120) shareEvents.shift();
  renderShareLog();
}


/* ── Mining Hardware na homepage (referenční 3.2 pattern) ─────────────── */

async function toggleDashHardware(kind: 'nvidia' | 'amd' | 'cpu', checked: boolean): Promise<void> {
  const cfg = config?.miningConfig;
  if (!cfg) return;
  const status = document.getElementById('hw-dash-status');
  if (status) status.textContent = 'aplikuji…';
  const streams = cfg.streams.map((s) => ({ ...s }));
  let patch: Partial<MiningConfig> = { streams };
  if (kind === 'nvidia') {
    const zion = streams.find((s) => s.id === 'zion');
    if (zion) zion.enabled = checked;
    patch = { streams };
  } else if (kind === 'cpu') {
    const cpu = streams.find((s) => s.id === 'cpu');
    if (cpu) cpu.enabled = checked;
    patch = { streams };
  } else {
    const gpu = streams.find((s) => s.id === 'gpu');
    if (gpu) gpu.enabled = checked;
    patch = { streams, srb: { ...(cfg.srb ?? {}), enabled: checked } };
  }
  try {
    const res = await api().mining.applyConfig(patch);
    if (!res.success) {
      if (status) status.textContent = res.error ?? 'změna selhala';
      return;
    }
    config = await api().config.get();
    await refreshDashHardware();
  } catch (err) {
    if (status) status.textContent = String(err);
  }
}

async function refreshDashHardware(force = false): Promise<void> {
  const holder = document.getElementById('hw-dash-list');
  if (!holder) return;
  const cfg = config?.miningConfig;
  if (!cfg) return;
  let info: GpuInfo;
  try {
    info = await api().gpus.info(force);
  } catch {
    holder.innerHTML = '<div class="muted">Hardware se nepodařilo načíst.</div>';
    return;
  }
  const devices = info.profile?.devices ?? [];
  const stream = (id: 'zion' | 'gpu') => cfg.streams.find((s) => s.id === id);
  const nvidiaOn = stream('zion')?.enabled !== false;
  const amdOn = cfg.srb?.enabled !== false && stream('gpu')?.enabled !== false;

  const cards = devices.map((d) => {
    const name = d.name || 'GPU';
    const nvidia = /nvidia|geforce|gtx|rtx|quadro|tesla/i.test(name);
    const amd = /amd|radeon|rx\b|gfx|navi|vega/i.test(name);
    if (!nvidia && !amd) return '';
    const on = nvidia ? nvidiaOn : amdOn;
    const health = info.health.find((h) => h.index === d.index);
    const hr = gpuHashrateFor(d.index, currentStats);
    const temp = health?.tempC != null ? `${health.tempC} °C` : '—';
    const util = health?.utilizationPct != null ? `${health.utilizationPct} %` : '—';
    const vram = d.vramMb ? `${(d.vramMb / 1024).toFixed(1)} GB` : '—';
    const backend = d.backend || info.profile?.gpuBackend || '—';
    const role = nvidia ? 'ZION · CUDA' : `${stream('gpu')?.coin ?? 'QTC'} · SRBMiner`;
    return `<div class="hw-device${on ? '' : ' off'}">
      <div class="hw-device-main">
        <span class="hw-device-name">#${d.index} ${name}</span>
        <span class="hw-device-meta">${role} · ${backend} · VRAM ${vram} · ${temp} · ${util}</span>
        <span class="hw-device-hr">${hr > 0 ? fmtHashrateUnit(hr, hashrateUnit) : on ? 'idle' : 'vypnuto'}</span>
      </div>
      <label class="eb-switch" title="${nvidia ? 'NVIDIA (ZION/CUDA)' : 'AMD (QTC/SRBMiner)'} — zapnout/vypnout">
        <input type="checkbox" data-hw-toggle="${nvidia ? 'nvidia' : 'amd'}" ${on ? 'checked' : ''} />
        <span class="track"></span><span class="knob"></span>
      </label>
    </div>`;
  }).join('');

  const cpuStream = cfg.streams.find((s) => s.id === 'cpu');
  const cpu = `<div class="hw-device${cpuStream?.enabled === false ? ' off' : ''}">
    <div class="hw-device-main">
      <span class="hw-device-name">CPU · ${info.profile?.cpuModel || 'CPU'}</span>
      <span class="hw-device-meta">${cpuStream?.coin ?? 'CPU'} · miner · ${info.profile?.cpuLogical ?? '—'} vláken</span>
      <span class="hw-device-hr">${currentStats?.cpuHashrate ? fmtHashrateUnit(currentStats.cpuHashrate, hashrateUnit) : 'čeká na start'}</span>
    </div>
    <label class="eb-switch" title="CPU stream — zapnout/vypnout">
      <input type="checkbox" data-hw-toggle="cpu" ${cpuStream?.enabled === false ? '' : 'checked'} />
      <span class="track"></span><span class="knob"></span>
    </label>
  </div>`;

  holder.innerHTML = cards + cpu;
  holder.querySelectorAll<HTMLInputElement>('input[data-hw-toggle]').forEach((box) => {
    box.addEventListener('change', () => {
      void toggleDashHardware(box.dataset.hwToggle as 'nvidia' | 'amd' | 'cpu', box.checked);
    });
  });
  const status = document.getElementById('hw-dash-status');
  if (status) status.textContent = `${devices.length} GPU · 1 CPU`;
}

/* ── dashboard telemetrie (živá) ─────────────────────────────────────── */

async function refreshDashTelemetry(): Promise<void> {
  const holder = document.getElementById('gpu-cards');
  if (!holder) return;
  const data = await api().telemetry.read();
  lastTelemetry = data;
  const source = document.getElementById('dash-telemetry-source');
  if (source) {
    source.textContent =
      data.source === 'unavailable'
        ? (data.note ?? 'nedostupné')
        : `zdroj: ${data.source === 'nvidia' ? 'nvidia-smi' : data.source === 'mixed' ? 'nvidia-smi + SRBMiner' : 'rocm-smi'} · ${data.gpus.length} karet`;
  }
  const stats = currentStats;
  const now = Date.now();

  // Odznak v ovládacím panelu: seznam detekovaných karet.
  const badge = document.getElementById('eb-gpu-badge');
  if (badge) {
    const names = data.gpus.map((g) => shortGpuName(g.name)).filter(Boolean);
    badge.textContent = names.length > 0 ? names.join(' · ') : 'GPU nedostupné';
  }

  if (data.gpus.length === 0) {
    holder.innerHTML = '<div class="muted">Telemetrie není dostupná — karty nejdou přečíst.</div>';
    return;
  }

  holder.innerHTML = data.gpus
    .map((g) => {
      const hr = gpuHashrateFor(g.index, stats);
      const history = gpuHrHistory.get(g.index) ?? [];
      const mm = minMaxSamples(history, 10 * 60_000, now);
      const avg = avgSamples(history, 60_000, now);
      const engine = isAmdCard(g.name) ? 'srbminer' : 'cuda';
      const mem =
        g.memUsedMb != null && g.memTotalMb
          ? `${(g.memUsedMb / 1024).toFixed(1)}/${(g.memTotalMb / 1024).toFixed(0)} GB`
          : g.memUsedMb != null
            ? `${(g.memUsedMb / 1024).toFixed(1)} GB`
            : '—';
      const fan = g.fanRpm != null ? `${g.fanRpm} rpm` : g.fanPct != null ? `${g.fanPct} %` : '—';
      const eff = hr > 0 && g.powerW ? `${(hr / 1e6 / g.powerW).toFixed(3)} MH/W` : '—';
      return `<div class="eb-gpu">
        <div class="eb-gpu-head">
          <h4>#${g.index} ${g.name || 'GPU'}</h4>
          <span class="eb-gpu-engine">${engine}</span>
        </div>
        <div class="eb-gpu-hr">${hr > 0 ? fmtHashrateUnit(hr, hashrateUnit) : 'idle'}</div>
        <canvas class="eb-gpu-spark" id="gpu-spark-${g.index}"></canvas>
        <div class="eb-gpu-meta">
          <span>temp <b>${g.tempC != null ? `${g.tempC} °C` : '—'}</b></span>
          <span>util <b>${g.utilPct != null ? `${g.utilPct} %` : '—'}</b></span>
          <span>příkon <b>${g.powerW != null ? `${g.powerW.toFixed(0)} W` : '—'}</b></span>
          <span>ventilátor <b>${fan}</b></span>
          <span>clock <b>${g.clockMhz != null ? `${Math.round(g.clockMhz)} MHz` : '—'}</b></span>
          <span>VRAM <b>${mem}</b></span>
          <span>min <b>${mm ? fmtHashrateUnit(mm.min, hashrateUnit) : '—'}</b></span>
          <span>avg 60s <b>${avg != null ? fmtHashrateUnit(avg, hashrateUnit) : '—'}</b></span>
          <span>max <b>${mm ? fmtHashrateUnit(mm.max, hashrateUnit) : '—'}</b></span>
          <span>efektivita <b>${eff}</b></span>
        </div>
      </div>`;
    })
    .join('');

  // Sparkline per karta (historie hashrate).
  for (const g of data.gpus) {
    const canvas = document.getElementById(`gpu-spark-${g.index}`) as HTMLCanvasElement | null;
    const values = (gpuHrHistory.get(g.index) ?? []).slice(-60).map((x) => x.v);
    drawSpark(canvas, values, {
      fill: isAmdCard(g.name) ? 'rgba(157, 73, 61, 0.25)' : 'rgba(231, 170, 75, 0.28)',
      stroke: isAmdCard(g.name) ? '#c8564b' : '#e7aa4b',
    });
  }
}

/* ── peněženka: historie, payouty, QTC/PRL ───────────────────────────── */

function fmtTxTime(ts: unknown): string {
  const n = Number(ts);
  if (!Number.isFinite(n) || n <= 0) return '—';
  const d = new Date(n > 1e12 ? n : n * 1000);
  return d.toLocaleString('cs-CZ', { day: '2-digit', month: '2-digit', hour: '2-digit', minute: '2-digit' });
}

async function refreshHistory(): Promise<void> {
  const body = document.getElementById('history-body');
  const note = document.getElementById('history-note');
  if (!body) return;
  if (!activeWallet) {
    body.innerHTML = '<tr><td colspan="5" class="muted">vyber peněženku</td></tr>';
    return;
  }
  if (note) note.textContent = 'načítám…';
  const res = await api().wallet.history(activeWallet, 50);
  if (note) note.textContent = '';
  if (!res.ok) {
    body.innerHTML = `<tr><td colspan="5" class="muted">${res.error ?? 'chyba'}</td></tr>`;
    return;
  }
  const result = res.result as {
    transactions?: Array<{
      transaction?: { tx_id?: string; from?: string; to?: string; amount_zion?: string | number };
      block_height?: number;
      timestamp?: number;
      confirmed?: boolean;
    }>;
    total?: number;
    has_more?: boolean;
  } | null;
  const rows = result?.transactions ?? [];
  if (rows.length === 0) {
    body.innerHTML = '<tr><td colspan="5" class="muted">žádné transakce</td></tr>';
    return;
  }
  body.innerHTML = rows
    .map((tx) => {
      const t = tx.transaction ?? {};
      const amount = Number(t.amount_zion ?? 0) / 1_000_000;
      const txid = t.tx_id ?? '';
      return `<tr>
        <td class="mono">${tx.block_height ?? '—'}</td>
        <td class="mono" title="${txid}">${txid ? `${txid.slice(0, 8)}…${txid.slice(-6)}` : '—'}</td>
        <td class="muted mono" style="font-size:11px">${(t.from ?? '—').slice(0, 12)} → ${(t.to ?? '—').slice(0, 12)}</td>
        <td class="mono">${amount.toLocaleString('cs-CZ', { maximumFractionDigits: 6 })} ZION</td>
        <td class="muted">${fmtTxTime(tx.timestamp)}</td>
      </tr>`;
    })
    .join('');
}

async function refreshPayouts(): Promise<void> {
  const summary = document.getElementById('payout-summary');
  const body = document.getElementById('payout-body');
  const fee = document.getElementById('payout-fee');
  if (!summary || !body) return;
  const record = wallets.find((w) => w.id === activeWallet);
  if (!record) {
    summary.innerHTML = '<div class="muted">vyber peněženku</div>';
    body.innerHTML = '<tr><td colspan="3" class="muted">—</td></tr>';
    return;
  }
  const res = await api().pool.miner(record.address);
  if (!res.ok) {
    summary.innerHTML = `<div class="muted">${res.error ?? 'pool API nedostupné'}</div>`;
    body.innerHTML = '<tr><td colspan="3" class="muted">—</td></tr>';
    return;
  }
  const cell = (label: string, value: string): string =>
    `<div><div class="kpi" style="font-size:16px">${value}</div><div class="hint">${label}</div></div>`;
  const unpaid = res.unpaidZion ?? (res.unpaidFlowers ? Number(res.unpaidFlowers) / 1_000_000 : null);
  summary.innerHTML = [
    cell('nevyplaceno nyní', unpaid != null ? `${unpaid.toLocaleString('cs-CZ', { maximumFractionDigits: 4 })} ZION` : '—'),
    cell('share', `${res.sharesAccepted ?? '—'} / ${res.sharesRejected ?? '—'}`),
    cell('workeři', String(res.workers ?? '—')),
  ].join('');
  body.innerHTML = res.payouts.length
    ? res.payouts
        .slice(0, 15)
        .map((p) => {
          const amount = p.amountZion ?? (p.amountFlowers ? Number(p.amountFlowers) / 1_000_000 : null);
          const txid = p.txid ?? '';
          return `<tr>
            <td class="mono">${p.height ?? '—'}</td>
            <td class="mono">${amount != null ? `${amount.toLocaleString('cs-CZ', { maximumFractionDigits: 4 })} ZION` : '—'}</td>
            <td class="mono" style="font-size:11px">${txid ? `${txid.slice(0, 10)}…` : p.status ? `<span class="muted">${p.status}</span>` : '—'}</td>
          </tr>`;
        })
        .join('')
    : '<tr><td colspan="3" class="muted">zatím žádné payouty</td></tr>';
  const fs = poolInfoCache?.pplns?.feeSplit;
  if (fee && fs) {
    fee.textContent = `Poplatek sítě: miner ${fs.miner} % · pool ${fs.pool} % · humanitární ${fs.humanitarian} % · Issobella ${fs.issobella} % (PPLNS)`;
  }
}

async function refreshCoinDetails(): Promise<void> {
  if (!activeWallet) {
    $('qtc-balance').textContent = 'vyber peněženku';
    $('prl-balance').textContent = 'vyber peněženku';
    return;
  }
  const res = await api().coins.addresses(activeWallet);
  if (!res.ok || (!res.qtc && !res.prl)) return;

  if (res.qtc) {
    const qtc = await api().coinsExtra.qtcDetail(res.qtc);
    if (qtc.ok) {
      $('qtc-balance').textContent =
        qtc.balanceQtc != null
          ? `${qtc.balanceQtc.toLocaleString('cs-CZ', { maximumFractionDigits: 6 })} QTC${qtc.nonce != null ? ` · nonce ${qtc.nonce}` : ''}`
          : 'zůstatek —';
      const rows = qtc.history ?? [];
      $('qtc-history').innerHTML = rows.length
        ? rows
            .slice(0, 15)
            .map(
              (r) => `<tr>
                <td>${r.direction === 'in' ? '← in' : '→ out'}</td>
                <td class="mono">${r.amountQtc.toLocaleString('cs-CZ', { maximumFractionDigits: 6 })}</td>
                <td class="mono muted" style="font-size:10px">${r.counterparty ? `${r.counterparty.slice(0, 14)}…` : '—'}</td>
                <td class="mono">${r.height ?? '—'}</td>
              </tr>`,
            )
            .join('')
        : '<tr><td colspan="4" class="muted">žádná historie</td></tr>';
    } else {
      $('qtc-balance').textContent = qtc.error ?? 'nedostupné';
    }
  }
  if (res.prl) {
    const prl = await api().coinsExtra.prlDetail(res.prl);
    if (prl.ok) {
      $('prl-balance').textContent =
        prl.balancePrl != null
          ? `${prl.balancePrl.toLocaleString('cs-CZ', { maximumFractionDigits: 8 })} PRL${prl.utxoUnspent != null ? ` · ${prl.utxoUnspent} UTXO` : ''}`
          : 'zůstatek —';
      const rows = prl.history ?? [];
      $('prl-history').innerHTML = rows.length
        ? rows
            .slice(0, 15)
            .map(
              (r) => `<tr>
                <td>${r.direction === 'in' ? '← in' : '→ out'}</td>
                <td class="mono">${r.amountPrl.toLocaleString('cs-CZ', { maximumFractionDigits: 8 })}</td>
                <td class="mono muted" style="font-size:10px">${r.txid ? `${r.txid.slice(0, 12)}…` : '—'}</td>
                <td class="mono">${r.confirmations ?? '—'}</td>
              </tr>`,
            )
            .join('')
        : '<tr><td colspan="4" class="muted">žádná historie</td></tr>';
    } else {
      $('prl-balance').textContent = prl.error ?? 'nedostupné';
    }
  }
}

/* ── node detail ─────────────────────────────────────────────────────── */

async function refreshNodeDetail(): Promise<void> {
  if (config?.edition !== 'vip') return;
  const detail = await api().nodeExtra.detail();
  lastNodeHeight = detail.height ?? null;
  const holder = document.getElementById('node-detail');
  const peers = document.getElementById('node-peers');
  if (!detail.running) {
    if (holder) holder.innerHTML = '<div class="muted">Node neběží.</div>';
    if (peers) peers.innerHTML = '<tr><td colspan="2" class="muted">—</td></tr>';
    return;
  }
  if (holder) {
    const cell = (label: string, value: string): string =>
      `<div><div class="kpi" style="font-size:16px">${value}</div><div class="hint">${label}</div></div>`;
    holder.innerHTML = [
      cell('výška', detail.height != null ? String(detail.height) : '—'),
      cell('peers', detail.peers != null ? String(detail.peers) : '—'),
      cell('mempool', detail.mempoolSize != null ? String(detail.mempoolSize) : '—'),
    ].join('');
  }
  if (peers && detail.peerList?.length) {
    peers.innerHTML = detail.peerList
      .map(
        (p) => `<tr>
          <td class="mono" style="font-size:11px">${p.address ?? '—'}</td>
          <td class="mono">${p.height ?? '—'}</td>
        </tr>`,
      )
      .join('');
  }
}

/* ── AI chat ─────────────────────────────────────────────────────────── */

async function aiStatus(): Promise<void> {
  const el = document.getElementById('ai-status');
  if (!el) return;
  const res = await api().ai.status();
  el.textContent = res.available
    ? 'Hiran je dostupný — ptej se.'
    : 'Model je teď offline — zkus to později.';
}

function aiAddMessage(role: 'user' | 'assistant' | 'system', text: string): void {
  const holder = document.getElementById('ai-messages');
  if (!holder) return;
  const empty = holder.querySelector('.muted');
  if (empty) empty.remove();
  const div = document.createElement('div');
  div.style.cssText =
    role === 'user'
      ? 'align-self:flex-end;background:rgba(231,170,75,0.14);border:1px solid rgba(231,170,75,0.35);border-radius:10px;padding:8px 12px;max-width:85%'
      : role === 'system'
        ? 'color:var(--muted);font-size:12px;text-align:center'
        : 'align-self:flex-start;background:rgba(36,64,92,0.35);border:1px solid var(--line);border-radius:10px;padding:8px 12px;max-width:85%;white-space:pre-wrap'
    ;
  div.textContent = text;
  holder.appendChild(div);
  holder.scrollTop = holder.scrollHeight;
}

async function aiSend(): Promise<void> {
  const input = document.getElementById('ai-input') as HTMLInputElement | null;
  const btn = document.getElementById('btn-ai-send') as HTMLButtonElement | null;
  if (!input || !btn) return;
  const prompt = input.value.trim();
  if (!prompt) return;
  input.value = '';
  aiAddMessage('user', prompt);
  btn.disabled = true;
  aiAddMessage('system', 'Hiran přemýšlí…');
  const res = await api().ai.chat(prompt);
  btn.disabled = false;
  // Odeber "přemýšlí" zprávu.
  const holder = document.getElementById('ai-messages');
  const last = holder?.lastElementChild;
  if (last?.textContent === 'Hiran přemýšlí…') last.remove();
  if (res.ok && res.answer) {
    aiAddMessage('assistant', res.answer);
  } else if (res.offline) {
    aiAddMessage('system', `Model je offline${res.error ? ` (${res.error})` : ''} — zkus to později.`);
  } else {
    aiAddMessage('system', `Chyba: ${res.error ?? 'neznámá'}`);
  }
}

/* ── logy ────────────────────────────────────────────────────────────── */

async function refreshLogs(): Promise<void> {
  const { lines } = await api().app.logsTail(400);
  const el = $('logs');
  el.textContent = lines.join('\n');
  el.scrollTop = el.scrollHeight;
}

function startLogsPolling(): void {
  if (logsTimer) return;
  void refreshLogs();
  logsTimer = setInterval(() => void refreshLogs(), 2000);
}

function stopLogsPolling(): void {
  if (logsTimer) clearInterval(logsTimer);
  logsTimer = null;
}

/* ── taby ────────────────────────────────────────────────────────────── */

function switchTab(tab: string): void {
  for (const button of Array.from(document.querySelectorAll<HTMLButtonElement>('#tabs button'))) {
    button.classList.toggle('active', button.dataset.tab === tab);
  }
  for (const pane of Array.from(document.querySelectorAll<HTMLElement>('section[data-pane]'))) {
    pane.classList.toggle('active', pane.dataset.pane === tab);
  }
  // Přepnutí tabu vždy začíná nahoře — jinak se hero/peněženka otevře „uprostřed“.
  const main = document.querySelector('main');
  if (main) main.scrollTop = 0;
  stopLogsPolling();
  if (tab === 'logs') startLogsPolling();
  if (tab === 'node') void refreshNode();
  if (tab === 'settings') void refreshSettings();
  if (tab === 'ai') void aiStatus();
  if (tab === 'licence') {
    void refreshLicence();
    void refreshUpdate();
  }
}

async function refreshNode(): Promise<void> {
  if (config?.edition !== 'vip') return;
  const status = await api().node.status();
  $('node-state').textContent = status.running
    ? `Běží (pid ${status.pid}) · RPC 127.0.0.1:9445 · výška ${status.height ?? '…'}`
    : `Neběží${status.error ? ` · ${status.error}` : ''}`;
  void refreshNodeDetail();
}

/* ── události ────────────────────────────────────────────────────────── */

function wire(): void {
  for (const button of Array.from(document.querySelectorAll<HTMLButtonElement>('#tabs button'))) {
    button.addEventListener('click', () => switchTab(button.dataset.tab ?? 'dash'));
  }
  for (const link of Array.from(document.querySelectorAll<HTMLElement>('[data-open]'))) {
    link.addEventListener('click', () => {
      void api().app.openExternal(link.dataset.open ?? '');
    });
  }

  const openInApp = async (url: string): Promise<void> => {
    const res = await api().app.openApp(url);
    if (!res.success) {
      // Kdyby whitelist/okno selhalo, otevři aspoň systémový prohlížeč.
      await api().app.openExternal(url);
    }
  };
  $('btn-nirvana').addEventListener('click', () => void openInApp('https://oasis.zionterranova.com/nirvana'));
  // Motiv sdílíme se ZionEngine (localStorage['zion-theme'] + dataset.theme),
  // aby se okno klienta a in-app engine přepínaly společně.
  const themeBtn = $('btn-theme');
  const applyTheme = (theme: 'dark' | 'parchment'): void => {
    document.documentElement.dataset.theme = theme;
    const icon = themeBtn.querySelector('use');
    if (icon) icon.setAttribute('href', theme === 'dark' ? '#i-sun' : '#i-moon');
    themeBtn.title = theme === 'dark' ? 'Přepnout na Parchment' : 'Přepnout na Dark';
    themeBtn.setAttribute('aria-label', themeBtn.title);
  };
  let theme: 'dark' | 'parchment' =
    localStorage.getItem('zion-theme') === 'parchment' ||
    document.documentElement.dataset.theme === 'parchment'
      ? 'parchment'
      : 'dark';
  applyTheme(theme);
  themeBtn.addEventListener('click', () => {
    theme = theme === 'dark' ? 'parchment' : 'dark';
    try { localStorage.setItem('zion-theme', theme); } catch { /* storage může být blokovaný */ }
    applyTheme(theme);
    // Sdílíme motiv i s hlavním oknem ZionEngine přes settings v main procesu.
    void api().theme?.set(theme);
  });
  api().engine?.onTheme((next) => {
    theme = next;
    try { localStorage.setItem('zion-theme', next); } catch { /* storage */ }
    applyTheme(next);
  });
  api().engine?.onNavigate((targetTab) => {
    switchTab(targetTab);
  });
  for (const button of Array.from(document.querySelectorAll<HTMLElement>('[data-app]'))) {
    button.addEventListener('click', () => {
      const target = button.dataset.app ?? '';
      if (target === 'https://oasis.zionterranova.com' && new URLSearchParams(location.search).get('shell') === '1') {
        void api().engine?.backToEngine();
        return;
      }
      void openInApp(target);
    });
  }
  $('btn-more-logs').addEventListener('click', () => switchTab('logs'));
  $('btn-more-update').addEventListener('click', () => switchTab('licence'));
  $('btn-more-licence').addEventListener('click', () => switchTab('licence'));

  // ── Nastavení ──────────────────────────────────────────────────────
  const saveSetting = async (patch: Partial<AppSettings>): Promise<void> => {
    const res = await api().settings.save(patch);
    msg('settings-msg', res.success ? 'Uloženo.' : 'Uložení selhalo.', res.success ? 'ok' : 'err');
  };
  $('set-autostart').addEventListener('change', async (event) => {
    const enabled = (event.target as HTMLInputElement).checked;
    const res = await api().app.autostart.set(enabled);
    msg(
      'settings-msg',
      res.success ? `Spouštění po přihlášení ${enabled ? 'zapnuto' : 'vypnuto'}.` : `Nepodařilo se: ${res.error ?? ''}`,
      res.success ? 'ok' : 'err',
    );
  });
  $('set-start-mining').addEventListener('change', (event) =>
    void saveSetting({ startMiningOnLaunch: (event.target as HTMLInputElement).checked }),
  );
  $('set-tray').addEventListener('change', (event) =>
    void saveSetting({ minimizeToTray: (event.target as HTMLInputElement).checked }),
  );
  $('set-notifications').addEventListener('change', (event) =>
    void saveSetting({ notifications: (event.target as HTMLInputElement).checked }),
  );
  $('set-channel').addEventListener('change', (event) =>
    void saveSetting({ updateChannel: (event.target as HTMLSelectElement).value as 'stable' | 'beta' }),
  );
  // Jazyk: reload je nejjistější — všechny dynamické stringy se vykreslí znovu.
  $('set-language').addEventListener('change', async (event) => {
    const value = (event.target as HTMLSelectElement).value;
    const lang: UiLang = isUiLang(value) ? value : 'cs';
    const res = await api().settings.save({ language: lang });
    if (res.success) {
      setUiLang(lang);
      applyI18n(document.body);
      // Krátká prodleva, ať uživatel vidí, že se volba projeví.
      setTimeout(() => location.reload(), 350);
    } else {
      msg('settings-msg', t('Uložení selhalo.'), 'err');
    }
  });
  $('set-update-now').addEventListener('click', async () => {
    msg('settings-update-msg', 'Kontroluji…', 'muted');
    const res = await api().update.check();
    msg(
      'settings-update-msg',
      res.success ? 'Zkontrolováno — stav je v tabu Licence.' : `Kontrola selhala: ${res.error ?? ''}`,
      res.success ? 'ok' : 'err',
    );
  });
  $('set-open-logs').addEventListener('click', () => void api().app.logs());
  $('set-reset').addEventListener('click', async () => {
    await api().settings.save({
      startMiningOnLaunch: false,
      minimizeToTray: true,
      updateChannel: 'stable',
      notifications: true,
    });
    await refreshSettings();
    msg('settings-msg', 'Vráceno na výchozí nastavení.', 'ok');
  });

  $('btn-refresh').addEventListener('click', () => void refreshAll());
  $('btn-start').addEventListener('click', async () => {
    const res = await api().mining.start();
    msg('dash-msg', res.success ? 'Těžba spuštěna.' : `Chyba: ${res.error ?? 'neznámá'}`, res.success ? 'ok' : 'err');
  });
  $('btn-stop').addEventListener('click', async () => {
    await api().mining.stop();
    msg('dash-msg', 'Těžba zastavena.', 'ok');
  });

  $('btn-apply').addEventListener('click', async () => {
    const res = await api().mining.applyConfig(readMineForm());
    msg('mine-msg', res.success ? 'Uloženo a restartováno.' : `Chyba: ${res.error ?? 'neznámá'}`, res.success ? 'ok' : 'err');
  });
  $('btn-save').addEventListener('click', async () => {
    const res = await api().config.save(readMineForm());
    msg('mine-msg', res ? 'Uloženo.' : 'Uloženo.', 'ok');
  });

  $('btn-wallet-create').addEventListener('click', async () => {
    const label = $<HTMLInputElement>('wallet-label').value.trim() || 'peněženka';
    const record = await api().wallet.generate(label);
    await reloadWallets();
    activeWallet = record.id;
    await reloadWallets();
    msg('wallet-msg', 'Peněženka vytvořena. Zobraz a zapiš si obnovovací frázi.', 'warn');
    const revealed = await api().wallet.revealSeed(record.id);
    if (revealed.success && revealed.secret) {
      openModal({
        title: 'Obnovovací fráze',
        text: 'Zapiš si ji na papír a ulož mimo počítač. Nikomu ji neposílej.',
        secret: revealed.secret,
        copy: true,
      });
    }
  });
  $('btn-wallet-import').addEventListener('click', async () => {
    const mnemonic = await askText('Import peněženky', 'Vlož obnovovací frázi (12–24 slov).');
    if (!mnemonic) return;
    try {
      await api().wallet.importMnemonic($<HTMLInputElement>('wallet-label').value.trim() || 'import', mnemonic);
      await reloadWallets();
      msg('wallet-msg', 'Peněženka importována.', 'ok');
    } catch (error) {
      msg('wallet-msg', `Import selhal: ${String(error)}`, 'err');
    }
  });
  for (const id of ['btn-wallet-seed', 'btn-wallet-seed-2']) document.getElementById(id)?.addEventListener('click', async () => {
    await withActiveWallet(async (id) => {
      const revealed = await api().wallet.revealSeed(id);
      if (revealed.success && revealed.secret) {
        openModal({
          title: 'Obnovovací fráze',
          text: 'Kdokoli, kdo ji uvidí, může utratit prostředky.',
          secret: revealed.secret,
          copy: true,
        });
      } else {
        msg('wallet-msg', revealed.error ?? 'Nepodařilo se zobrazit frázi.', 'err');
      }
    });
  });
  $('btn-balance').addEventListener('click', () => void refreshBalance());
  $('btn-coins-refresh').addEventListener('click', () => void refreshCoins());
  $('btn-copy-address').addEventListener('click', async () => {
    const address = $('receive-address').textContent?.trim();
    if (!address || address === '—') return;
    await navigator.clipboard.writeText(address);
    msg('wallet-msg', 'Adresa zkopírována.', 'ok');
  });
  for (const id of ['btn-wallet-backup', 'btn-wallet-backup-2']) document.getElementById(id)?.addEventListener('click', async () => {
    await withActiveWallet(async (id) => {
      const res = await api().wallet.backup(id);
      msg(
        'wallet-msg',
        res.success ? `Záloha uložena: ${res.path}` : `Záloha se nepodařila: ${res.error ?? ''}`,
        res.success ? 'ok' : 'err',
      );
    });
  });
  $('btn-send').addEventListener('click', async () => {
    await withActiveWallet(async (id) => {
      const to = $<HTMLInputElement>('send-to').value.trim();
      const amount = Number($<HTMLInputElement>('send-amount').value);
      const memo = $<HTMLInputElement>('send-memo').value.trim();
      if (!to || !(amount > 0)) {
        msg('send-msg', 'Doplň cíl a částku.', 'warn');
        return;
      }
      const check = await api().wallet.validate(to);
      if (!check.valid) {
        msg('send-msg', 'Cíl není platná zion1 / zpq1m65 adresa.', 'err');
        return;
      }
      const confirm = await api().app.confirm({
        title: t('Odeslat ZION?'),
        message: t(`Odeslat ${amount} ZION na ${to}?`),
        detail: t('Akci nelze vrátit.'),
        confirmLabel: t('Odeslat'),
        destructive: true,
      });
      if (!confirm.confirmed) {
        msg('send-msg', 'Zrušeno.', 'muted');
        return;
      }
      const res = await api().wallet.send({ id, to, amount, memo: memo || undefined, confirmed: true });
      msg(
        'send-msg',
        res.sent ? `Odesláno: ${res.txId}` : `Chyba: ${res.error ?? 'neznámá'}`,
        res.sent ? 'ok' : 'err',
      );
      if (res.sent) {
        await new Promise((r) => setTimeout(r, 1500));
        void refreshBalance();
      }
    });
  });
  $('btn-consolidate').addEventListener('click', async () => {
    await withActiveWallet(async (id) => {
      const confirm = await api().app.confirm({
        title: t('Konsolidovat UTXO?'),
        message: t('Sloučí roztříštěné UTXO do větších výstupů (pomůže s velkými platbami).'),
        detail: t('Zaplatíš běžný síťový poplatek za každé kolo.'),
        confirmLabel: t('Konsolidovat'),
      });
      if (!confirm.confirmed) return;
      const res = await api().wallet.consolidate({ id, confirmed: true });
      msg(
        'send-msg',
        res.sent ? `Konsolidace odeslána: ${res.txId}` : `Chyba: ${res.error ?? 'neznámá'}`,
        res.sent ? 'ok' : 'err',
      );
    });
  });

  $('btn-licence-set').addEventListener('click', async () => {
    const key = $<HTMLInputElement>('licence-key').value.trim();
    const res = await api().licence.set(key);
    msg('licence-msg', res.success ? `Licence aktivní (${res.masked ?? ''}).` : `Chyba: ${res.error ?? ''}`, res.success ? 'ok' : 'err');
    await refreshLicence();
  });
  $('btn-licence-validate').addEventListener('click', async () => {
    const res = await api().licence.validate();
    msg(
      'licence-msg',
      res.online
        ? 'Server licenci potvrdil.'
        : res.inGrace
          ? `Server nedostupný — licence běží v offline grace${res.reason ? ` (${res.reason})` : ''}.`
          : `Licence není platná${res.reason ? `: ${res.reason}` : ''}.`,
      res.online ? 'ok' : res.inGrace ? 'warn' : 'err',
    );
    await refreshLicence();
  });

  $('btn-update-check').addEventListener('click', async () => {
    const res = (await api().update.check()) as {
      success: boolean;
      error?: string;
      info?: { version?: string } | null;
      decision?: { action?: string; reason?: string; candidate?: { version?: string } };
    };
    if (!res.success) {
      msg('update-msg', `Chyba: ${res.error ?? 'neznámá'}`, 'err');
      return;
    }
    const action = res.decision?.action;
    if (action === 'blocked-licence') {
      msg('update-msg', `Update je licence-gated: ${res.decision?.reason ?? 'chybí licence'}.`, 'warn');
    } else if (action === 'update') {
      msg('update-msg', `Nová verze ${res.decision?.candidate?.version ?? ''} — klikni na Stáhnout.`, 'ok');
    } else if (action === 'none') {
      msg('update-msg', 'Máš nejnovější verzi.', 'ok');
    } else if (res.info?.version) {
      msg('update-msg', `K dispozici ${res.info.version} (nebo už aktuální).`, 'ok');
    } else {
      msg('update-msg', 'Zkontrolováno.', 'ok');
    }
  });
  $('btn-update-download').addEventListener('click', async () => {
    const res = await api().update.download();
    msg('update-msg', res.success ? 'Stahuji aktualizaci…' : `Chyba: ${res.error}`, res.success ? 'ok' : 'err');
  });
  $('btn-update-install').addEventListener('click', async () => {
    const res = await api().update.install();
    msg('update-msg', res.success ? 'Instaluji a restartuji…' : `Chyba: ${res.error}`, res.success ? 'ok' : 'err');
  });

  $('btn-node-start').addEventListener('click', async () => {
    const res = await api().node.start();
    msg('node-msg', res.success ? 'Node startuje…' : `Chyba: ${res.error}`, res.success ? 'ok' : 'err');
    await refreshNode();
  });
  $('btn-node-stop').addEventListener('click', async () => {
    await api().node.stop();
    msg('node-msg', 'Node zastaven.', 'ok');
    await refreshNode();
  });

  $('btn-logs-open').addEventListener('click', () => void api().app.logs());
  $('btn-logs-copy').addEventListener('click', async () => {
    const { lines } = await api().app.logsTail(400);
    const { version } = config ?? { version: '?' };
    const header = `ZION Desktop ${version} · ${new Date().toISOString()}`;
    await navigator.clipboard.writeText([header, ...lines].join('\n'));
    msg('dash-msg', 'Diagnostika zkopírována do schránky.', 'ok');
  });
  $('btn-logs-refresh').addEventListener('click', () => void refreshLogs());

  $('btn-zis-login').addEventListener('click', async () => {
    const res = await api().zis.loginUrl();
    msg('zis-msg', res.success ? 'Otevřel jsem prohlížeč — dokonči přihlášení tam.' : 'Login se nepodařil spustit.', res.success ? 'ok' : 'err');
  });
  $('btn-zis-logout').addEventListener('click', async () => {
    await api().zis.logout();
    msg('zis-msg', 'Odhlášeno.', 'ok');
    void refreshZisCard();
  });
  $('btn-zis-login-2').addEventListener('click', async () => {
    const res = await api().zis.loginUrl();
    msg(
      'zis-msg-2',
      res.success ? 'Otevřel jsem prohlížeč — dokonči přihlášení tam.' : 'Login se nepodařil spustit.',
      res.success ? 'ok' : 'err',
    );
    setTimeout(() => void refreshZisCard(), 8000);
  });
  $('btn-zis-logout-2').addEventListener('click', async () => {
    await api().zis.logout();
    msg('zis-msg-2', 'Odhlášeno.', 'ok');
    void refreshZisCard();
  });

  $('wiz-next').addEventListener('click', () => void wizardNext());
  $('wiz-back').addEventListener('click', () => wizardBack());
  $('wiz-skip').addEventListener('click', () => closeWizard());
  $('wiz-create').addEventListener('click', async () => {
    const label = $<HTMLInputElement>('wiz-wallet-label').value.trim() || 'hlavní';
    const record = await api().wallet.generate(label);
    await reloadWallets();
    activeWallet = record.id;
    await reloadWallets();
    const revealed = await api().wallet.revealSeed(record.id);
    if (revealed.success && revealed.secret) {
      openModal({
        title: 'Obnovovací fráze — zapiš si ji',
        text: 'Kdokoli, kdo ji uvidí, může utratit prostředky. Ulož ji mimo počítač.',
        secret: revealed.secret,
        copy: true,
      });
    }
    msg('wiz-wallet-msg', 'Peněženka vytvořena.', 'ok');
  });
  $('wiz-import').addEventListener('click', async () => {
    const mnemonic = await askText('Import peněženky', 'Vlož obnovovací frázi (12–24 slov).');
    if (!mnemonic) return;
    try {
      await api().wallet.importMnemonic($<HTMLInputElement>('wiz-wallet-label').value.trim() || 'import', mnemonic);
      await reloadWallets();
      msg('wiz-wallet-msg', 'Peněženka importována.', 'ok');
    } catch (error) {
      msg('wiz-wallet-msg', `Import selhal: ${String(error)}`, 'err');
    }
  });
  // ── Dashboard: hashrate jednotky, HW rescan, share/pool refresh ─────
  const HASH_UNITS: Array<typeof hashrateUnit> = ['auto', 'H/s', 'kH/s', 'MH/s', 'GH/s', 'TH/s'];
  for (const id of ['st-hashrate', 'st-hashrate-unit']) {
    document.getElementById(id)?.addEventListener('click', () => {
      const idx = HASH_UNITS.indexOf(hashrateUnit);
      hashrateUnit = HASH_UNITS[(idx + 1) % HASH_UNITS.length];
      renderStats(currentStats);
      void refreshDashTelemetry();
    });
  }
  // Výběr coinu pro GPU / CPU stream (Engine B panel nahoře).
  document.getElementById('eb-coin-gpu')?.addEventListener('change', (ev) => {
    void applyCoinSelection('gpu', (ev.target as HTMLSelectElement).value);
  });
  document.getElementById('eb-coin-cpu')?.addEventListener('change', (ev) => {
    void applyCoinSelection('cpu', (ev.target as HTMLSelectElement).value);
  });
  $('btn-hw-rescan').addEventListener('click', async () => {
    msg('gpu-note', 'Znovu detekuji hardware…', 'muted');
    const info = await api().gpus.info(true);
    renderGpus(info);
    if (config) renderMineForm(config.miningConfig, info.devices ?? []);
    msg('gpu-note', 'Detekce dokončena.', 'ok');
  });
  $('btn-history-refresh').addEventListener('click', () => void refreshHistory());

  // ── Peněženka: QTC send (potvrzení v main procesu) ──────────────────
  $('btn-qtc-send').addEventListener('click', async () => {
    await withActiveWallet(async (id) => {
      const to = $<HTMLInputElement>('qtc-send-to').value.trim();
      const amountQtc = Number($<HTMLInputElement>('qtc-send-amount').value);
      if (!to || !(amountQtc > 0)) {
        msg('qtc-msg', 'Doplň cíl (qz…) a částku.', 'warn');
        return;
      }
      const confirm = await api().app.confirm({
        title: t('Odeslat QTC?'),
        message: t(`Odeslat ${amountQtc} QTC na ${to}?`),
        detail: t('Transakce je podepsaná derive_addr — akci nelze vrátit.'),
        confirmLabel: t('Odeslat QTC'),
        destructive: true,
      });
      if (!confirm.confirmed) {
        msg('qtc-msg', 'Zrušeno.', 'muted');
        return;
      }
      msg('qtc-msg', 'Podepisuji a odesílám…', 'muted');
      const res = await api().coinsExtra.qtcSend({ id, to, amountQtc, confirmed: true });
      msg(
        'qtc-msg',
        res.ok ? `Odesláno: ${res.txHash ?? 'tx odeslána'}` : `Chyba: ${res.error ?? 'neznámá'}`,
        res.ok ? 'ok' : 'err',
      );
      if (res.ok) {
        $<HTMLInputElement>('qtc-send-amount').value = '';
        void refreshCoinDetails();
      }
    });
  });

  // ── AI chat ─────────────────────────────────────────────────────────
  $('btn-ai-send').addEventListener('click', () => void aiSend());
  $('ai-input').addEventListener('keydown', (event) => {
    if (event.key === 'Enter') void aiSend();
  });

  $('btn-wizard').addEventListener('click', () => openWizard());

  void api().app.autostart.get().then((state) => {
    const box = $<HTMLInputElement>('autostart');
    box.checked = state.enabled === true;
    if (state.supported === false) {
      box.disabled = true;
      box.parentElement?.setAttribute('title', 'Autostart není na této platformě podporovaný.');
    }
  });
  $('autostart').addEventListener('change', async () => {
    const box = $<HTMLInputElement>('autostart');
    const res = await api().app.autostart.set(box.checked);
    if (!res.success) {
      box.checked = !box.checked;
      msg('zis-msg', `Autostart se nepodařilo nastavit: ${res.error ?? ''}`, 'err');
    }
  });

  $('btn-buy-vip').addEventListener('click', () => {
    void api().app.openExternal('https://market.zionterranova.com/shop?category=software');
  });

  $('modal-copy').addEventListener('click', async () => {
    if (!modalCopyValue) return;
    await navigator.clipboard.writeText(modalCopyValue);
    $('modal-title').textContent = 'Zkopírováno';
  });
  $('modal-close').addEventListener('click', () => {
    if (modalCloseAction) modalCloseAction();
    else closeModal();
  });
  document.addEventListener('keydown', (event) => {
    if (event.key !== 'Escape' || $('modal').hidden) return;
    if (modalCloseAction) modalCloseAction();
    else closeModal();
  });
}

/* ── boot ────────────────────────────────────────────────────────────── */

async function refreshAll(): Promise<void> {
  restoreHashrateHistory();
  config = await api().config.get();
  renderHeader();
  const info = await api().gpus.info();
  renderMineForm(config.miningConfig, info.devices ?? []);
  renderGpus(info);
  const stats = await api().mining.stats();
  renderStats(stats);
  void applyHeroArt();
  await reloadWallets();
  await refreshLicence();
  await refreshUpdate();
  // First-run: bez peněženky nemá smysl tlačítko Start — navedeme uživatele.
  if (wallets.length === 0) {
    switchTab('wallet');
    msg('wallet-msg', 'Začni vytvořením peněženky (nebo importem fráze).', 'warn');
  }
  if (location.search.includes('skipWizard')) localStorage.setItem(WIZARD_KEY, '1');
  if (localStorage.getItem(WIZARD_KEY) !== '1') openWizard();
  // QA utilita (`?tab=dash`) — jinak první běh vždy skončí na Peněžence.
  const tabParam = new URLSearchParams(location.search).get('tab');
  if (tabParam) switchTab(tabParam);
}

void (async () => {
  // Jazyk co nejdřív — settings.get je lokální JSON, čte se rychle.
  try {
    const s = await api().settings.get();
    initUiLang(s.language ?? 'cs');
  } catch {
    initUiLang('cs');
  }
  startI18nObserver();
  applyI18n(document.body);
  wire();
  try {
    await refreshAll();
  } catch (error) {
    msg('dash-msg', `Start selhal: ${String(error)}`, 'err');
  }
  unsubscribeStats = api().mining.onStats((stats) => renderStats(stats));
  // Share události: tail + živý stream z miner stdout.
  api()
    .shareEventsTail(50)
    .then(({ events }) => {
      for (const ev of events) pushShareEvent(ev);
    })
    .catch(() => undefined);
  unsubscribeShares = api().onShareEvent(pushShareEvent);
  // Dashboard data: pool stats, živá telemetrie, payouty — napřed jednou.
  void refreshPoolInfo();
  void refreshDashTelemetry();
  void aiStatus();
  api().update.onEvent(({ event, payload }) => {
    const info = payload as { version?: string; percent?: number } | undefined;
    if (event === 'available') {
      msg('update-msg', `Nová verze ${info?.version ?? ''} je k dispozici — klikni na Stáhnout.`, 'ok');
    } else if (event === 'not-available') {
      msg('update-msg', 'Máš nejnovější verzi.', 'ok');
    } else if (event === 'progress') {
      const pct = info?.percent != null ? `${info.percent.toFixed(0)} %` : '…';
      msg('update-msg', `Stahuji aktualizaci: ${pct}`, 'warn');
    } else if (event === 'downloaded') {
      msg('update-msg', 'Staženo — klikni na Nainstalovat (restartuje aplikaci).', 'ok');
      // Systémové oznámení: uživatel nemusí mít otevřený tab Licence.
      try {
        if (typeof Notification !== 'undefined' && Notification.permission === 'granted') {
          new Notification(t('ZION: aktualizace je připravená'), {
            body: t('Nainstaluje se při ukončení aplikace, nebo klikni na Nainstalovat.'),
          });
        }
      } catch {
        /* oznámení jsou nadstavba — nikdy nesmí shodit UI */
      }
    } else if (event === 'error') {
      msg('update-msg', `Chyba aktualizace: ${String(payload)}`, 'err');
    } else if (event === 'checking') {
      msg('update-msg', 'Kontroluji aktualizace…', 'muted');
    }
  });
  setInterval(() => void refreshNode(), 5000);
  // Pool statistiky — veřejné API, aktualizace 30 s (jen když je dashboard aktivní).
  setInterval(() => {
    if (document.querySelector('section[data-pane="dash"]')?.classList.contains('active')) {
      void refreshPoolInfo();
    }
  }, 30_000);
  // Telemetrie obou karet — 10 s (nvidia-smi + SRBMiner API; dřív 30 s,
  // takže AMD půl minuty chyběla).
  setInterval(() => {
    if (document.querySelector('section[data-pane="dash"]')?.classList.contains('active')) {
      void refreshDashTelemetry();
    }
  }, 10_000);
  setInterval(() => {
    if (document.querySelector('section[data-pane="dash"]')?.classList.contains('active')) {
      void refreshDashHardware();
    }
  }, 10_000);
  // Wallet doplňky (historie/payouty/coin detail) — pomaleji, jen na wallet tabu.
  setInterval(() => {
    if (document.querySelector('section[data-pane="wallet"]')?.classList.contains('active') && activeWallet) {
      void refreshHistory();
      void refreshPayouts();
      void refreshCoinDetails();
    }
  }, 60_000);
  // Per-GPU karty se obnovují pomaleji (teploty/utilizace nejsou zdarma).
  setInterval(() => {
    if (document.querySelector('section[data-pane="dash"]')?.classList.contains('active')) {
      void api().gpus.info().then((info) => renderGpus(info)).catch(() => undefined);
    }
    if (document.querySelector('section[data-pane="settings"]')?.classList.contains('active')) {
      void refreshTelemetry();
    }
  }, 10_000);
  window.addEventListener('beforeunload', () => {
    unsubscribeStats?.();
    unsubscribeShares?.();
  });
})();
