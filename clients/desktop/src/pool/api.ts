/**
 * Veřejné API poolu `pool.zionterranova.com/public/v1/*` — síťové statistiky,
 * PPLNS fee split a payouty konkrétní adresy.
 *
 * Všechno je read-only a veřejné (žádná autentizace). Každý fetch má timeout;
 * selhání = `null`/`ok:false` — UI ukáže „—“, nikdy nevyrobí číslo.
 */

const POOL_API = (process.env.ZION_POOL_API_URL ?? 'https://pool.zionterranova.com').replace(/\/+$/, '');

async function fetchJson<T>(path: string, timeoutMs = 8000): Promise<T | null> {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), timeoutMs);
  try {
    const res = await fetch(`${POOL_API}${path}`, {
      signal: controller.signal,
      headers: { accept: 'application/json' },
    });
    if (!res.ok) return null;
    return (await res.json()) as T;
  } catch {
    return null;
  } finally {
    clearTimeout(timer);
  }
}

export interface PoolNetworkStats {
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
  windowUsed: string | null;
  windowSize: string | null;
}

interface RawCoinStats {
  ok?: boolean;
  coin?: string;
  hashrate?: { live?: number; '1h'?: number };
  active_miners?: number;
  miners_online?: number;
  shares?: { accepted?: number; rejected?: number };
  served_difficulty?: number;
  payouts_24h?: string | number;
  blocks?: {
    found?: number;
    confirmed?: number;
    pending?: number;
    orphaned?: number;
    luck_100?: number;
    luck_500?: number;
  };
  window_weight?: string;
}

interface RawPplns {
  ok?: boolean;
  fee_split_pct?: { miner?: number; pool?: number; humanitarian?: number; issobella?: number };
  miners_in_window?: number;
  miners_with_unpaid?: number;
  payout_rounds?: number;
  window_used?: number | string;
  window_size?: number | string;
  top_miner_share_pct?: number;
}

export interface PoolInfo {
  stats: PoolNetworkStats | null;
  pplns: {
    feeSplit: { miner: number; pool: number; humanitarian: number; issobella: number } | null;
    minersInWindow: number | null;
    minersWithUnpaid: number | null;
    payoutRounds: number | null;
    topMinerSharePct: number | null;
  } | null;
  ok: boolean;
  at: number;
}

/** Statistiky sítě ZION + PPLNS split — jeden card na dashboardu. */
export async function fetchPoolInfo(): Promise<PoolInfo> {
  const [rawStats, rawPplns] = await Promise.all([
    fetchJson<RawCoinStats>('/public/v1/coins/zion/stats'),
    fetchJson<RawPplns>('/public/v1/pplns?limit=1'),
  ]);

  const stats: PoolNetworkStats | null = rawStats?.ok
    ? {
        hashrateLive: rawStats.hashrate?.live ?? 0,
        hashrate1h: rawStats.hashrate?.['1h'] ?? 0,
        activeMiners: rawStats.active_miners ?? 0,
        minersOnline: rawStats.miners_online ?? 0,
        sharesAccepted: rawStats.shares?.accepted ?? 0,
        sharesRejected: rawStats.shares?.rejected ?? 0,
        servedDifficulty: rawStats.served_difficulty ?? 0,
        payouts24hFlowers:
          rawStats.payouts_24h === undefined || rawStats.payouts_24h === null
            ? null
            : String(rawStats.payouts_24h),
        blocksFound: rawStats.blocks?.found ?? 0,
        blocksConfirmed: rawStats.blocks?.confirmed ?? 0,
        blocksPending: rawStats.blocks?.pending ?? 0,
        blocksOrphaned: rawStats.blocks?.orphaned ?? 0,
        luck100: rawStats.blocks?.luck_100 ?? null,
        luck500: rawStats.blocks?.luck_500 ?? null,
        windowUsed: rawStats.window_weight ?? null,
        windowSize: null,
      }
    : null;

  const fee = rawPplns?.fee_split_pct;
  const pplns = rawPplns?.ok
    ? {
        feeSplit: fee
          ? {
              miner: fee.miner ?? 0,
              pool: fee.pool ?? 0,
              humanitarian: fee.humanitarian ?? 0,
              issobella: fee.issobella ?? 0,
            }
          : null,
        minersInWindow: rawPplns.miners_in_window ?? null,
        minersWithUnpaid: rawPplns.miners_with_unpaid ?? null,
        payoutRounds: rawPplns.payout_rounds ?? null,
        topMinerSharePct: rawPplns.top_miner_share_pct ?? null,
      }
    : null;

  return { stats, pplns, ok: Boolean(stats || pplns), at: Date.now() };
}

export interface MinerPayout {
  height?: number | null;
  amountFlowers?: string | number | null;
  amountZion?: number | null;
  ts?: number | string | null;
  txid?: string | null;
  status?: string | null;
}

