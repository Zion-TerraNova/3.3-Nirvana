/**
 * @zion/protocol — sdílené typy a kontrakty pro klienta i server.
 * Žádný React, žádný DOM, žádný fetch.
 */

/* ---------- verze protokolu (WS) ---------- */

/**
 * Historie:
 *  1 — první kontrakt: chain/pool status, tabulky, portálové manifesty.
 *  2 — **realtime** (`services/realtime`): `hello`/`welcome`, místnosti,
 *      presence, chat (historie 200 v RAM) a chybové kódy. Starý klient by
 *      neuměl `joined`/`presence` a server by posílal neznámé zprávy.
 *  3 — **závod** (F7b): místnost má `game` (`chat` | `race`), klient posílá
 *      `input` a server `snapshot` + události `race` (start / cíl / konec).
 *      Starý klient by v místnosti závodu neposlal vstup a neviděl by vozy,
 *      proto se verze zvedá — nasazuje se spolu se serverem.
 *
 * Formát se mění jen tady; klient i služba importují **tentýž** soubor.
 */
export const PROTO_VERSION = 3;

/* ---------- jazyky ---------- */

export const LANGS = ["cs", "en", "es", "pt", "fr"] as const;
export type Lang = (typeof LANGS)[number];
export const DEFAULT_LANG: Lang = "cs";
export const LANG_COOKIE = "zion_lang";

/**
 * Doména pro cookie `zion_lang`. Na produkci je `.zionterranova.com`, aby
 * volba jazyka přežila přechod apex ↔ app./pool./kingdom./market./oasis./nirvana.
 * Na localhostu (a jinde) zůstává host-only cookie — bez domény.
 */
export function langCookieDomain(hostname: string): string {
  return hostname === "zionterranova.com" || hostname.endsWith(".zionterranova.com")
    ? "; domain=.zionterranova.com"
    : "";
}

/** Hotová hodnota pro `document.cookie` / `Set-Cookie` (1 rok, samesite=lax). */
export function langCookieString(lang: Lang, hostname: string): string {
  return `${LANG_COOKIE}=${lang}; path=/; max-age=31536000; samesite=lax${langCookieDomain(hostname)}`;
}

export interface LocaleText {
  cs: string;
  en: string;
  es?: string;
  pt?: string;
  fr?: string;
}

export function isLang(value: unknown): value is Lang {
  return typeof value === "string" && (LANGS as readonly string[]).includes(value);
}

/** cs → en → (žádný) ; ostatní jazyky padají na en. */
export function pick(lang: Lang, text: LocaleText): string {
  if (lang === "cs") return text.cs;
  return text[lang] ?? text.en;
}

/* ---------- chain / pool ---------- */

export interface ChainStatus {
  height: number | null;
  peers: number | null;
  network: string | null;
  difficulty: number | null;
  updatedAt: string | null;
}

export interface PoolStatus {
  hashrate: number | null;
  miners: number | null;
  blocksFound: number | null;
  accepted: number | null;
  rejected: number | null;
  acceptRate: number | null;
  updatedAt: string | null;
}

export interface ServiceProbe {
  id: string;
  label: string;
  ok: boolean;
  latencyMs: number | null;
}

export interface StatusPayload {
  ok: boolean;
  stale: boolean;
  updatedAt: string | null;
  chain: ChainStatus | null;
  pool: PoolStatus | null;
  services?: ServiceProbe[];
}

/* ---------- pool tabulky ---------- */

export interface BlockRow {
  /** Pool ticker ('zion', 'qtc', 'prl', upstream leg). Absent = starší API/ops mapping. */
  coin?: string;
  height: number;
  ts: number | null;
  miner: string;
  status: string | null;
  reward: number | null;
  hash?: string;
  worker?: string;
  networkDifficulty?: number | null;
  shareDifficulty?: number | null;
  confirmedAt?: number | null;
  sharesSincePrev?: number | null;
  /** Pool luck v % (>100 = šťastnější než očekávání). */
  luckPct?: number | null;
}

