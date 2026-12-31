/**
 * Unified ZION / QZION secret wallet — accepts BOTH seed generations.
 *
 *   - 12-word BIP39 mnemonic / 32-byte hex secret → legacy Ed25519 `zion1…`
 *     (chainType `zion-l1`, raw Ed25519 challenge signature),
 *   - 24-word BIP39 mnemonic → QZION mainnet ML-DSA-65 hybrid `zpq1m65…`
 *     (chainType `zion-l1-pqc`, logical-AND hybrid challenge signature),
 *   - QZION secret JSON (`{scheme:65, network:"mainnet", …}`) for imports
 *     from legacy keystore/backup payloads.
 *
 * Browser-safe and zero-dependency on Node APIs. Never logs or serializes
 * secret material; callers wipe() when done.
 */

import { ed25519 } from "@noble/curves/ed25519.js";
import { bytesToHex, hexToBytes } from "@noble/hashes/utils.js";
import { validateMnemonic } from "@scure/bip39";
import { wordlist } from "@scure/bip39/wordlists/english.js";

export { bytesToHex, hexToBytes } from "@noble/hashes/utils.js";
export { ed25519 } from "@noble/curves/ed25519.js";

export {
  deriveHybridPqcKeypairFromMnemonic,
  derivePqcAddressForScheme,
  hybridPqcSign,
  isValidPqcAddress,
  type HybridPqcKeypair,
} from "./pqc";
import {
  deriveHybridPqcKeypairFromMnemonic,
  derivePqcAddressForScheme,
  hybridPqcSign,
  hybridPqcSignRaw,
  isValidPqcAddress,
  type HybridPqcKeypair,
} from "./pqc";
import { generateMnemonic, walletFromMnemonic, walletFromSecretKey } from "./wallet";

export type ZionWalletScheme = "legacy" | "qzion";
export type ZionWalletChainType = "zion-l1" | "zion-l1-pqc";

export interface ZionSecretWallet {
  scheme: ZionWalletScheme;
  chainType: ZionWalletChainType;
  address: string;
  publicKey: string;
  /** Legacy 32-byte hex secret or QZION secret JSON (no plaintext logging). */
  secretKey: string;
  mnemonic?: string;
  /** Sign arbitrary challenge/message bytes in the scheme's canonical format. */
  sign(message: Uint8Array): Uint8Array;
  /** Sign a raw 32-byte transaction signing hash (no auth domain digest). */
  signRaw(message: Uint8Array): Uint8Array;
  /** Best-effort zeroization of in-memory secret material. */
  wipe(): void;
}

const HEX64 = /^[0-9a-f]{64}$/;
const HEX3968 = /^[0-9a-f]{3968}$/;
const HEX8064 = /^[0-9a-f]{8064}$/;

function normalizeMnemonic(mnemonic: string): string {
  return mnemonic.trim().toLowerCase().replace(/\s+/g, " ");
}

function legacyFromMnemonic(mnemonic: string): ZionSecretWallet {
  const normalized = normalizeMnemonic(mnemonic);
  if (!validateMnemonic(normalized, wordlist)) throw new Error("invalid_mnemonic");
  if (normalized.split(" ").length !== 12) throw new Error("invalid_mnemonic");
  const w = walletFromMnemonic(normalized);
  const sk = hexToBytes(w.secretKey);
  return {
    scheme: "legacy",
    chainType: "zion-l1",
    address: w.address,
    publicKey: w.publicKey,
    secretKey: w.secretKey,
    mnemonic: normalized,
    sign(message: Uint8Array): Uint8Array {
      return ed25519.sign(message, sk);
    },
    signRaw(message: Uint8Array): Uint8Array {
      return ed25519.sign(message, sk);
    },
    wipe(): void {
      sk.fill(0);
    },
  };
}

function qzionWalletFromKeypair(
  keypair: HybridPqcKeypair,
  mnemonic?: string,
): ZionSecretWallet {
  if (keypair.scheme !== 65 || keypair.network !== "mainnet") {
    throw new Error("invalid_qzion_scheme_or_network");
  }
  const address = derivePqcAddressForScheme(keypair.publicKey, 65, "mainnet");
  if (!address.startsWith("zpq1m65") || !isValidPqcAddress(address, "mainnet")) {
    throw new Error("invalid_qzion_address");
  }
  if (keypair.address && keypair.address !== address) {
    throw new Error("qzion_address_mismatch");
  }
  const publicKey = bytesToHex(keypair.publicKey);
  const secretPayload = JSON.stringify({
    scheme: 65,
    network: "mainnet",
    address,
    publicKey,
    ed25519SecretKeyHex: bytesToHex(keypair.ed25519SecretKey),
    mlDsaSecretKeyHex: bytesToHex(keypair.mlDsaSecretKey),
  });
  let wiped = false;
  return {
    scheme: "qzion",
    chainType: "zion-l1-pqc",
    address,
    publicKey,
    secretKey: secretPayload,
    ...(mnemonic ? { mnemonic } : {}),
    sign(message: Uint8Array): Uint8Array {
      if (wiped) throw new Error("wallet_wiped");
      return hybridPqcSign(keypair, message);
    },
    signRaw(message: Uint8Array): Uint8Array {
      if (wiped) throw new Error("wallet_wiped");
      return hybridPqcSignRaw(keypair, message);
    },
    wipe(): void {
      if (wiped) return;
      wiped = true;
      keypair.ed25519SecretKey.fill(0);
      keypair.mlDsaSecretKey.fill(0);
    },
  };
}

