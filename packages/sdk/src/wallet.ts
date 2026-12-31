/**
 * ZION peněženka — BIP39 → Ed25519 → `zion1…` adresa.
 *
 * Algoritmus je **identický s L1** (`V31/L1/core/src/crypto.rs`):
 *   seed[0..32] = Ed25519 secret key
 *   sha256(publicKey) → ripemd160 → vlastní base32 → 35 znaků
 *   checksum = base32(sha256("zion1" + body)[0..2]) → 4 znaky
 *
 * Žádný React, žádný DOM, žádné síťové volání.
 */

import { ed25519 } from "@noble/curves/ed25519.js";
import { ripemd160 } from "@noble/hashes/legacy.js";
import { sha256 } from "@noble/hashes/sha2.js";
import { bytesToHex, hexToBytes, utf8ToBytes } from "@noble/hashes/utils.js";
import { generateMnemonic as bip39Generate, mnemonicToSeedSync, validateMnemonic } from "@scure/bip39";
import { wordlist } from "@scure/bip39/wordlists/english.js";

const ZION_BASE32_ALPHABET = "023456789acdefghjklmnpqrstuvwxyz";

export interface ZionWallet {
  mnemonic: string;
  address: string;
  publicKey: string;
  secretKey: string;
}

export type ZionKeyOnly = Omit<ZionWallet, "mnemonic">;

function zionBase32Encode(data: Uint8Array): string {
  let out = "";
  for (const byte of data) {
    out += ZION_BASE32_ALPHABET[byte % 32];
    out += ZION_BASE32_ALPHABET[Math.floor(byte / 32) % 32];
  }
  return out;
}

function computeAddressChecksum(body: string): string {
  const hash = sha256(utf8ToBytes("zion1" + body));
  return zionBase32Encode(hash.slice(0, 2));
}

/** Kontrola tvaru veřejného klíče: Ed25519 má vždy 32 bajtů (64 hex znaků). */
export function isValidEd25519PublicKeyHex(publicKey: unknown): publicKey is string {
  if (typeof publicKey !== "string") return false;
  const hex = publicKey.replace(/^0x/, "");
  return hex.length === 64 && /^[0-9a-f]+$/i.test(hex);
}

/** `zion1…` adresa z Ed25519 public key (32 B nebo hex). */
export function deriveZionAddress(publicKey: Uint8Array | string): string {
  const pk = typeof publicKey === "string" ? hexToBytes(publicKey.replace(/^0x/, "")) : publicKey;
  const hash = sha256(pk);
  const keyHash = ripemd160(hash);
  const body = zionBase32Encode(keyHash).slice(0, 35);
  return `zion1${body}${computeAddressChecksum(body)}`;
}

/** Kontrola tvaru i checksumu (node odmítne neplatnou adresu ve výstupu). */
export function isValidZionAddress(address: string): boolean {
  if (typeof address !== "string") return false;
  if (!address.startsWith("zion1") || address.length !== 44) return false;
  if (!/^[0-9a-z]+$/.test(address.slice(5))) return false;
  const body = address.slice(5, 40);
  return computeAddressChecksum(body) === address.slice(40, 44);
}

/** BIP39 generator — used by the offline migration seed factory (D-093/Q1-02). */
export function generateMnemonic(strength = 128): string {
  return bip39Generate(wordlist, strength);
}

/** Nová peněženka: 12 slov (128 bitů entropie). */
export function generateWallet(strength = 128): ZionWallet {
  return walletFromMnemonic(bip39Generate(wordlist, strength));
}

export function walletFromMnemonic(mnemonic: string): ZionWallet {
  const normalized = mnemonic.trim().replace(/\s+/g, " ");
  if (!validateMnemonic(normalized, wordlist)) throw new Error("invalid_mnemonic");

  // Prvních 32 bajtů BIP39 seedu = Ed25519 secret key (stejně jako L1).
  const secretKey = mnemonicToSeedSync(normalized).slice(0, 32);
  const publicKey = ed25519.getPublicKey(secretKey);

  return {
    mnemonic: normalized,
    address: deriveZionAddress(publicKey),
    publicKey: bytesToHex(publicKey),
    secretKey: bytesToHex(secretKey),
  };
}

/** Import jen ze secret key (bez mnemonicu) — pro papírové zálohy. */
export function walletFromSecretKey(secretKeyHex: string): ZionKeyOnly {
  const secretKey = hexToBytes(secretKeyHex.replace(/^0x/, ""));
  if (secretKey.length !== 32) throw new Error("secret_key_must_be_32_bytes");
  const publicKey = ed25519.getPublicKey(secretKey);

  return {
    address: deriveZionAddress(publicKey),
    publicKey: bytesToHex(publicKey),
    secretKey: bytesToHex(secretKey),
  };
}

/** Podpis 32bajtového hashe (transakce nebo zprávy) → 64 B. */
export function signBytes(message: Uint8Array, secretKeyHex: string): Uint8Array {
  const secretKey = hexToBytes(secretKeyHex.replace(/^0x/, ""));
  return ed25519.sign(message, secretKey);
}

export function verifyBytes(signature: Uint8Array, message: Uint8Array, publicKeyHex: string): boolean {
  try {
    return ed25519.verify(signature, message, hexToBytes(publicKeyHex.replace(/^0x/, "")));
  } catch {
    return false;
  }
}

export { bytesToHex, hexToBytes };
