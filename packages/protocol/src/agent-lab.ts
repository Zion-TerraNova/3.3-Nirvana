/**
 * ZION Agent Lab (D-109) — sdílený kontrakt mezi `services/agent-lab` a `apps/dex` `/lab`.
 *
 * Všechno je **nanečisto**: žádný typ tady nenese adresu, klíč ani objednávku.
 * Žádný React, DOM ani fetch.
 */

export const LAB_ASSETS = ["BTC", "ETH"] as const;
export type LabAsset = (typeof LAB_ASSETS)[number];

export const LAB_STRATEGY_TYPES = ["dca", "grid", "sma_cross", "rebalance"] as const;
export type LabStrategyType = (typeof LAB_STRATEGY_TYPES)[number];

export type LabStrategy =
  | { type: "dca"; asset: LabAsset; everyDays: number; amountUsd: number }
  | { type: "grid"; asset: LabAsset; lower: number; upper: number; levels: number; orderUsd: number }
  | { type: "sma_cross"; asset: LabAsset; fast: number; slow: number }
  /** Váhy v procentech; zbytek do 100 % zůstává v hotovosti. */
  | { type: "rebalance"; weights: Partial<Record<LabAsset, number>>; everyDays: number };

export interface LabRunSettings {
  /** Virtuální počáteční kapitál v USD. */
  capitalUsd: number;
  /** Poplatek a skluz v bazických bodech, účtované u každého obchodu. */
  feeBps: number;
  slippageBps: number;
}

export const LAB_DEFAULT_SETTINGS: LabRunSettings = { capitalUsd: 10_000, feeBps: 30, slippageBps: 10 };

export interface LabTrade {
  /** Začátek dne (unix s), na jehož otevírací ceně se obchod vyplnil. */
  t: number;
  asset: LabAsset;
  side: "buy" | "sell";
  /** Cena včetně skluzu. */
  price: number;
  qty: number;
  valueUsd: number;
  feeUsd: number;
}

export interface LabEquityPoint {
  t: number;
  /** Hodnota portfolia bota. */
  bot: number;
  /** Hodnota při prostém držení stejných aktiv. */
  hold: number;
}

export interface LabSummary {
  finalUsd: number;
  returnPct: number;
  maxDrawdownPct: number;
  holdFinalUsd: number;
  holdReturnPct: number;
  holdMaxDrawdownPct: number;
  trades: number;
  feesUsd: number;
  days: number;
  from: number | null;
  to: number | null;
}

export interface LabRunResult {
  summary: LabSummary;
  equity: LabEquityPoint[];
  /** Nejvýš posledních `LAB_MAX_TRADES_RETURNED` obchodů. */
  trades: LabTrade[];
}

export const LAB_MAX_TRADES_RETURNED = 200;
export const LAB_MAX_BOTS = 10;
export const LAB_NAME_MAX = 40;
/** Nejdelší popis strategie pro Hiran (D-110). */
export const LAB_ASSIST_TEXT_MAX = 300;

export interface LabBot {
  id: string;
  name: string;
  strategy: LabStrategy;
  settings: LabRunSettings;
  /** Unix s. Bot rozhoduje až ze svíček uzavřených po tomto okamžiku. */
  createdAt: number;
}

export interface LabBotListItem extends LabBot {
  summary: LabSummary;
}

export interface LabBotWithResult extends LabBot {
  result: LabRunResult;
}

export interface LabMarketCoverage {
  asset: LabAsset;
  candles: number;
  from: number | null;
  to: number | null;
  /** Poslední zavírací cena v USD (výchozí hodnoty formuláře). */
  last: number | null;
}

export interface LabMarkets {
  source: string;
  /** `true` = umělá data pro vývoj, ne trh. */
  synthetic: boolean;
  /** `true` = je nastavený Hiran (text → strategie, vysvětlení). */
  assistant: boolean;
  markets: LabMarketCoverage[];
}

export type LabParse<T> = { ok: true; value: T } | { ok: false; error: string };

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function isAsset(value: unknown): value is LabAsset {
  return (LAB_ASSETS as readonly unknown[]).includes(value);
}

