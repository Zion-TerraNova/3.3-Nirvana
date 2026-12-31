#!/usr/bin/env node
/**
 * install-srb.mjs — zkopíruje SRBMiner-MULTI do `resources/srbminer/`.
 *
 * Binárka (> 5 MB) nepatří do gitu. Skript ji vezme z lokálního zdroje
 * (starý 3.2 agent nebo rozbalený oficiální release) a **ověří SHA256**
 * proti `VERSION.txt`. Když hash nesedí, skončí chybou — klient pak sidecar
 * nespustí (což je správně: radši interní GPU stream než cizí binárka).
 *
 * Použití:
 *   node scripts/install-srb.mjs --src ~/apps/desktop-agent/resources/srbminer
 *   node scripts/install-srb.mjs --src /tmp/SRBMiner-Multi-3-7-6-Linux
 */

import { createHash } from "node:crypto";
import { copyFileSync, existsSync, mkdirSync, readFileSync, statSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, "..");
const destDir = join(root, "resources", "srbminer");

const args = process.argv.slice(2);
const opt = (name, fallback) => {
  const i = args.indexOf(name);
  return i >= 0 ? args[i + 1] : fallback;
};
const srcDir = resolve(String(opt("--src", join(process.env.HOME ?? "", "apps/desktop-agent/resources/srbminer"))));
const exe = process.platform === "win32" ? "SRBMiner-MULTI.exe" : "SRBMiner-MULTI";
const srcBin = join(srcDir, exe);
const srcVersion = join(srcDir, "VERSION.txt");

if (!existsSync(srcBin)) {
  console.error(`[srb] chybí binárka: ${srcBin}`);
  console.error("      stáhni oficiální SRBMiner-Multi a spusť znovu s --src <rozbalený adresář>");
  process.exit(1);
}

function sha256(file) {
  return createHash("sha256").update(readFileSync(file)).digest("hex");
}

let expected = null;
if (existsSync(srcVersion)) {
  const meta = readFileSync(srcVersion, "utf8");
  expected = meta.match(/Binary SHA256:\s*([0-9a-f]{64})/i)?.[1]?.toLowerCase() ?? null;
}
const actual = sha256(srcBin);
if (expected && actual !== expected) {
  console.error(`[srb] SHA256 mismatch: expected ${expected}, got ${actual}`);
  process.exit(1);
}

mkdirSync(destDir, { recursive: true });
copyFileSync(srcBin, join(destDir, exe));
if (existsSync(srcVersion)) copyFileSync(srcVersion, join(destDir, "VERSION.txt"));
for (const extra of ["ReadMe.txt", "LICENSE"]) {
  const p = join(srcDir, extra);
  if (existsSync(p)) copyFileSync(p, join(destDir, extra));
}

const sizeMb = (statSync(join(destDir, exe)).size / 1024 / 1024).toFixed(1);
console.log(`[srb] OK → ${join(destDir, exe)} (${sizeMb} MB, sha256 ${actual.slice(0, 12)}…)`);
if (!expected) console.log("[srb] VERSION.txt bez SHA256 — klient nebude mít co ověřit");
