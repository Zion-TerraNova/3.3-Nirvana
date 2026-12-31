/**
 * Most mezi nativním desktop klientem (`clients/desktop`) a webovým ZionEngine.
 *
 * Architektura (D-103): hlavním oknem desktop klienta je kanonický ZionEngine na
 * `https://zionterranova.com` se zúženým preloadem (`window.zionMiner`). Web NIKDY
 * nedostává plné `window.zion` API (žádný seed, žádný send, žádný licence klíč) —
 * jen stav těžby a explicitní ovládání mineru. Změna payout adresy na adresu mimo
 * vault / aktuální config vyžaduje nativní OS potvrzení v main procesu (u Public
 * platí i nadále zero-config lock na peněženku z trezoru).
 *
 * Soubor je čistý (bez DOM/Electronu) — sdílejí ho obě strany z jednoho místa.
 */

export type DesktopTheme = "dark" | "parchment";

export interface BridgeStream {
  id: number;
  coin: string;
  algo: string;
  hashrate: number;
  accepted: number;
  rejected: number;
  wallet: string;
  pool: string;
  engine?: string;
}

export interface BridgeGpuSummary {
  name: string;
  vramMb: number;
}

export interface BridgeStats {
  state: string;
  reachable: boolean;
  totalHashrate: number;
  /** Součet lokálního ZION streamu (H/s) — rychlá telemetrie pro reaktor, ne pool průměr. */
  zionHashrate: number;
  uptimeSec: number;
  accepted: number;
  rejected: number;
  streams: BridgeStream[];
  gpus: BridgeGpuSummary[];
}

export interface BridgeWalletInfo {
  id: string;
  label: string;
  address: string;
}

export interface BridgeNodeStatus {
  running: boolean;
  height: number | null;
}

export interface DesktopMinerBridgeState {
  ok: true;
  platform: "zion-desktop";
  version: string;
  edition: "vip" | "public";
  minerState: string;
  config: {
    walletAddress: string;
    poolAddr: string;
    workerName: string;
  };
  stats: BridgeStats;
  wallets: BridgeWalletInfo[];
  node: BridgeNodeStatus;
  theme: DesktopTheme;
  language: string;
  zisLoggedIn: boolean;
  at: number;
}

export interface DesktopBridgeStartRequest {
  walletAddress?: string;
}

export type DesktopBridgeStartCode =
  | "NO_WALLET"
  | "INVALID_WALLET"
  | "PUBLIC_VAULT_REQUIRED"
  | "CANCELLED"
  | "START_FAILED";

export interface DesktopBridgeStartResult {
  success: boolean;
  error?: string;
  code?: DesktopBridgeStartCode;
  walletAddress?: string;
}

/** API vystavené na `window.zionMiner` preloadem `engine-bridge.cjs`. */
export interface DesktopMinerBridge {
  readonly platform: "zion-desktop";
  getState(): Promise<DesktopMinerBridgeState>;
  startMining(req?: DesktopBridgeStartRequest): Promise<DesktopBridgeStartResult>;
  stopMining(): Promise<{ success: boolean; error?: string }>;
  openNativePanel(tab?: string): Promise<{ success: boolean }>;
  backToEngine(): Promise<{ success: boolean }>;
  retryEngine(): Promise<{ success: boolean }>;
  openApp(url: string): Promise<{ success: boolean; error?: string }>;
  setTheme(theme: DesktopTheme): Promise<{ theme: DesktopTheme }>;
  onStats(cb: (state: DesktopMinerBridgeState) => void): () => void;
  onTheme(cb: (theme: DesktopTheme) => void): () => void;
}

/** Globální rozhraní pro Web Engine (`window.zionMiner`). */
declare global {
  interface Window {
    zionMiner?: DesktopMinerBridge;
  }
}

export function isDesktopTheme(value: unknown): value is DesktopTheme {
  return value === "dark" || value === "parchment";
}

/**
 * Syntaktický předfiltr pro UI/bridge; autoritativní checksum kontrola je
 * vždy znovu v main procesu přes `isQzionAddress` ze `@zion/sdk`.
 */
export function isPlausibleZionPayout(value: unknown): value is string {
  if (typeof value !== "string" || value.includes("…")) return false;
  return /^zion1[a-z0-9]{25,60}$/i.test(value) || /^zpq1m65[a-z0-9]{59}$/i.test(value);
}

