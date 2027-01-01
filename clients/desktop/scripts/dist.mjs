/**
 * dist.mjs — build balíčku pro jednu edici (cross-platform, bez `cross-env`).
 *
 *   node scripts/dist.mjs public --mac
 *   node scripts/dist.mjs vip --win
 *
 * Dělá: bundle (esbuild) → electron-builder s edicí v env → kontrola, že
 * `release/` obsahuje artefakt a že `resources/` měl binárky.
 */

import { spawnSync } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, readdirSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, '..');

const args = process.argv.slice(2);
const edition = (args.shift() ?? 'vip').toLowerCase();
if (edition !== 'vip' && edition !== 'public') {
  console.error(`[dist] neznámá edice "${edition}" (čekám vip|public)`);
  process.exit(1);
}
const rest = args;
const env = { ...process.env, ZION_DESKTOP_EDITION: edition };

function run(cmd, cmdArgs) {
  const res = spawnSync(cmd, cmdArgs, { cwd: root, stdio: 'inherit', env, shell: false });
  if (res.status !== 0) process.exit(res.status ?? 1);
}

// Binárky nejsou v gitu (D-008) — build bez nich by „prošel“ a klient by
// při startu neměl co spustit.
const resources = join(root, 'resources');
const required = ['zion-miner', 'zion'];
const missing = required.filter((f) => !existsSync(join(resources, process.platform === 'win32' ? `${f}.exe` : f)));
if (missing.length > 0) {
  console.error(
    `[dist] chybí binárky v resources/: ${missing.join(', ')}\n` +
      '       spusť nejdřív `npm run resources -- --src ../../artifacts/release/<stamp>`',
  );
  process.exit(1);
}

if (!existsSync(join(root, 'build/icon.icns')) || !existsSync(join(root, 'build/icon.ico'))) {
  console.log('[dist] ikony chybí → generuji (scripts/make-icons.sh)');
  run('bash', [join(here, 'make-icons.sh')]);
}

run(process.execPath, [join(here, 'bundle.mjs')]);

// Pojistka: bundler zapíše `dist/edition.txt`; když se neshoduje s požadovanou
// edicí, balíček by obsahoval špatné UI (VIP v Public) — okamžitě stop.
const bundled = readFileSync(join(root, 'dist/edition.txt'), 'utf8').trim();
if (bundled !== edition) {
  console.error(`[dist] dist/edition.txt = "${bundled}", čekám "${edition}" — nepokračuji.`);
  process.exit(1);
}
// Lokální binárka builderu (npx by mohl stahovat jinou verzi).
// Na Windows nelze .cmd spustit přes spawnSync(..., { shell: false }) —
// Node vrátí EINVAL bez výstupu — proto voláme přímo JS CLI přes process.execPath.
const builder = join(root, 'node_modules', 'electron-builder', 'cli.js');
if (!existsSync(builder)) {
  console.error('[dist] chybí electron-builder v node_modules (npm install v clients/desktop)');
  process.exit(1);
}
run(process.execPath, [builder, '--config', 'electron-builder.config.cjs', ...rest]);

// `path.resolve` (ne `join`): ZION_RELEASE_DIR může být absolutní cesta —
// `join(root, '/home/…')` by ji přilepil za kořen a artefakty by „chyběly“.
const release = resolve(root, process.env.ZION_RELEASE_DIR ?? 'release');
const artifacts = existsSync(release)
  ? readdirSync(release).filter((f) => /\.(dmg|zip|exe|AppImage|deb)$/.test(f))
  : [];
console.log(`[dist] edice=${edition} artefakty: ${artifacts.join(', ') || '—'}`);
if (artifacts.length === 0) {
  console.error('[dist] žádný artefakt — build selhal?');
  process.exit(1);
}

// macOS refuses a downloaded app whose signature does not match its content, so
// check what users get: the app inside every zip and dmg.
if (process.platform === 'darwin') {
  for (const file of artifacts.filter((f) => /\.(zip|dmg)$/.test(f))) {
    const dir = mkdtempSync(join(tmpdir(), 'zion-dist-'));
    const dmg = file.endsWith('.dmg');
    if (dmg) run('hdiutil', ['attach', '-quiet', '-nobrowse', '-readonly', '-mountpoint', dir, join(release, file)]);
    else run('ditto', ['-x', '-k', join(release, file), dir]);
    const app = readdirSync(dir).find((f) => f.endsWith('.app'));
    const check = spawnSync('codesign', ['--verify', '--deep', '--strict', '--verbose=2', join(dir, app ?? 'missing.app')], {
      stdio: 'inherit',
    });
    if (dmg) run('hdiutil', ['detach', '-quiet', dir]);
    else rmSync(dir, { recursive: true, force: true });
    if (check.status !== 0) {
      console.error(`[dist] ${file}: the signature does not match, macOS would call the app damaged`);
      process.exit(1);
    }
    console.log(`[dist] ${file}: signature OK`);
  }
}
