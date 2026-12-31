/**
 * Atomický zápis souboru (F1.2 vzor z 3.2): tmp → fsync → rename → fsync dir.
 *
 * Používá se pro konfiguraci, licenci a cache. Peněženka má vlastní cestu
 * (`wallet/vault.ts` → `writeFileAtomic` s právem 0600). Cíl: výpadek proudu
 * nesmí nechat soubor napůl zapsaný.
 */

import { closeSync, fsyncSync, mkdirSync, openSync, renameSync, writeSync } from 'node:fs';
import { dirname, join } from 'node:path';

export function writeFileAtomic(file: string, data: string, mode = 0o600): void {
  const dir = dirname(file);
  mkdirSync(dir, { recursive: true });
  const tmp = join(dir, `.${Date.now()}-${process.pid}-${Math.random().toString(16).slice(2)}.tmp`);
  const fd = openSync(tmp, 'w', mode);
  try {
    writeSync(fd, data);
    fsyncSync(fd);
  } finally {
    closeSync(fd);
  }
  renameSync(tmp, file);
  // fsync adresáře, aby rename přežil power-loss (POSIX; na Windows no-op).
  if (process.platform !== 'win32') {
    try {
      const dirFd = openSync(dir, 'r');
      try {
        fsyncSync(dirFd);
      } finally {
        closeSync(dirFd);
      }
    } catch {
      /* adresář nejde otevřít na fsync — není fatal */
    }
  }
}