function qzionFromMnemonic(mnemonic: string): ZionSecretWallet {
  const normalized = normalizeMnemonic(mnemonic);
  if (!validateMnemonic(normalized, wordlist)) throw new Error("invalid_mnemonic");
  if (normalized.split(" ").length !== 24) throw new Error("qzion_requires_24_words");
  const keypair = deriveHybridPqcKeypairFromMnemonic(normalized, 65, "mainnet");
  return qzionWalletFromKeypair(keypair, normalized);
}

function qzionFromSecretJson(raw: string): ZionSecretWallet {
  let parsed: Record<string, unknown>;
  try {
    parsed = JSON.parse(raw) as Record<string, unknown>;
  } catch {
    throw new Error("invalid_qzion_secret");
  }
  if (parsed.scheme !== 65 || parsed.network !== "mainnet") {
    throw new Error("invalid_qzion_scheme_or_network");
  }
  const address = String(parsed.address ?? "");
  const publicKey = String(parsed.publicKey ?? "").toLowerCase();
  const edHex = String(parsed.ed25519SecretKeyHex ?? "").toLowerCase();
  const mlHex = String(parsed.mlDsaSecretKeyHex ?? "").toLowerCase();
  if (!address.startsWith("zpq1m65") || !isValidPqcAddress(address, "mainnet")) {
    throw new Error("invalid_qzion_address");
  }
  if (!HEX3968.test(publicKey) || !HEX64.test(edHex) || !HEX8064.test(mlHex)) {
    throw new Error("invalid_qzion_secret");
  }
  const publicKeyBytes = hexToBytes(publicKey);
  const edSecret = hexToBytes(edHex);
  const mlSecret = hexToBytes(mlHex);
  // The first 32 bytes of the hybrid public key must belong to the Ed25519 seed.
  if (bytesToHex(ed25519.getPublicKey(edSecret)) !== bytesToHex(publicKeyBytes.slice(0, 32))) {
    edSecret.fill(0);
    mlSecret.fill(0);
    throw new Error("invalid_qzion_secret");
  }
  const derived = derivePqcAddressForScheme(publicKeyBytes, 65, "mainnet");
  if (derived !== address) {
    edSecret.fill(0);
    mlSecret.fill(0);
    throw new Error("invalid_qzion_address");
  }
  const keypair: HybridPqcKeypair = {
    scheme: 65,
    network: "mainnet",
    ed25519SecretKey: edSecret,
    mlDsaSecretKey: mlSecret,
    publicKey: publicKeyBytes,
    address,
  };
  return qzionWalletFromKeypair(keypair);
}

/**
 * Derive a wallet from any supported user secret:
 * 12 words → legacy `zion1…`, 24 words → QZION `zpq1m65…`,
 * 64-hex key → legacy, QZION secret JSON → QZION.
 */
export function walletFromSecretAuto(secret: string): ZionSecretWallet {
  const trimmed = secret.trim();
  if (!trimmed) throw new Error("invalid_mnemonic");
  if (trimmed.startsWith("{")) return qzionFromSecretJson(trimmed);

  const normalized = normalizeMnemonic(trimmed);
  const words = normalized.split(" ");
  if (words.length > 1) {
    if (!validateMnemonic(normalized, wordlist)) throw new Error("invalid_mnemonic");
    if (words.length === 24) return qzionFromMnemonic(normalized);
    if (words.length === 12) return legacyFromMnemonic(normalized);
    throw new Error("invalid_mnemonic");
  }

  const hex = trimmed.replace(/^0x/i, "");
  if (!HEX64.test(hex)) throw new Error("invalid_mnemonic");
  const w = walletFromSecretKey(hex);
  const sk = hexToBytes(w.secretKey);
  let wiped = false;
  return {
    scheme: "legacy",
    chainType: "zion-l1",
    address: w.address,
    publicKey: w.publicKey,
    secretKey: w.secretKey,
    sign(message: Uint8Array): Uint8Array {
      if (wiped) throw new Error("wallet_wiped");
      return ed25519.sign(message, sk);
    },
    signRaw(message: Uint8Array): Uint8Array {
      if (wiped) throw new Error("wallet_wiped");
      return ed25519.sign(message, sk);
    },
    wipe(): void {
      wiped = true;
      sk.fill(0);
    },
  };
}

/** Fresh 24-word QZION mainnet ML-DSA-65 wallet. */
export function generateQzionWallet(): ZionSecretWallet {
  // 256 bits entropy = 24 words; same generator as legacy wallet module.
  return qzionFromMnemonic(generateMnemonic(256));
}