export interface PayoutRow {
  /** Pool ticker of the payout coin ('zion', 'qtc', 'prl', …). */
  coin?: string;
  ts: number | null;
  address: string;
  amount: number;
  unit: string;
  txId: string;
  confirmations: number;
  status: string;
}

/** Per-coin stream row inside the public miners leaderboard. */
export interface PoolMinerStream {
  hpsLive: number | null;
  hps1h: number | null;
  acceptRate: number | null;
  validShares: number | null;
}

export interface MinerRow {
  address: string;
  /** Rig label — on the public feed the wallet arrives pre-masked (`zion1abc…xyz.rig`). */
  worker: string;
  /** Live rate of the dominant stream (`display_hps` upstream, else `hashrate_hps`). */
  hashrate: number | null;
  hashrate1h: number | null;
  hashrate24h: number | null;
  accepted: number;
  rejected: number;
  blocksFound: number | null;
  lastSeenSec: number | null;
  /** Coin of the dominant stream — cross-algo rates are not summable. */
  displayCoin: string | null;
  /** Per-coin stream breakdown keyed by pool coin ('zion' | 'qtc' | 'prl' | …). */
  streams: Record<string, PoolMinerStream> | null;
}

/** Coins served by the public pool `/public/v1/coins` feed. QTU is exposed as QTC.
 *  `vrsc`…`krx` are auxPoW upstream legs that settle through unified ZION payouts. */
export type PoolCoin =
  | "zion"
  | "qtc"
  | "prl"
  | "vrsc"
  | "zano"
  | "rtm"
  | "evr"
  | "mewc"
  | "zec"
  | "zcl"
  | "phx"
  | "krx";

/** Ticker the pool actually pays out in. Unified (aux) coins pay ZION. */
export type PoolPayoutUnit = "ZION" | "QTC" | "PRL";

export interface PoolMinerDetail {
  coin: PoolCoin;
  unit: PoolPayoutUnit;
  wallet: string;
  active: boolean;
  workers: { name: string; hashrate: number | null; accepted: number; rejected: number; lastSeenSec: number | null }[];
  accepted: number;
  rejected: number;
  /** Exact decimal display amounts, not atomic-unit numbers. Null means unavailable. */
  unpaid: string | null;
  minPayout: string | null;
  /** Legacy BFF alias: ZION only; null for native-coin balances. */
  unpaidZion: number | null;
  /** Unix seconds (not elapsed age). */
  lastSeenSec: number | null;
  /** Approximate display coins/day from historical pool payouts and current PPLNS weight. */
  estDaily: number | null;
  /** Miner's weight fraction of this coin's PPLNS window (0..1). */
  windowShare: number | null;
  /** Estimated coins per block, exact display units (string, like unpaid). */
  estPerBlock: string | null;
  /** Seconds until `unpaid` crosses `minPayout`; 0 = eligible for next batch; null = unknown rate. */
  payoutEtaSec: number | null;
  /** Sum of confirmed payouts, exact display units; null when the payouts feed failed. */
  totalPaid: string | null;
  /** This miner's payout history (newest first, capped). */
  payouts: PoolMinerPayout[];
}

export interface PoolMinerPayout {
  ts: number | null;
  /** Exact display units (string), null when the amount could not be normalized. */
  amount: string | null;
  unit: PoolPayoutUnit;
  txId: string;
  confirmations: number;
  status: string;
}

export interface PoolMinerHistoryPoint {
  ts: number;
  hps: number;
  /** Cumulative accepted/rejected share counters at this sample (worker quality deltas). */
  accepted?: number;
  rejected?: number;
}

/* ---------- portálový manifest (budoucí shell) ---------- */

export type PortalAuth = "none" | "session" | "pass";
export type PortalWindowKind = "table" | "detail" | "form" | "scene";

