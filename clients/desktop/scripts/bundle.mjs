/**
 * bundle.mjs — sbalí klient do spustitelného `dist/` (F9b).
 *
 * Proč bundler a ne jen `tsc`: `@zion/sdk` je ESM balíček s TypeScript exporty
 * (`packages/sdk/src/*.ts`), který v CommonJS Electronu nejde `require`nout.
 * `tsc` navíc kvůli `paths` dopočítá `rootDir` do `3.3.0/` a vyrobí
 * `dist/clients/desktop/src/...` — entry `dist/main/index.js` pak neexistuje.
 *
 * Výstup:
 *   dist/main/index.cjs       (Electron main, CJS, `electron` external)
 *   dist/preload/index.cjs    (contextBridge, CJS, `electron` external)
 *   dist/renderer/app.js      (IIFE pro `<script>`)
 *   dist/renderer/index.html  (kopie)
 *
 * Edice: `ZION_DESKTOP_EDITION` (default `vip`) se zapeče jako
 * `__ZION_EDITION__` — Public a VIP se za běhu nemůžou plést.
 */

import { build } from 'esbuild';
import { copyFileSync, cpSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, '..');
const repoRoot = resolve(root, '..', '..');
const dist = join(root, 'dist');
const sdk = JSON.parse(readFileSync(join(repoRoot, 'packages/sdk/package.json'), 'utf8'));
// Desktop nepoužívá volitelné Ledger/Trezor adaptéry ze sdíleného SDK.
// Jejich importy nesmí zablokovat čistý build ani se přibalit do klienta.
const optionalSdkPeers = Object.keys(sdk.peerDependencies ?? {}).filter(
  (name) => sdk.peerDependenciesMeta?.[name]?.optional === true,
);

const edition = (process.env.ZION_DESKTOP_EDITION ?? 'vip').toLowerCase();
if (edition !== 'vip' && edition !== 'public') {
  console.error(`[bundle] neznámá edice "${edition}" (čekám vip|public)`);
  process.exit(1);
}

rmSync(dist, { recursive: true, force: true });

const shared = {
  bundle: true,
  sourcemap: true,
  logLevel: 'info',
  external: optionalSdkPeers,
  define: { __ZION_EDITION__: JSON.stringify(edition) },
  alias: {
    // Jediná implementace peněženky (CLIENTS.md §5) — žádná třetí kopie.
    '@zion/sdk': join(repoRoot, 'packages/sdk/src/index.ts'),
    '@zion/desktop-bridge': join(repoRoot, 'packages/protocol/src/desktop-bridge.ts'),
  },
  tsconfig: join(root, 'tsconfig.json'),
};

await build({
  ...shared,
  entryPoints: [join(root, 'src/main/index.ts')],
  outfile: join(dist, 'main/index.cjs'),
  platform: 'node',
  target: 'node20',
  format: 'cjs',
  external: ['electron', ...optionalSdkPeers],
});

await build({
  ...shared,
  entryPoints: [join(root, 'src/preload/index.ts')],
  outfile: join(dist, 'preload/index.cjs'),
  platform: 'node',
  target: 'node20',
  format: 'cjs',
  external: ['electron', ...optionalSdkPeers],
});

// Zúžený preload pro hlavní okno ZionEngine (`window.zionMiner`) — D-103.
await build({
  ...shared,
  entryPoints: [join(root, 'src/preload/engine-bridge.ts')],
  outfile: join(dist, 'preload/engine-bridge.cjs'),
  platform: 'node',
  target: 'node20',
  format: 'cjs',
  external: ['electron'],
});

await build({
  ...shared,
  entryPoints: [join(root, 'src/renderer/app.ts')],
  outfile: join(dist, 'renderer/app.js'),
  platform: 'browser',
  target: 'chrome120',
  format: 'iife',
});

mkdirSync(join(dist, 'renderer'), { recursive: true });
copyFileSync(join(root, 'src/renderer/index.html'), join(dist, 'renderer/index.html'));
copyFileSync(join(root, 'src/renderer/engine-offline.html'), join(dist, 'renderer/engine-offline.html'));
// Značka edice v artefaktu — `dist.mjs` ji ověří, aby se do balíčku Public
// nemohla omylem zapečetit VIP (stalo se při ručním volání electron-builderu).
writeFileSync(join(dist, 'edition.txt'), `${edition}\n`);
// Obrázky/assety rendereru (Engine B art, ikony) — kopírují se, ne bundlují.
try {
  cpSync(join(root, 'src/renderer/assets'), join(dist, 'renderer/assets'), { recursive: true });
} catch {
  /* assets jsou volitelné */
}

console.log(`[bundle] hotovo — edice=${edition} → ${dist}`);
