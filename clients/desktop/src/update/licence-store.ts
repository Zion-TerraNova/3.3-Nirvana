/**
 * Licence store (F9e / D-019).
 *
 * Dvě věci se ukládají:
 *  - **klíč** — přes OS keychain (`safeStorage`), nikdy plaintext na disku;
 *  - **`validatedAt`** — obyčejný JSON (atomic), aby offline grace 30 dní
 *    přežil restart (skeleton to měl jen v paměti → licence „zmizela“).
 *
 * `FileLicenceStore` je bez Electronu: šifrování je injektované, takže se dá
 * testovat bez keychainu.
 */

import { existsSync, readFileSync, rmSync } from 'node:fs';
import { writeFileAtomic } from '../shared/atomic';

export const LICENCE_GRACE_MS = 30 * 24 * 60 * 60 * 1000;

export interface LicenceState {
  key: string | null;
  validatedAt: number | null;
  valid: boolean;
}

export const EMPTY_LICENCE: LicenceState = { key: null, validatedAt: null, valid: false };

/** Šifrování klíče (main dodá `safeStorage`; testy identitu). */
export interface SecretCodec {
  encrypt(plain: string): string;
  decrypt(cipher: string): string;
}

interface StoredShape {
  version: 1;
  /** base64 ciphertext klíče, nebo null. */
  keyEnc: string | null;
  validatedAt: number | null;
  valid: boolean;
}

export class FileLicenceStore {
  constructor(
    private readonly file: string,
    private readonly codec: SecretCodec | null,
  ) {}

  load(): LicenceState {
    if (!existsSync(this.file)) return { ...EMPTY_LICENCE };
    let stored: StoredShape;
    try {
      stored = JSON.parse(readFileSync(this.file, 'utf8')) as StoredShape;
    } catch {
      return { ...EMPTY_LICENCE };
    }
    let key: string | null = null;
    if (stored.keyEnc && this.codec) {
      try {
        key = this.codec.decrypt(stored.keyEnc);
      } catch {
        key = null;
      }
    }
    return {
      key,
      validatedAt: stored.validatedAt ?? null,
      valid: Boolean(stored.valid && key),
    };
  }

  save(state: LicenceState): void {
    const keyEnc = state.key && this.codec ? this.codec.encrypt(state.key) : null;
    const stored: StoredShape = {
      version: 1,
      keyEnc,
      validatedAt: state.validatedAt,
      valid: state.valid,
    };
    writeFileAtomic(this.file, JSON.stringify(stored, null, 2));
  }

  clear(): void {
    try {
      rmSync(this.file, { force: true });
    } catch {
      /* už neexistuje */
    }
  }
}

/** Je licence v grace okně (30 dní od posledního úspěšného ověření)? */
export function inLicenceGrace(state: LicenceState, now = Date.now()): boolean {
  if (!state.key || !state.valid || state.validatedAt === null) return false;
  return now - state.validatedAt <= LICENCE_GRACE_MS;
}

/** Kdy grace vyprší (ms) — `null`, když licence nikdy nebyla validní. */
export function graceEndsAt(state: LicenceState): number | null {
  if (!state.key || !state.valid || state.validatedAt === null) return null;
  return state.validatedAt + LICENCE_GRACE_MS;
}

/** Normalizace vstupu od uživatele (`zion-vip-abcd-…` → `ZIONVIPABCD…`). */
export function normalizeLicenceKey(input: string): string {
  return input.trim().toUpperCase().replace(/[\s-]/g, '');
}

/** Rychlá kontrola tvaru (stejná jako server, `looksLikeKey`). */
export function looksLikeLicenceKey(input: string): boolean {
  const n = normalizeLicenceKey(input);
  return /^ZIONVIP[0-9A-Z]{16}$/.test(n);
}

/** Maskovaný klíč pro UI (`ZION-VIP-****-****-****-ABCD`). */
export function maskLicenceKey(key: string | null): string {
  if (!key) return '—';
  const n = normalizeLicenceKey(key);
  if (!n.startsWith('ZIONVIP') || n.length < 8) return '****';
  return `ZION-VIP-****-****-****-${n.slice(-4)}`;
}