/** ZION stream v miner telemetrii (nativní coin, nikoliv aux/boost QTU/VRSC). */
export function isZionStream(stream: { coin?: string; algo?: string; engine?: string }): boolean {
  const coin = (stream.coin ?? "").trim().toUpperCase();
  if (coin === "ZION") return true;
  if (coin !== "") return false;
  return stream.algo === "ekam_deeksha" && stream.engine !== "srbminer";
}

export interface LocalMiningSummary {
  running: boolean;
  zionHashrateHps: number;
  zionWallet: string | null;
  activeStreams: number;
}

export function summarizeLocalMining(input: {
  minerState: string;
  streams: ReadonlyArray<{ coin?: string; algo?: string; engine?: string; hashrate: number; wallet?: string }>;
}): LocalMiningSummary {
  let zionHashrateHps = 0;
  let zionWallet: string | null = null;
  let activeStreams = 0;
  for (const s of input.streams) {
    const hps = Number.isFinite(s.hashrate) && s.hashrate > 0 ? s.hashrate : 0;
    if (hps > 0) activeStreams += 1;
    if (!isZionStream(s)) continue;
    zionHashrateHps += hps;
    if (!zionWallet && s.wallet && isPlausibleZionPayout(s.wallet)) zionWallet = s.wallet;
  }
  return {
    running: input.minerState === "running" || input.minerState === "starting",
    zionHashrateHps,
    zionWallet,
    activeStreams,
  };
}

/**
 * Lokální hashrate pro Engine B reaktor: když miner běží, má přednost před pool
 * průměrem (okamžitá odezva místo 25s latence). Když neběží, vrátí `null` a
 * ZionEngine použije původní pool lookup (`/api/pool/miner/<wallet>`).
 */
export function bridgeReactorHashrate(state: Pick<DesktopMinerBridgeState, "minerState" | "stats"> | null | undefined): number | null {
  if (!state || state.minerState !== "running") return null;
  const hps = state.stats.zionHashrate;
  return Number.isFinite(hps) && hps > 0 ? hps : null;
}

/** Efektivní těžební peněženka z mostu (stream wallet → config wallet). */
export function bridgeMiningWallet(state: Pick<DesktopMinerBridgeState, "config" | "stats"> | null | undefined): string | null {
  if (!state) return null;
  for (const s of state.stats.streams) {
    if (isZionStream(s) && isPlausibleZionPayout(s.wallet)) return s.wallet;
  }
  if (isPlausibleZionPayout(state.config.walletAddress)) return state.config.walletAddress;
  return null;
}

export type BridgeStartPlan =
  | { action: "start"; payload: Record<string, unknown>; needsConfirm: boolean; confirmAddress?: string }
  | { action: "error"; code: DesktopBridgeStartCode; message: string };

/**
 * Čisté rozhodnutí pro spuštění těžby z webového bridge:
 * - bez explicitní adresy: přesně stejná logika jako nativní Start (vault[0] nebo current.walletAddress),
 * - peněženka z vaultu: bez dialogu (uzavřený trezor klienta),
 * - nezměněná `current.walletAddress`: bez dialogu (opakovaný Start po pádu mineru),
 * - nová externí payout adresa: Public odmítne (zero-config lock), VIP musí potvrdit nativním OS dialogem.
 */
export function planBridgeStart(params: {
  requestedWallet?: string;
  edition: "vip" | "public";
  vaultAddresses: readonly string[];
  currentWallet: string;
}): BridgeStartPlan {
  const req = (params.requestedWallet ?? "").trim();
  if (!req) {
    const fallback = params.vaultAddresses[0] || params.currentWallet.trim();
    if (!fallback) {
      return { action: "error", code: "NO_WALLET", message: "Chybí payout peněženka — vytvoř ji nebo načti v panelu Peněženka." };
    }
    return { action: "start", payload: {}, needsConfirm: false };
  }
  if (!isPlausibleZionPayout(req)) {
    return { action: "error", code: "INVALID_WALLET", message: "Payout adresa musí být platná zion1… nebo zpq1m65… adresa." };
  }
  if (params.vaultAddresses.includes(req) || req === params.currentWallet.trim()) {
    return { action: "start", payload: { walletAddress: req }, needsConfirm: false };
  }
  if (params.edition === "public") {
    return {
      action: "error",
      code: "PUBLIC_VAULT_REQUIRED",
      message: "Public edice těží na peněženku ze svého trezoru. Vytvoř nebo importuj ji v panelu Peněženka.",
    };
  }
  return {
    action: "start",
    payload: { walletAddress: req, rigMode: true },
    needsConfirm: true,
    confirmAddress: req,
  };
}
