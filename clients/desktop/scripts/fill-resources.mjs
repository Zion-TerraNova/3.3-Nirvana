/**
 * fill-resources.mjs — plní `resources/` binárkami z V31 buildu.
 *
 * Pravidlo D-008/CLIENTS.md: binárky do gitu nepatří (> 5 MB). `resources/`
 * je v .gitignore; build skript je vyplní z release buildu:
 *
 *   zion-miner, zion, zion-node      (povinné)
 *   zion-universal-miner             (volitelné — 3.3 pipeline ho nestaví)
 *
 * Použití:
 *   node scripts/fill-resources.mjs                      # nejnovější artifacts/{release,desktop}/*
 *   node scripts/fill-resources.mjs --src <dir>
 *   node scripts/fill-resources.mjs --verify             # jen kontrola
 *
 * D1: když je u binárky BUILD-INFO.txt, ověří se, že `--version` nese stejný
 * build id (jinak by klient běžel jinou binárku, než tvrdí artefakt).
 */

import { copyFileSync, existsSync, mkdirSync, readFileSync, readdirSync, statSync } from 'node:fs';
import { execFileSync } from 'node:child_process';
import { join, resolve } from 'node:path';

// `derive_addr` = nativní QTC/PRL/BTC/EVM/SOL adresy z mnemonicu (viz wallet → Další sítě).
const BINS = ['zion-miner', 'zion', 'zion-node', 'derive_addr'];
const OPTIONAL = ['zion-universal-miner'];

const ext = process.platform === 'win32' ? '.exe' : '';
const args = process.argv.slice(2);
const verifyOnly = args.includes('--verify');
const srcIdx = args.indexOf('--src');
const root = resolve(process.cwd());

function newestArtifactDir() {
  const candidates = [];
  for (const base of ['artifacts/release', 'artifacts/desktop']) {
    const dir = join(root, '..', '..', base);
    if (!existsSync(dir)) continue;
    for (const entry of readdirSync(dir)) {
      const full = join(dir, entry);
      try {
        if (statSync(full).isDirectory()) candidates.push(full);
      } catch {
        /* přeskoč */
      }
    }
  }
  candidates.sort();
  return candidates.at(-1) ?? null;
}

const src = srcIdx >= 0 ? resolve(args[srcIdx + 1]) : newestArtifactDir();
const dest = join(root, 'resources');

if (!src || !existsSync(src)) {
  console.error(
    `[fill-resources] žádný zdroj (hledal jsem artifacts/release/* nebo artifacts/desktop/*).\n` +
      '  nejdřív: node scripts/ops/build-desktop-miner.mjs --edition vip (v rootu repa)',
  );
  process.exit(1);
}

function binPath(dir, name) {
  return join(dir, `${name}${ext}`);
}

function buildIdFromDir(dir) {
  const info = join(dir, 'BUILD-INFO.txt');
  if (!existsSync(info)) return null;
  const text = readFileSync(info, 'utf8');
  return text.match(/^build_id:\s*(\S+)/m)?.[1] ?? null;
}

function versionOf(file) {
  try {
    return execFileSync(file, ['--version'], { encoding: 'utf8', timeout: 15_000 }).trim();
  } catch {
    return null;
  }
}

const found = BINS.filter((b) => existsSync(binPath(src, b)));
const missing = BINS.filter((b) => !existsSync(binPath(src, b)));
const optionalFound = OPTIONAL.filter((b) => existsSync(binPath(src, b)));

if (verifyOnly) {
  // Bez `--src` verify kontroluje to, co je **nainstalované** v resources/
  // (to, co se zabalí), ne zdrojový artefakt.
  const dir = srcIdx >= 0 ? src : dest;
  const present = BINS.filter((b) => existsSync(binPath(dir, b)));
  const absent = BINS.filter((b) => !existsSync(binPath(dir, b)));
  console.log(`[fill-resources] verify: ${dir}`);
  for (const b of present) {
    console.log(`  ${b}: ${versionOf(binPath(dir, b)) ?? '—'}`);
  }
  if (absent.length > 0) console.log(`  chybí: ${absent.join(', ')}`);
  process.exit(absent.length === 0 ? 0 : 1);
}

if (missing.length === BINS.length) {
  console.error(`[fill-resources] žádná binárka v ${src}`);
  process.exit(1);
}

// Provenance gate: binárka a BUILD-INFO musí mluvit o stejném buildu.
const expectedId = buildIdFromDir(src);
if (expectedId) {
  for (const b of found) {
    const version = versionOf(binPath(src, b));
    if (!version || !version.includes(`build ${expectedId}`)) {
      console.error(
        `[fill-resources] PROVENANCE FAIL u ${b}: "${version}" neobsahuje "build ${expectedId}"`,
      );
      process.exit(1);
    }
  }
}

mkdirSync(dest, { recursive: true });
for (const bin of [...found, ...optionalFound]) {
  const target = binPath(dest, bin);
  copyFileSync(binPath(src, bin), target);
  const size = (statSync(target).size / 1024 / 1024).toFixed(1);
  console.log(`[fill-resources] ${bin} → resources/ (${size} MB)`);
}
console.log(
  `[fill-resources] hotovo (${found.length}/${BINS.length}); chybí: ${missing.join(', ') || '—'}` +
    (expectedId ? ` | build_id: ${expectedId}` : ''),
);