export interface PortalWindow {
  id: string;
  title: LocaleText;
  kind: PortalWindowKind;
  route?: string;
}

export interface PortalManifest {
  id: string;
  title: LocaleText;
  icon: string;
  auth: PortalAuth;
  windows: PortalWindow[];
  reads: string[];
  writes?: string[];
}

/* ---------- chybové kódy API ---------- */

export const API_ERRORS = {
  unauthenticated: "unauthenticated",
  passRequired: "pass_required",
  backendUnavailable: "backend_unavailable",
  rateLimited: "rate_limited",
  badRequest: "bad_request",
} as const;

export type ApiErrorCode = (typeof API_ERRORS)[keyof typeof API_ERRORS];

/* ---------- realtime (services/realtime) ---------- */

/** Kolik lidí se vejde do jedné místnosti. */
export const MAX_PLAYERS = 8;
/** Závod: stejná kapacita jako místnost (dráha má 8 míst na roštu). */
export const RACE_MAX_PLAYERS = 8;
/** Kolik místností může být otevřených současně. */
export const MAX_ROOMS = 4;
/** Maximum jednoho WS rámce. Větší = zahodit, ne parsovat. */
export const MAX_FRAME_BYTES = 4096;
/** Strop příchozích zpráv na spojení (rezerva nad chatem i pingem). */
export const MAX_INBOUND_PER_SEC = 40;
/** Kolik zpráv drží historie jedné místnosti (jen RAM, restart = prázdno). */
export const CHAT_HISTORY_LEN = 200;
/** Maximum znaků jedné zprávy. */
export const CHAT_MAX_LEN = 240;
/** Chat rate limit: tolik zpráv za tolik milisekund. */
export const CHAT_RATE_MESSAGES = 2;
export const CHAT_RATE_WINDOW_MS = 2000;
/** Ping od serveru a timeout ticha. */
export const HEARTBEAT_MS = 20_000;
export const IDLE_TIMEOUT_MS = 60_000;
/** ID místnosti: malá písmena, číslice a pomlčka. */
export const ROOM_ID_RE = /^[a-z0-9][a-z0-9-]{0,23}$/;

export type NetRole = "zis" | "guest";

/** Co o hráči smí vědět klient. Identitu dodává server, nikdy klient. */
export interface NetIdentity {
  id: string;
  name: string;
  role: NetRole;
  avatarId: number | null;
}

export interface PlayerSummary {
  id: string;
  name: string;
  role: NetRole;
  avatarId: number | null;
}

export type RoomGame = "chat" | "race";

export interface RoomInfo {
  id: string;
  game: RoomGame;
  players: number;
  capacity: number;
  history: number;
}

export interface ChatLine {
  id: string;
  at: number;
  room: string;
  authorId: string;
  author: string;
  text: string;
}

export type ErrorCode =
  | "bad_frame"
  | "rate_limited"
  | "read_only"
  | "room_full"
  | "unknown_room"
  | "too_long"
  | "not_in_room"
  | "proto_mismatch";

/** Vstup vozidla v místnosti závodu (každé −1..1, ručka/nitro 0..1). */
export interface RaceInput {
  throttle: number;
  steer: number;
  handbrake: number;
  boost: number;
}

export interface RacePlayerSnapshot {
  id: string;
  name: string;
  avatarId: number | null;
  x: number;
  z: number;
  heading: number;
  speed: number;
  nitro: number;
  lap: number;
  checkpoint: number;
  offTrack: boolean;
  /** `null` = ještě jede; jinak čas dojetí v ms od startu. */
  finishedAtMs: number | null;
  lastLapMs?: number | null;
  bestLapMs?: number | null;
}

export type RacePhase = "countdown" | "running" | "ended";

export interface RaceSnapshot {
  state: RacePhase;
  /** Zbývající sekundy odpočtu (0 mimo odpočet). */
  countdown: number;
  raceSeconds: number;
  laps: number;
  checkpoints: number;
  players: RacePlayerSnapshot[];
}

