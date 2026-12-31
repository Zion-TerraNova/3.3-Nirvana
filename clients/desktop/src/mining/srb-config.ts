/**
 * SRBMiner sidecar — konfigurace a plánování (F9c).
 *
 * Proč sidecar: AMD RDNA (RX 5600 XT, gfx1010) umí `quantus` přes SRBMiner
 * výrazně rychleji než interní OpenCL kernel zion-mineru (měřeno 3.2:
 * ~70–74 MH/s vs. jednotky MH/s). ZION + CPU stream zůstávají v zion-mineru,
 * QTU (a případně PRL) přebírá SRBMiner jako samostatný proces.
 *
 * Pravidla:
 *  - **jeden proces na GPU** — víc karet v jednom procesu sdílí extranonce
 *    a pool odmítá shares jako `local_dedup`;
 *  - binárka je mimo git (`resources/srbminer/`), ověřuje se SHA256
 *    z `VERSION.txt`;
 *  - když sidecar není k dispozici, plán je prázdný a volající nechá GPU
 *    stream na zion-mineru (žádné tiché vypnutí těžby);
 *  - modul je čistý (bez Electronu, bez procesů), takže jde testovat.
 */

export type SrbCoin = "QTU" | "PRL";
export type SrbStreamId = "gpu" | "gpu2";

/**
 * API porty SRB sidecaru. **Nesmí kolidovat** s `MINER_API_PORT` (21550),
 * který používá zion-miner pro vlastní JSON API.
 */
export const SRB_API_PORT_BASE = 21650;
export const SRB_API_PORT_BASE_GPU2 = 21660;

/**
 * Suffix pro Public „Boost Miner“ revenue streamy — bez teček i bez `=`.
 * Pool (`pool.rs` `REVENUE_BOOST_WORKER_TAG`) podle něj pozná, že jde o boost
 * pro ZION revenue/likviditu (forward na upstream do revenue peněženek, bez
 * interní PPLNS `unpaid_native` pohledávky).
 */
export const REVENUE_BOOST_WORKER_SUFFIX = "-zion-boost-revenue";

/**
 * Výchozí payout adresy pro externí coiny (stejné jako 3.2 agent).
 * Nejsou to ZION adresy — QTU má `qz…`, PRL `prl1…`.
 */
export const SRB_DEFAULT_QTU_WALLET = "qzjoHwaJ2GfiRSHyYkYcpoJFbHct9pb9EAbs7sE51Uhj8r2zb";
export const SRB_DEFAULT_PRL_WALLET =
  "prl1pwqx7esdehf58j4yqq68q0kts3zy5j2cf8c9gnn9tc3qaj6ptaq6qy35v6h+58CRHqNYCGcDZLUga3YB3NRJwH6Hri7d778aVo5DVifWNusb4Lnc2E7";

/** Vypadá adresa jako správný coin? (QTU `qz…`, PRL `prl1…`.) */
function walletMatchesCoin(coin: SrbCoin, wallet: string): boolean {
  if (!wallet) return false;
  if (coin === "PRL") return /^prl1[0-9a-z]+/i.test(wallet);
  return /^qz[0-9a-z]+/i.test(wallet) || /^0x[0-9a-f]{40}$/i.test(wallet);
}

/** Coin → SRBMiner algoritmus. Neznámý coin = null (sidecar ho neumí). */
export function canonicalSrbCoin(raw: string | null | undefined): SrbCoin | null {
  const coin = String(raw ?? "").trim().toUpperCase();
  if (coin === "QTU" || coin === "QTC" || coin === "QUANTUS") return "QTU";
  if (coin === "PRL" || coin === "PEARL" || coin === "PEARLHASH") return "PRL";
  return null;
}

export function srbAlgoForCoin(raw: string | null | undefined): "quantus" | "pearlhash" | null {
  const coin = canonicalSrbCoin(raw);
  if (coin === "QTU") return "quantus";
  if (coin === "PRL") return "pearlhash";
  return null;
}

/** `"0,1"` / `["0","1"]` / `"auto"` → numerické id nebo null (= auto). */
export function parseSrbGpuIds(raw: string | string[] | null | undefined): string[] | null {
  if (raw == null) return null;
  const parts = Array.isArray(raw) ? raw : String(raw).split(/[,\s]+/);
  const ids = parts.map((s) => s.trim()).filter((s) => /^\d+$/.test(s));
  return ids.length > 0 ? ids : null;
}

/** Worker musí projít stratum loginem — žádné `@g=…`, mezery ani diakritika. */
export function sanitizeSrbWorker(raw: string | null | undefined): string {
  const base = String(raw ?? "").split("@")[0].trim();
  const safe = base.replace(/[^A-Za-z0-9._-]/g, "");
  return safe || "desktop";
}

