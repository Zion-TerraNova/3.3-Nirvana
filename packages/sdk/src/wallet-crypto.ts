/**
 * Šifrování tajemství peněženky — AES-256-GCM + PBKDF2-SHA256.
 *
 * Port `3.2apps/zion-wallet-sdk/src/core/crypto.ts`. **Formát payloadu je
 * shodný**, takže profily uložené starým SDK jdou v 3.3 bez migrace otevřít
 * (`iterations` chybí = legacy 100 000 iterací).
 *
 * Bez Node-only API: WebCrypto (`globalThis.crypto.subtle`) je v Node 20+
 * i v prohlížeči, takže stejný kód běží v klientovi, na serveru i v testech.
 * Plaintext se nikdy neloguje — funkce pracují jen s řetězci, které jim předá
 * volající, a nikam je neukládají.
 */

import { bytesToHex, hexToBytes, utf8ToBytes } from "@noble/hashes/utils.js";

/** Iterace PBKDF2 ve starých (v1.0.0) payloadech bez `iterations`. */
export const LEGACY_PBKDF2_ITERATIONS = 100_000;

/** Současný počet iterací (OWASP 2023) — používá `encrypt`. */
export const CURRENT_PBKDF2_ITERATIONS = 600_000;

const PBKDF2_HASH = "SHA-256";
const AES_KEY_BITS = 256;
const SALT_BYTES = 16;
const IV_BYTES = 12;
const AUTH_TAG_BYTES = 16;

/** Šifrovaný payload ve tvaru starého SDK (hex stringy + volitelné iterace). */
export interface EncryptedPayload {
  ciphertext: string;
  salt: string;
  iv: string;
  authTag: string;
  /** Chybí = legacy 100 000 iterací. */
  iterations?: number;
}

export interface EncryptOptions {
  /** Override iterací — jen pro testy/fixture kompatibility, produkčně nechat default. */
  iterations?: number;
}

function webCrypto(): Crypto {
  const c = globalThis.crypto as Crypto | undefined;
  if (!c?.subtle) {
    throw new Error("webcrypto_unavailable");
  }
  return c;
}

/**
 * WebCrypto v TypeScriptu 5.9 vyžaduje `Uint8Array<ArrayBuffer>` (ne
 * `ArrayBufferLike`) — `@noble/hashes` vrací obecný `Uint8Array`. Kopie do
 * nového bufferu je nejmenší a nejbezpečnější most.
 */
type Bytes = Uint8Array<ArrayBuffer>;

function toBytes(value: string | Uint8Array): Bytes {
  const source = typeof value === "string" ? utf8ToBytes(value) : value;
  const copy = new Uint8Array(source.byteLength);
  copy.set(source);
  return copy;
}

function randomBytes(size: number): Bytes {
  const out = new Uint8Array(size);
  webCrypto().getRandomValues(out);
  return out;
}

async function deriveKey(password: string, salt: Bytes, iterations: number): Promise<Bytes> {
  const subtle = webCrypto().subtle;
  const keyMaterial = await subtle.importKey("raw", toBytes(password), "PBKDF2", false, ["deriveBits"]);
  const bits = await subtle.deriveBits(
    { name: "PBKDF2", salt, iterations, hash: PBKDF2_HASH },
    keyMaterial,
    AES_KEY_BITS,
  );
  return new Uint8Array(bits);
}

async function importAesKey(key: Bytes, usage: "encrypt" | "decrypt"): Promise<CryptoKey> {
  return webCrypto().subtle.importKey("raw", key, "AES-GCM", false, [usage]);
}

/**
 * Zašifruje řetězec (mnemonic / private key hex) na payload kompatibilní
 * se starým SDK. Náhodný salt i IV na každé volání.
 */
export async function encrypt(
  data: string,
  password: string,
  options: EncryptOptions = {},
): Promise<EncryptedPayload> {
  if (!password) throw new Error("password_required");
  const iterations = options.iterations ?? CURRENT_PBKDF2_ITERATIONS;
  const salt = randomBytes(SALT_BYTES);
  const iv = randomBytes(IV_BYTES);
  const key = await deriveKey(password, salt, iterations);
  const cryptoKey = await importAesKey(key, "encrypt");

  const sealed = new Uint8Array(
    await webCrypto().subtle.encrypt({ name: "AES-GCM", iv, tagLength: AUTH_TAG_BYTES * 8 }, cryptoKey, toBytes(data)),
  );
  const ciphertext = sealed.slice(0, sealed.length - AUTH_TAG_BYTES);
  const authTag = sealed.slice(sealed.length - AUTH_TAG_BYTES);

  return {
    ciphertext: bytesToHex(ciphertext),
    salt: bytesToHex(salt),
    iv: bytesToHex(iv),
    authTag: bytesToHex(authTag),
    iterations,
  };
}

/**
 * Dešifruje payload. Chybějící `iterations` znamená legacy 100 000 —
 * díky tomu se staré profily odemknou bez migrace.
 */
export async function decrypt(payload: EncryptedPayload, password: string): Promise<string> {
  if (!password) throw new Error("password_required");
  const salt = toBytes(hexToBytes(payload.salt));
  const iv = toBytes(hexToBytes(payload.iv));
  const ciphertext = hexToBytes(payload.ciphertext);
  const authTag = hexToBytes(payload.authTag);
  const iterations = payload.iterations ?? LEGACY_PBKDF2_ITERATIONS;

  const key = await deriveKey(password, salt, iterations);
  const cryptoKey = await importAesKey(key, "decrypt");

  const sealed = new Uint8Array(ciphertext.length + authTag.length);
  sealed.set(ciphertext, 0);
  sealed.set(authTag, ciphertext.length);

  const plain = await webCrypto().subtle.decrypt({ name: "AES-GCM", iv, tagLength: AUTH_TAG_BYTES * 8 }, cryptoKey, sealed);
  return new TextDecoder().decode(plain);
}

/**
 * Znovu zašifruje plaintext současným počtem iterací (upgrade legacy profilu
 * po úspěšném odemčení). Volá se **jen** po úspěšném `decrypt`.
 */
export async function upgradeEncryption(
  plaintext: string,
  password: string,
): Promise<EncryptedPayload> {
  return encrypt(plaintext, password);
}

/** Tvarová kontrola payloadu načteného z úložiště (nikdy nevěř JSON.parse). */
export function isEncryptedPayload(value: unknown): value is EncryptedPayload {
  if (typeof value !== "object" || value === null) return false;
  const candidate = value as Record<string, unknown>;
  const hex = (v: unknown): boolean => typeof v === "string" && v.length > 0 && /^[0-9a-f]+$/i.test(v);
  if (!hex(candidate.ciphertext) || !hex(candidate.salt) || !hex(candidate.iv) || !hex(candidate.authTag)) {
    return false;
  }
  if (candidate.iterations !== undefined) {
    const n = candidate.iterations;
    if (typeof n !== "number" || !Number.isInteger(n) || n < 1) return false;
  }
  return true;
}
