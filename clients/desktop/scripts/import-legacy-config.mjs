#!/usr/bin/env node
/**
 * import-legacy-config.mjs — migrace 3.2 `miner_config.json` do 3.3 klienta.
 *
 * Proč: starý desktop agent (3.2) ukládá plochý `miner_config.json`; nový
 * klient má `mining.json` (streamy, SRB sidecar) + `settings.json`. Skript
 * mapuje jen **veřejné** věci (pool, worker, payout adresa, streamy, SRB).
 * Peněženku ani privkey nepřevádí — starý vault je šifrovaný heslem, které
 * skript nezná. Pro těžbu stačí payout adresa (`--rig-mode`, výchozí).
 *
 * Použití:
 *   node scripts/import-legacy-config.mjs \
 *     --legacy ~/.config/zion-desktop-agent/miner_config.json \
 *     --out    ~/.config/zion-desktop-agent-3.3
 *
 * Volitelné: --payout zion1…|zpq1m65… --worker jméno --srb-gpu-ids 0 --no-rig-mode
 *            --force (přepíše existující mining.json)
 */

import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { cpus } from "node:os";
import { dirname, resolve } from "node:path";

const args = process.argv.slice(2);
const opt = (name, fallback) => {
  const i = args.indexOf(name);
  return i >= 0 ? args[i + 1] : fallback;
};
const flag = (name) => args.includes(name);

const legacyPath = resolve(String(opt("--legacy", "")));
const outDir = resolve(String(opt("--out", "")));
if (!legacyPath || !existsSync(legacyPath)) {
  console.error("[import] chybí --legacy <miner_config.json> (nebo soubor neexistuje)");
  process.exit(1);
}
if (!outDir) {
  console.error("[import] chybí --out <userDataDir>");
  process.exit(1);
}

const legacy = JSON.parse(readFileSync(legacyPath, "utf8"));

function poolAddr() {
  if (legacy.pool?.host) return `${legacy.pool.host}:${legacy.pool.port ?? 8444}`;
  if (typeof legacy.pool === "string") return legacy.pool;
  return "207.180.217.100:8444";
}

function parseIds(value) {
  const raw = Array.isArray(value) ? value : String(value ?? "").split(/[,\s]+/);
  const ids = raw.map((v) => String(v).trim()).filter((v) => /^\d+$/.test(v));
  return ids.length ? ids : null;
}

const payout = String(opt("--payout", legacy.wallet ?? "")).trim();
const payoutValid = /^zion1[0-9a-z]{20,}$/i.test(payout) || /^zpq1m65[0-9a-z]{59}$/.test(payout);
if (!payoutValid) {
  console.error(`[import] payout adresa není platná zion1 / zpq1m65 adresa: "${payout}"`);
  process.exit(1);
}

const gpuCoin = String(legacy.gpuCoin ?? "QTU").trim().toUpperCase();
const cpuCoinRaw = String(legacy.cpuCoin ?? "VRSC").trim().toUpperCase();
const cpuCoin = !cpuCoinRaw || cpuCoinRaw === "AUTO" ? "VRSC" : cpuCoinRaw;
const gpu2Coin = String(legacy.gpuCoin2 ?? "").trim().toUpperCase();

const streams = [{ id: "zion", coin: "ZION", enabled: true }];
const gpuEnabled = legacy.gpu !== false && legacy.stream2 !== false;
streams.push({ id: "gpu", coin: gpuCoin || "QTU", enabled: gpuEnabled });
const cpuEnabled = legacy.cpu !== false && legacy.stream3 !== false;
streams.push({ id: "cpu", coin: cpuCoin, enabled: cpuEnabled });
if (legacy.stream4 === true && gpu2Coin && gpu2Coin !== gpuCoin) {
  streams.push({ id: "gpu2", coin: gpu2Coin, enabled: true });
}