/** SRBMiner vyžaduje explicitní scheme; holé `host:port` neumí připojit. */
export function normalizeSrbPool(pool: string | null | undefined): string | null {
  const raw = String(pool ?? "").trim();
  if (!raw) return null;
  return /^[a-z][a-z0-9+.-]*:\/\//i.test(raw) ? raw : `stratum+tcp://${raw}`;
}

export interface SrbConfig {
  /** `false` = nikdy nespouštět sidecar (i když je binárka přítomná). */
  enabled?: boolean;
  /** `auto` = SRB, když je binárka; `internal` = vždy zion-miner GPU stream. */
  engine?: "auto" | "internal" | "srbminer";
  /** GPU id pro QTU (stream 2). `null`/prázdné = auto (všechny povolené). */
  gpuIds?: string[] | string | null;
  /** GPU id pro druhý stream (stream 4); prázdné = zdědí `gpuIds`. */
  gpuIds2?: string[] | string | null;
  /** Vlastní pool pro externí coin (jinak pool z configu). */
  pool?: string;
  /** Vlastní payout adresa pro externí coin. */
  wallet?: string;
  /** Volitelné argumenty (např. `--gpu-intensity 30 --no-watchdog`). */
  extraArgs?: string;
}

export interface SrbPlanInput {
  gpuCoin: string | null | undefined;
  gpu2Coin?: string | null | undefined;
  gpuEnabled: boolean;
  gpu2Enabled: boolean;
  /** Pool/worker z hlavního mining configu (fallback pro SRB). */
  poolAddr: string;
  walletAddress: string;
  workerName: string;
  config?: SrbConfig;
  /**
   * Public = zdarma „ZION Boost Miner“ — boost jede pro ZION revenue/likviditu
   * na kanonické revenue peněženky. VIP = placený klient — boost jede POUZE na
   * vlastní externí peněženku uživatele zadanou v `srb.wallet` (nikdy tichý
   * fallback na operátorskou wallet). Default `'public'` (kompatibilita testů).
   */
  edition?: "public" | "vip";
}

export interface SrbPlan {
  streamId: SrbStreamId;
  coin: SrbCoin;
  algo: "quantus" | "pearlhash";
  pool: string;
  wallet: string;
  /** True = Public revenue boost pro ZION revenue/likviditu (tag workeru). */
  revenueMode: boolean;
  /** `null` = auto (všechny karty, jeden proces). */
  gpuIds: string[] | null;
  apiPortBase: number;
  tag: string;
}

/**
 * Rozhodne, které streamy převezme SRBMiner.
 *
 * Když sidecar není povolený / chybí wallet / coin není podporovaný, vrací
 * prázdné pole — volající pak nesmí vypnout GPU stream v zion-mineru.
 */
