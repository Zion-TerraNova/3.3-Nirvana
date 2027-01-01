/**
 * electron-builder config — jedna konfigurace, dvě edice.
 *
 * Rozdíl je **jen** tady (CLIENTS.md §2): productName, appId, publish a
 * artefakty. Kdyby se edice rozešly v kódu, je to bug.
 *
 * Použití: `ZION_DESKTOP_EDITION=public electron-builder --config …`
 */

const edition = (process.env.ZION_DESKTOP_EDITION ?? 'vip').toLowerCase();
const isPublic = edition === 'public';

// `resources/` je arch-specific (nativní binárky) — balíček se musí stavět
// per arch, jinak x64 dmg nese arm64 binárky (broken na Intelu). Implicitní
// arch z configu; `ZION_MAC_ARCH=arm64|x64|arm64,x64` filtruje targety.
const macArchEnv = (process.env.ZION_MAC_ARCH ?? '')
  .split(',')
  .map((a) => a.trim())
  .filter((a) => a === 'arm64' || a === 'x64' || a === 'universal' || a === 'ia32');
const macArch = macArchEnv.length > 0 ? macArchEnv : ['arm64', 'x64'];

const productName = isPublic ? 'ZION Boost Miner' : 'ZION Desktop';
const appId = isPublic
  ? 'com.zionterranova.public-miner'
  : 'com.zionterranova.desktop';
const artifactBase = isPublic ? 'zion-boost-miner' : 'zion-desktop';

/** @type {import('electron-builder').Configuration} */
module.exports = {
  appId,
  productName,
  copyright: '© ZION TerraNova',
  // `release` je symlink na externí disk — `ZION_RELEASE_DIR` umožní build
  // do lokálního adresáře, když externí cíl není dostupný.
  directories: { output: process.env.ZION_RELEASE_DIR ?? 'release' },
  afterPack: './scripts/adhoc-sign.cjs',
  files: ['dist/**/*', 'package.json'],
  extraResources: [
    { from: 'resources/', to: '.', filter: ['**/*'] },
    { from: 'build/icon.png', to: 'icon.png' },
    { from: 'build/trayTemplate.png', to: 'trayTemplate.png' },
    { from: 'build/trayTemplate@2x.png', to: 'trayTemplate@2x.png' },
  ],
  // `name` řídí `app.getName()` a tím i userData (Keychain store, config).
  // Public a VIP musí mít **oddělená** data, i když jsou nainstalované obě.
  extraMetadata: {
    zionEdition: edition,
    name: isPublic ? 'zion-boost-miner' : 'zion-desktop',
  },
  publish: isPublic
    ? { provider: 'github', owner: 'Zion-TerraNova', repo: '3.3-Nirvana' }
    // electron-updater si vyžádá `<url>/latest-mac.yml`; server servíruje
    // manifesty pod /api/releases/ — proto URL míří tam, ne na root.
    : { provider: 'generic', url: 'https://updates.zionterranova.com/api/releases' },
  artifactName: `${artifactBase}-\${version}-\${os}-\${arch}.\${ext}`,
  mac: {
    target: [
      { target: 'dmg', arch: macArch },
      { target: 'zip', arch: macArch },
    ],
    category: 'public.app-category.utilities',
    icon: 'build/icon.icns',
    hardenedRuntime: true,
    gatekeeperAssess: false,
    entitlements: 'entitlements/entitlements.mac.plist',
    entitlementsInherit: 'entitlements/entitlements.mac.plist',
  },
  win: {
    target: [
      { target: 'nsis', arch: ['x64'] },
      { target: 'zip', arch: ['x64'] },
    ],
    icon: 'build/icon.ico',
  },
  linux: {
    target: [
      { target: 'AppImage', arch: ['x64'] },
      { target: 'deb', arch: ['x64'] },
    ],
    icon: 'build/icon.png',
    category: 'Utility',
    maintainer: 'ZION TerraNova <support@zionterranova.com>',
  },
  deb: {
    // The defaults of electron-builder plus what Electron itself links.
    depends: [
      'libgtk-3-0', 'libnotify4', 'libnss3', 'libxss1', 'libxtst6', 'xdg-utils',
      'libatspi2.0-0', 'libuuid1', 'libsecret-1-0', 'libgbm1', 'libasound2t64 | libasound2',
    ],
  },
  nsis: {
    oneClick: false,
    allowToChangeInstallationDirectory: true,
    perMachine: false,
    createDesktopShortcut: true,
    createStartMenuShortcut: true,
  },
};