const srbGpuIds = parseIds(opt("--srb-gpu-ids", legacy.srbminerGpuId ?? ""));
const srbGpuIds2 = parseIds(legacy.srbminerGpuId2 ?? "");
const srbEnabled = legacy.qtcEngine !== "internal" && gpuEnabled;
// Když QTU jede přes SRB, ZION stream patří na CPU (jinak si obě těžby
// berou stejnou AMD kartu). Výchozí = logical-1, jako měl starý agent.
const threads = Math.max(
  1,
  Number(opt("--threads", Math.max(1, cpus().length - 1))) || 1,
);

const mining = {
  poolAddr: poolAddr(),
  walletAddress: payout,
  workerName: String(opt("--worker", legacy.worker ?? "desktop")).trim() || "desktop",
  threads,
  gpuBackend: ["auto", "metal", "opencl", "cuda", "cpu"].includes(String(legacy.extGpuBackend ?? legacy.gpuBackend ?? "auto"))
    ? String(legacy.extGpuBackend ?? legacy.gpuBackend ?? "auto")
    : "auto",
  gpuDevices: Array.isArray(legacy.gpuDevices) && legacy.gpuDevices.length > 0 ? legacy.gpuDevices : null,
  streams,
  autonomous: legacy.autonomous === true,
  gpuStrikes: {},
  gpuQuarantine: {},
  srb: {
    enabled: srbEnabled,
    engine: ["auto", "internal", "srbminer"].includes(String(legacy.qtcEngine ?? "auto"))
      ? String(legacy.qtcEngine ?? "auto")
      : "auto",
    gpuIds: srbGpuIds,
    gpuIds2: srbGpuIds2,
    pool: String(legacy.srbminerPool ?? "").trim(),
    wallet: String(legacy.srbminerWallet ?? "").trim(),
    extraArgs: String(legacy.srbminerExtraArgs ?? "").trim(),
  },
  zionGpuDutyPct: Number.isFinite(Number(legacy.gpuZionDutyPct))
    ? Math.min(100, Math.max(1, Math.floor(Number(legacy.gpuZionDutyPct))))
    : 100,
  rigMode: !flag("--no-rig-mode"),
};

const settings = {
  startMiningOnLaunch: legacy.autoStart === true,
  minimizeToTray: legacy.minimizeToTray !== false,
  updateChannel: "stable",
  notifications: true,
  language: "cs",
};

mkdirSync(outDir, { recursive: true });
const miningFile = resolve(outDir, "mining.json");
if (existsSync(miningFile) && !flag("--force")) {
  console.error(`[import] ${miningFile} už existuje — použij --force (nic jsem nepřepsal)`);
  process.exit(1);
}
writeFileSync(miningFile, `${JSON.stringify(mining, null, 2)}\n`, { mode: 0o600 });
writeFileSync(resolve(outDir, "settings.json"), `${JSON.stringify(settings, null, 2)}\n`, { mode: 0o600 });

const report = {
  source: legacyPath,
  outDir,
  payout,
  streams,
  srb: mining.srb,
  rigMode: mining.rigMode,
  walletNote:
    "Starý vault se nepřevádí (šifrovaný heslem). Těží se na payout adresu; pro odesílání použij import fráze/klíče v novém klientovi.",
  migratedAt: new Date().toISOString(),
};
writeFileSync(resolve(outDir, "migration-report.json"), `${JSON.stringify(report, null, 2)}\n`, { mode: 0o600 });

console.log(`[import] OK → ${outDir}`);
console.log(`  pool:    ${mining.poolAddr}`);
console.log(`  worker:  ${mining.workerName}`);
console.log(`  payout:  ${payout}`);
console.log(`  streams: ${streams.map((s) => `${s.coin}${s.enabled ? "" : " (off)"}`).join(" + ")}`);
console.log(`  SRB:     ${srbEnabled ? `on, gpu=${srbGpuIds ? srbGpuIds.join(",") : "auto"}, ${mining.srb.extraArgs || "bez extra args"}` : "off"}`);
console.log(`  rigMode: ${mining.rigMode ? "ano (jen payout adresa)" : "ne"}`);