export interface MinerPoolInfo {
  address: string;
  unpaidFlowers: string | null;
  unpaidZion: number | null;
  estDailyFlowers: string | null;
  sharesAccepted: number | null;
  sharesRejected: number | null;
  workers: number | null;
  payouts: MinerPayout[];
  ok: boolean;
  error?: string;
}

/**
 * Zůstatek + payouty jednoho payouty na poolu.
 * Pool API chce **coin i adresu**: `/public/v1/miner/zion/<wallet>`.
 * Bez segmentu coinu vrátí `/public/v1/miner/<wallet>` „echo“ objekt
 * (`coin` = adresa, `unpaid: "0"`, `active: false`) — UI pak ukazovalo nulu
 * i aktivnímu minerovi (bug 2026-11-24, nahlášeno z běžícího 3.3 klienta).
 * `/public/v1/miner/zion/<addr>/payouts` = historie výplat.
 */
export async function fetchMinerPoolInfo(address: string): Promise<MinerPoolInfo> {
  const addr = encodeURIComponent(address.trim());
  const [summary, payouts] = await Promise.all([
    fetchJson<Record<string, unknown>>(`/public/v1/miner/zion/${addr}`),
    fetchJson<{ payouts?: unknown[] } | unknown[]>(`/public/v1/miner/zion/${addr}/payouts?limit=20`),
  ]);

  const s = (summary ?? {}) as Record<string, unknown>;
  const pick = (...keys: string[]): unknown => {
    for (const k of keys) if (s[k] !== undefined && s[k] !== null) return s[k];
    return undefined;
  };
  const num = (v: unknown): number | null => {
    const n = Number(v);
    return Number.isFinite(n) ? n : null;
  };
  const unpaid = pick('unpaid', 'unpaid_flowers', 'unpaid_amount', 'balance_flowers');
  const estDaily = pick('est_daily', 'est_daily_flowers', 'estimated_daily');
  // Pool posílá částky jako string v `unpaid_unit`; pro ZION je to `flowers`
  // (1 ZION = 1e6). `native` znamená, že číslo už je v jednotkách coinu.
  const unit = String(pick('unpaid_unit') ?? 'flowers');
  const toZion = (value: unknown): number | null => {
    const n = num(value);
    if (n === null) return null;
    return unit === 'native' ? n : n / 1_000_000;
  };
  // `shares` je v odpovědi vnořené (starší testy počítaly s plochým tvarem).
  const shares = (s.shares ?? {}) as Record<string, unknown>;
  const workersRaw = pick('worker_count');
  const workers = num(workersRaw) ?? (Array.isArray(s.workers) ? s.workers.length : null);

  // Pool posílá payouty jako `amount_flowers` (string) — dopočítej ZION tam,
  // kde chybí `amount_zion`, ať UI nemusí mít vlastní převod.
  const mapPayout = (p: Record<string, unknown>): MinerPayout => {
    const flowers = (p.amount_flowers ?? p.amount ?? p.flowers ?? null) as string | number | null;
    const explicit = num(p.amount_zion ?? p.zion);
    const fromFlowers = flowers != null && Number.isFinite(Number(flowers)) ? Number(flowers) / 1_000_000 : null;
    return {
      height: num(p.height ?? p.block_height),
      amountFlowers: flowers,
      amountZion: explicit ?? fromFlowers,
      ts: (p.ts ?? p.time ?? p.created_at ?? null) as string | number | null,
      txid: (p.txid ?? p.tx_id ?? p.tx_hash ?? p.hash ?? null) as string | null,
      status: (p.status ?? null) as string | null,
    };
  };
  const rawPayouts = Array.isArray(payouts)
    ? (payouts as Record<string, unknown>[])
    : Array.isArray((payouts as { payouts?: unknown[] } | null)?.payouts)
      ? ((payouts as { payouts: Record<string, unknown>[] }).payouts)
      : [];
  const payoutList: MinerPayout[] = rawPayouts.map(mapPayout);

  const ok = summary !== null || payoutList.length > 0;
  return {
    address,
    unpaidFlowers: unpaid === undefined ? null : String(unpaid),
    unpaidZion: toZion(unpaid),
    estDailyFlowers: estDaily === undefined ? null : String(estDaily),
    // Ploché `shares_accepted` je starší tvar; produkce posílá `shares.accepted`.
    sharesAccepted: num(pick('shares_accepted') ?? shares.accepted ?? pick('accepted')),
    sharesRejected: num(pick('shares_rejected') ?? shares.rejected ?? pick('rejected')),
    workers,
    payouts: payoutList,
    ok,
    error: ok ? undefined : 'pool API neodpovědělo',
  };
}
