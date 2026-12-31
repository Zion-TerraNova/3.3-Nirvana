/**
 * `SecretBox` — čím se v `WalletManager` chrání tajemství peněženky.
 *
 * Dva režimy, oba **fail-closed**:
 *
 *   - `PasswordSecretBox` (default) — AES-256-GCM + PBKDF2, heslo zná uživatel.
 *     Formát payloadu je shodný s 3.2, takže staré profily jdou otevřít.
 *   - `KeychainSecretBox` — tajemství šifruje OS keychain (`safeStorage`),
 *     heslo se nepoužívá. Tím jde `WalletManager` použít v Electron klientu,
 *     aniž by se změnil způsob, jakým jsou klíče chráněné dnes.
 *
 * Rozhraní je záměrně malé: `seal`/`open`/`stale`/`reseal`. Kdo přidá třetí
 * režim (např. HSM), implementuje tohle a manager se nemění.
 */

import { bytesToHex, hexToBytes } from "@noble/hashes/utils.js";

import {
  CURRENT_PBKDF2_ITERATIONS,
  LEGACY_PBKDF2_ITERATIONS,
  decrypt,
  encrypt,
  isEncryptedPayload,
} from "./wallet-crypto";

export interface SecretBox {
  /** `true` = tajemství chrání OS keychain, heslo není potřeba. */
  readonly passwordless: boolean;

  /** Zašifruje plaintext na řetězec, který se ukládá do záznamu peněženky. */
  seal(plaintext: string, password?: string): Promise<string>;

  /** Dešifruje uložený řetězec; špatné heslo/poškozený payload vyhodí chybu. */
  open(stored: string, password?: string): Promise<string>;

  /** `true` = uložené tajemství je slabší než současné parametry. */
  stale(stored: string): boolean;

  /** Přešifruje plaintext současnými parametry (po úspěšném `open`). */
  reseal(plaintext: string, password?: string): Promise<string>;
}

function requirePassword(password: string | undefined): string {
  if (!password) throw new Error("password_required");
  return password;
}

function parseStored(stored: string, label: string): unknown {
  try {
    return JSON.parse(stored);
  } catch {
    throw new Error(`${label}_corrupt`);
  }
}

/** Heslo + PBKDF2 (default; shodné s 3.2). */
export class PasswordSecretBox implements SecretBox {
  readonly passwordless = false;

  async seal(plaintext: string, password?: string): Promise<string> {
    return JSON.stringify(await encrypt(plaintext, requirePassword(password)));
  }

  async open(stored: string, password?: string): Promise<string> {
    const payload = parseStored(stored, "secret");
    if (!isEncryptedPayload(payload)) throw new Error("secret_corrupt");
    return decrypt(payload, requirePassword(password));
  }

  stale(stored: string): boolean {
    // Poškozený payload není „stale“ — otevření pak selže s jasnou chybou.
    let payload: unknown;
    try {
      payload = JSON.parse(stored);
    } catch {
      return false;
    }
    if (!isEncryptedPayload(payload)) return false;
    return (payload.iterations ?? LEGACY_PBKDF2_ITERATIONS) < CURRENT_PBKDF2_ITERATIONS;
  }

  async reseal(plaintext: string, password?: string): Promise<string> {
    return this.seal(plaintext, password);
  }
}

/** `safeStorage`-kompatibilní funkce (injektované — žádný import Electronu). */
export interface KeychainCrypto {
  /** Electron `safeStorage.encryptString`. */
  encrypt(plaintext: string): Uint8Array | Promise<Uint8Array>;
  /** Electron `safeStorage.decryptString`. */
  decrypt(payload: Uint8Array): string | Promise<string>;
}

const KEYCHAIN_PREFIX = "kc1:";

/**
 * Tajemství šifruje OS keychain. Payload je `kc1:<hex>` — prefix odliší
 * záznam od heslem šifrovaného JSON payloadu, takže omylem smíchané profily
 * selžou nahlas místo tichého „špatné heslo“.
 */
export class KeychainSecretBox implements SecretBox {
  readonly passwordless = true;

  constructor(private readonly crypto: KeychainCrypto) {
    if (!crypto?.encrypt || !crypto?.decrypt) throw new Error("keychain_crypto_required");
  }

  async seal(plaintext: string, _password?: string): Promise<string> {
    const cipher = await this.crypto.encrypt(plaintext);
    const bytes = cipher instanceof Uint8Array ? cipher : new Uint8Array(cipher);
    if (bytes.length === 0) throw new Error("keychain_seal_failed");
    return KEYCHAIN_PREFIX + bytesToHex(bytes);
  }

  async open(stored: string, _password?: string): Promise<string> {
    if (!stored.startsWith(KEYCHAIN_PREFIX)) throw new Error("secret_not_keychain");
    const hex = stored.slice(KEYCHAIN_PREFIX.length);
    if (hex.length === 0 || hex.length % 2 !== 0 || !/^[0-9a-f]+$/i.test(hex)) {
      throw new Error("secret_corrupt");
    }
    return this.crypto.decrypt(hexToBytes(hex));
  }

  /** Keychain verzování řeší OS; z SDK není co upgradovat. */
  stale(): boolean {
    return false;
  }

  async reseal(plaintext: string, password?: string): Promise<string> {
    return this.seal(plaintext, password);
  }
}
