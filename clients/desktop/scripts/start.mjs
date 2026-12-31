/**
 * start.mjs — dev start jedné edice (cross-platform).
 *
 *   node scripts/start.mjs public
 *
 * Sbalí klient s `ZION_DESKTOP_EDITION` a spustí Electron. Build config
 * (productName/appId) se v dev režimu nepoužívá — okno si bere jméno z edice
 * v `contract.ts`, takže se nic nerozejde.
 */

import { spawnSync } from 'node:child_process';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, '..');
const edition = (process.argv[2] ?? process.env.ZION_DESKTOP_EDITION ?? 'vip').toLowerCase();
if (edition !== 'vip' && edition !== 'public') {
  console.error(`[start] neznámá edice "${edition}" (čekám vip|public)`);
  process.exit(1);
}
const env = { ...process.env, ZION_DESKTOP_EDITION: edition };

const bundle = spawnSync(process.execPath, [join(here, 'bundle.mjs')], {
  cwd: root,
  stdio: 'inherit',
  env,
});
if (bundle.status !== 0) process.exit(bundle.status ?? 1);

const electron = spawnSync(
  process.platform === 'win32' ? 'npx.cmd' : 'npx',
  ['electron', '.'],
  { cwd: root, stdio: 'inherit', env },
);
process.exit(electron.status ?? 0);
