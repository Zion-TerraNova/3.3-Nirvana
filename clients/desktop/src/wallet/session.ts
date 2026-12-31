/**
 * Uložení ZIS session tokenu (F9d).
 *
 * Token jde do **OS keychainu** (`safeStorage`) — stejně jako seed peněženky.
 * V rendereru se nikdy neobjeví; main proces ho čte jen při volání ZIS.
 *
 * Kontrakt s `services/identity`: session cookie `zion_session` se posílá
 * jako `Cookie: zion_session=<token>` (ZIS to umí přijmout i z hlavičky —
 * viz `apps/portal/src/lib/session.ts`).
 */

import { safeStorage } from 'electron';
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

interface SessionFile {
  version: 1;
  /** Šifrovaný blob (base64) — raw token nikdy na disku. */
  tokenEnc?: string;
  /** Kdy token vznikl (ms) — pro UI, ne pro auth. */
  createdAt?: number;
}

export class ZisSessionStore {
  private readonly file: string;

  constructor(userDataDir: string) {
    this.file = join(userDataDir, 'zis-session.enc.json');
  }

  /** Uloží token (šifrovaně). Prázdný token = smazání session. */
  save(token: string | null): void {
    if (!token) {
      this.clear();
      return;
    }
    if (!safeStorage.isEncryptionAvailable()) {
      throw new Error('OS keychain unavailable — session token se neukládá v plaintextu');
    }
    const tokenEnc = safeStorage.encryptString(token).toString('base64');
    this.write({ version: 1, tokenEnc, createdAt: Date.now() });
  }

  /** Vrátí token, nebo null (žádná session). */
  read(): string | null {
    const data = this.read_();
    if (!data.tokenEnc) return null;
    try {
      return safeStorage.decryptString(Buffer.from(data.tokenEnc, 'base64'));
    } catch {
      return null;
    }
  }

  clear(): void {
    this.write({ version: 1 });
  }

  /** Existuje session (bez čtení tokenu). */
  has(): boolean {
    return Boolean(this.read_().tokenEnc);
  }

  private read_(): SessionFile {
    if (!existsSync(this.file)) return { version: 1 };
    try {
      return JSON.parse(readFileSync(this.file, 'utf8')) as SessionFile;
    } catch {
      return { version: 1 };
    }
  }

  private write(data: SessionFile): void {
    mkdirSync(join(this.file, '..'), { recursive: true });
    writeFileSync(this.file, JSON.stringify(data, null, 2), { mode: 0o600 });
  }
}

/** Hlavička pro volání ZIS se sessioní. */
export function sessionCookieHeader(token: string, cookieName = 'zion_session'): string {
  return `${cookieName}=${token}`;
}