export interface RaceStanding {
  id: string;
  name: string;
  totalSeconds: number | null;
  laps: number;
}

export type RaceEventPayload =
  | { kind: "race_start"; at: number }
  | { kind: "finish"; id: string; name: string; totalSeconds: number; position: number }
  | { kind: "race_end"; standings: RaceStanding[] };

export type ClientMessage =
  | { type: "join"; room: string; game?: RoomGame }
  | { type: "leave" }
  | { type: "chat"; text: string }
  | { type: "input"; input: Partial<RaceInput> }
  | { type: "ping"; t: number };

export type ServerMessage =
  | {
      type: "welcome";
      proto: number;
      /** ID tohoto spojení (ne uživatele) — shoduje se s `id` ve snapshotech. */
      session: string;
      you: NetIdentity;
      rooms: RoomInfo[];
      /** Historie místnosti, do které se hráč připojil (nebo prázdná). */
      history: ChatLine[];
      chat: { maxLen: number; maxMessages: number; windowMs: number };
    }
  | { type: "joined"; room: RoomInfo; history: ChatLine[] }
  | { type: "left"; room: string }
  | { type: "presence"; room: string; members: PlayerSummary[] }
  | { type: "chat"; line: ChatLine }
  | { type: "snapshot"; race: RaceSnapshot }
  | { type: "race"; event: RaceEventPayload }
  | { type: "system"; room: string; at: number; text: string }
  | { type: "pong"; t: number; at: number }
  | { type: "error"; code: ErrorCode; message?: string };

export const encodeMessage = (message: ServerMessage): string => JSON.stringify(message);

/**
 * Sanitizace textu: bez řídicích znaků, bez `<`/`>` (klient kreslí text, ne
 * HTML), srovnané mezery a strop `CHAT_MAX_LEN`. Vrací `""` pro prázdné.
 */
export function sanitizeChatText(value: unknown): string {
  if (typeof value !== "string") return "";
  return value
    // eslint-disable-next-line no-control-regex
    .replace(/[\u0000-\u001f\u007f<>]/g, "")
    .replace(/\s+/g, " ")
    .trim()
    .slice(0, CHAT_MAX_LEN);
}

/** Bezpečné parsování klientské zprávy — nikdy nevyhazuje. */
export function parseClientMessage(raw: string): ClientMessage | null {
  if (raw.length === 0 || raw.length > MAX_FRAME_BYTES) return null;
  let value: unknown;
  try {
    value = JSON.parse(raw);
  } catch {
    return null;
  }
  if (!value || typeof value !== "object") return null;
  const record = value as Record<string, unknown>;
  switch (record.type) {
    case "join": {
      if (typeof record.room !== "string" || !ROOM_ID_RE.test(record.room)) return null;
      const game =
        record.game === "race" || record.game === "chat"
          ? (record.game as RoomGame)
          : undefined;
      return game ? { type: "join", room: record.room, game } : { type: "join", room: record.room };
    }
    case "leave":
      return { type: "leave" };
    case "chat": {
      const text = sanitizeChatText(record.text);
      return text.length > 0 ? { type: "chat", text } : null;
    }
    case "input": {
      const raw = record.input;
      if (!raw || typeof raw !== "object") return null;
      const input: Partial<RaceInput> = {};
      for (const key of ["throttle", "steer", "handbrake", "boost"] as const) {
        const value = (raw as Record<string, unknown>)[key];
        if (typeof value === "number" && Number.isFinite(value)) {
          input[key] = value < -1 ? -1 : value > 1 ? 1 : value;
        }
      }
      return Object.keys(input).length > 0 ? { type: "input", input } : null;
    }
    case "ping":
      return typeof record.t === "number" && Number.isFinite(record.t)
        ? { type: "ping", t: record.t }
        : null;
    default:
      return null;
  }
}

export * from "./links";
export * from "./social-rules";