function num(value: unknown, min: number, max: number, integer = false): number | null {
  if (typeof value !== "number" || !Number.isFinite(value)) return null;
  if (value < min || value > max) return null;
  if (integer && !Number.isInteger(value)) return null;
  return value;
}

function fail<T>(error: string): LabParse<T> {
  return { ok: false, error };
}

/** Jediná brána pro strategii zvenku. Neznámá pole se zahazují. */
export function parseLabStrategy(input: unknown): LabParse<LabStrategy> {
  if (!isRecord(input)) return fail("strategy");

  if (input.type === "rebalance") {
    const everyDays = num(input.everyDays, 1, 365, true);
    if (everyDays === null) return fail("everyDays");
    if (!isRecord(input.weights)) return fail("weights");
    const weights: Partial<Record<LabAsset, number>> = {};
    let total = 0;
    for (const [key, raw] of Object.entries(input.weights)) {
      const weight = num(raw, 0, 100);
      if (!isAsset(key) || weight === null) return fail("weights");
      if (weight > 0) {
        weights[key] = weight;
        total += weight;
      }
    }
    if (total <= 0 || total > 100) return fail("weights");
    return { ok: true, value: { type: "rebalance", weights, everyDays } };
  }

  const asset = input.asset;
  if (!isAsset(asset)) return fail("asset");

  if (input.type === "dca") {
    const everyDays = num(input.everyDays, 1, 365, true);
    if (everyDays === null) return fail("everyDays");
    const amountUsd = num(input.amountUsd, 1, 1_000_000);
    if (amountUsd === null) return fail("amountUsd");
    return { ok: true, value: { type: "dca", asset, everyDays, amountUsd } };
  }

  if (input.type === "grid") {
    const lower = num(input.lower, 0.01, 10_000_000);
    if (lower === null) return fail("lower");
    const upper = num(input.upper, 0.01, 10_000_000);
    if (upper === null || upper <= lower) return fail("upper");
    const levels = num(input.levels, 2, 50, true);
    if (levels === null) return fail("levels");
    const orderUsd = num(input.orderUsd, 1, 1_000_000);
    if (orderUsd === null) return fail("orderUsd");
    return { ok: true, value: { type: "grid", asset, lower, upper, levels, orderUsd } };
  }

  if (input.type === "sma_cross") {
    const fast = num(input.fast, 2, 100, true);
    if (fast === null) return fail("fast");
    const slow = num(input.slow, 3, 200, true);
    if (slow === null || slow <= fast) return fail("slow");
    return { ok: true, value: { type: "sma_cross", asset, fast, slow } };
  }

  return fail("type");
}

export function parseLabSettings(input: unknown): LabParse<LabRunSettings> {
  if (input === undefined || input === null) return { ok: true, value: { ...LAB_DEFAULT_SETTINGS } };
  if (!isRecord(input)) return fail("settings");
  const capitalUsd = num(input.capitalUsd ?? LAB_DEFAULT_SETTINGS.capitalUsd, 100, 10_000_000);
  if (capitalUsd === null) return fail("capitalUsd");
  const feeBps = num(input.feeBps ?? LAB_DEFAULT_SETTINGS.feeBps, 0, 500);
  if (feeBps === null) return fail("feeBps");
  const slippageBps = num(input.slippageBps ?? LAB_DEFAULT_SETTINGS.slippageBps, 0, 500);
  if (slippageBps === null) return fail("slippageBps");
  return { ok: true, value: { capitalUsd, feeBps, slippageBps } };
}

export function parseLabBotName(input: unknown): LabParse<string> {
  if (typeof input !== "string") return fail("name");
  const name = input
    // eslint-disable-next-line no-control-regex
    .replace(/[\u0000-\u001f\u007f<>]/g, "")
    .replace(/\s+/g, " ")
    .trim();
  if (name.length < 1 || name.length > LAB_NAME_MAX) return fail("name");
  return { ok: true, value: name };
}
