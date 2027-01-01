/**
 * electron-builder `afterPack`: seal the macOS app with a local signature.
 *
 * Without an Apple certificate electron-builder skips signing and leaves the
 * signature of the bare Electron app. It no longer matches the files, and macOS
 * refuses to open a downloaded copy as "damaged", with no way around it. With a
 * valid local signature it only says the developer is not verified, which the
 * user can allow. A real certificate, when there is one, replaces this signature.
 */
const { execFileSync } = require('node:child_process');
const { join } = require('node:path');

module.exports = async function adhocSign({ electronPlatformName, appOutDir, packager }) {
  if (electronPlatformName !== 'darwin' || process.platform !== 'darwin') return;
  const app = join(appOutDir, `${packager.appInfo.productFilename}.app`);
  execFileSync('codesign', ['--force', '--deep', '--sign', '-', app], { stdio: 'inherit' });
};