export function planSrb(input: SrbPlanInput): SrbPlan[] {
  const cfg = input.config ?? {};
  if (cfg.enabled === false) return [];
  if (cfg.engine === "internal") return [];

  const plans: SrbPlan[] = [];
  const push = (streamId: SrbStreamId, coinRaw: string | null | undefined, enabled: boolean, rawGpuIds: unknown, portBase: number, tag: string): void => {
    if (!enabled) return;
    const coin = canonicalSrbCoin(coinRaw);
    const algo = srbAlgoForCoin(coin);
    if (!coin || !algo) return;
    // Stejný coin podruhé (QTC/QTU alias) = jen jeden sidecar.
    if (plans.some((p) => p.coin === coin)) return;
    const pool = normalizeSrbPool(cfg.pool || input.poolAddr);
    if (!pool) return;
    // Payout pro externí coin NIKDY neber z ZION adresy. Když uživatel
    // nezadal QTU/PRL adresu, použij kanonickou výchozí (3.2 chování).
    const configured = String(cfg.wallet || "").trim();
    const isVip = input.edition === "vip";
    // VIP: sidecar jen na vlastní platnou adresu daného coinu. Public: kanonická
    // revenue peněženka ZION (pokud uživatel neuvedl vlastní odpovídající coin wallet).
    if (isVip && !walletMatchesCoin(coin, configured)) return;
    // Bez jakékoli konfigurace (ani ZION payoutu) sidecar nespouštěj.
    if (!configured && !String(input.walletAddress || "").trim()) return;
    let wallet = walletMatchesCoin(coin, configured)
      ? configured
      : coin === "PRL"
        ? SRB_DEFAULT_PRL_WALLET
        : SRB_DEFAULT_QTU_WALLET;
    // `+merge` suffix je hint pro LuckyPool; náš pool ho odmítne.
    if (coin === "PRL" && wallet.includes("+")) {
      const poolHost = pool.replace(/^[a-z][a-z0-9+.-]*:\/\//i, "").split("/")[0];
      const ourHost = String(input.poolAddr).replace(/^[a-z][a-z0-9+.-]*:\/\//i, "").split("/")[0];
      if (poolHost === ourHost) wallet = wallet.split("+")[0];
    }
    plans.push({
      streamId,
      coin,
      algo,
      pool,
      wallet,
      revenueMode: !isVip,
      gpuIds: parseSrbGpuIds(rawGpuIds as string | string[] | null | undefined),
      apiPortBase: portBase,
      tag,
    });
  };

  push("gpu", input.gpuCoin, input.gpuEnabled, cfg.gpuIds, SRB_API_PORT_BASE, "");
  const gpu2Ids = cfg.gpuIds2 != null && String(cfg.gpuIds2).trim() !== "" ? cfg.gpuIds2 : cfg.gpuIds;
  push("gpu2", input.gpu2Coin, input.gpu2Enabled, gpu2Ids, SRB_API_PORT_BASE_GPU2, "s4");

  return plans;
}

export interface SrbLaunchSpec {
  plan: SrbPlan;
  gpuId: string | null;
  worker: string;
  apiPort: number;
  logPath: string;
}

/**
 * Jeden plán → jedna launch spec na kartu.
 *
 * Víc numerických id = samostatný proces a API port pro každou kartu
 * (21550, 21551, …). Auto/`null` = jeden proces bez `--gpu-id`.
 */
export function buildSrbLaunchSpecs(
  plan: SrbPlan,
  workerBase: string,
  logDir: string,
): SrbLaunchSpec[] {
  const workerName = (suffix: string): string => {
    if (plan.revenueMode) {
      // Revenue tag bez teček — `stratum_qtu` čte wallet za poslední tečkou
      // `login` a ta musí být tečka mezi peněženkou a workerem.
      const safeBase = sanitizeSrbWorker(workerBase).replace(/\./g, "_");
      const suffixClean = sanitizeSrbWorker(suffix).replace(/\./g, "_");
      const core = `${safeBase}${suffixClean ? `_${suffixClean}` : ""}`;
      return `${core.slice(0, 110)}${REVENUE_BOOST_WORKER_SUFFIX}`;
    }
    return sanitizeSrbWorker(`${workerBase}${suffix}`);
  };
  const prefix = plan.tag ? `srbminer-${plan.tag}` : "srbminer";
  if (plan.gpuIds && plan.gpuIds.length > 1) {
    return plan.gpuIds.map((gpuId, index) => ({
      plan,
      gpuId,
      worker: workerName(`${plan.tag ? `_${plan.tag}` : ""}_gpu${gpuId}`),
      apiPort: plan.apiPortBase + index,
      logPath: `${logDir}/${prefix}-gpu${gpuId}.log`,
    }));
  }
  const gpuId = plan.gpuIds?.[0] ?? null;
  return [
    {
      plan,
      gpuId,
      worker: workerName(plan.tag ? `_${plan.tag}` : ""),
      apiPort: plan.apiPortBase,
      logPath: `${logDir}/${gpuId != null ? `${prefix}-gpu${gpuId}.log` : `${prefix}.log`}`,
    },
  ];
}

/** Argumenty SRBMineru — deterministické pořadí (testy). */
export function buildSrbArgs(spec: SrbLaunchSpec, extraArgs?: string): string[] {
  const args = [
    "--algorithm", spec.plan.algo,
    "--pool", spec.plan.pool,
    "--wallet", spec.plan.wallet,
    "--worker", spec.worker,
    "--password", "x",
    "--disable-cpu",
    "--api-enable",
    "--api-port", String(spec.apiPort),
    "--api-rig-name", spec.worker,
    "--log-file", spec.logPath,
  ];
  if (spec.gpuId != null) args.push("--gpu-id", spec.gpuId);
  const extra = String(extraArgs ?? "").split(/\s+/).filter(Boolean);
  args.push(...extra);
  return args;
}

export function srbBinaryName(platform: NodeJS.Platform = process.platform): string {
  return platform === "win32" ? "SRBMiner-MULTI.exe" : "SRBMiner-MULTI";
}

/** Najde binárku: explicitní cesta → `resources/srbminer/` → `resources/`. */
export function resolveSrbBinary(params: {
  resourcesDir: string;
  configuredPath?: string | null;
  exists?: (p: string) => boolean;
  platform?: NodeJS.Platform;
}): { path: string | null; custom: boolean } {
  const exists = params.exists ?? (() => false);
  const name = srbBinaryName(params.platform);
  const candidates: { path: string; custom: boolean }[] = [];
  if (params.configuredPath) candidates.push({ path: params.configuredPath, custom: true });
  candidates.push({ path: `${params.resourcesDir}/srbminer/${name}`, custom: false });
  candidates.push({ path: `${params.resourcesDir}/${name}`, custom: false });
  for (const candidate of candidates) {
    if (exists(candidate.path)) return candidate;
  }
  return { path: null, custom: false };
}
