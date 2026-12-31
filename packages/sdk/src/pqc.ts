/**
 * ZION quantum-readiness — hybrid Ed25519 + ML-DSA-87 (experimental SDK layer).
 *
 * **Není součástí L1 konsensu.** Slouží k přípravě peněženek a testnetu:
 *   - deterministická derivace Ed25519 + ML-DSA-87 z jednoho BIP39 seedu,
 *   - nová adresa `zpq1…` jako commitment na hybridní veřejný klíč,
 *   - logical-AND hybridní podpis (musí projít obě složky),
 *   - doménová separace proti replayi classical-only / PQC-only podpisu.
 *
 * Formát je záměrně identický s `tools/quantum-readiness` (Rust PoC), aby
 * šly cross-verifikovat vektory mezi Rustem a TS.
 */

import { ed25519 } from "@noble/curves/ed25519.js";
import { blake3 } from "@noble/hashes/blake3.js";
import { sha256 } from "@noble/hashes/sha2.js";
import { bytesToHex, concatBytes, hexToBytes, utf8ToBytes } from "@noble/hashes/utils.js";
import { ml_dsa65, ml_dsa87 } from "@noble/post-quantum/ml-dsa.js";
import { mnemonicToSeedSync, validateMnemonic } from "@scure/bip39";
import { wordlist } from "@scure/bip39/wordlists/english.js";

export const PQC_HYBRID_SCHEME_ID = 0x01;
export const PQC_HYBRID_SCHEME_87 = 0x01;
export const PQC_HYBRID_SCHEME_65 = 0x02;
export const PQC_ADDRESS_PREFIX = "zpq1";
/** v2: `zpq1 + NET + SCH + BODY(52) + CHECKSUM(7)` = 66 znaků. */
export const PQC_ADDRESS_LEN = 66;
export const PQC_ADDRESS_V2_DOMAIN = utf8ToBytes("ZION_PQC_ADDRESS_V2\0");
export const MLDSA_CONTEXT = utf8ToBytes("ZION_L1_PQC_V1");

/** Hybrid scheme selector for the isolated SDK layer. */
export type PqcScheme = 65 | 87;

/** Network is part of the v2 address and its hash preimage (D-074). */
export type PqcNetwork = "mainnet" | "testnet" | "regtest";

const NETWORK_ID: Record<PqcNetwork, number> = { mainnet: 1, testnet: 2, regtest: 3 };
const NETWORK_CODE: Record<PqcNetwork, string> = { mainnet: "m", testnet: "t", regtest: "r" };
const CODE_TO_NETWORK: Record<string, PqcNetwork> = { m: "mainnet", t: "testnet", r: "regtest" };

const ZION_BASE32_ALPHABET = "023456789acdefghjklmnpqrstuvwxyz";
const ED25519_PK_LEN = 32;
const ED25519_SIG_LEN = 64;
const MLDSA87_PK_LEN = 2592;
const MLDSA87_SIG_LEN = 4627;
const MLDSA65_PK_LEN = 1952;
const MLDSA65_SIG_LEN = 3309;

export const PQC_HYBRID_PK_LEN = ED25519_PK_LEN + MLDSA87_PK_LEN;
export const PQC_HYBRID_SIG_LEN = ED25519_SIG_LEN + MLDSA87_SIG_LEN;
export const PQC_HYBRID_PK_LEN_65 = ED25519_PK_LEN + MLDSA65_PK_LEN;
export const PQC_HYBRID_SIG_LEN_65 = ED25519_SIG_LEN + MLDSA65_SIG_LEN;

export interface HybridPqcKeypair {
  /** Hybridní schéma (65 nebo 87). */
  scheme: PqcScheme;
  /** Síť, pro kterou je odvozená adresa. */
  network: PqcNetwork;
  /** Ed25519 secret key (32 B) — legacy kompatibilní. */
  ed25519SecretKey: Uint8Array;
  /** ML-DSA secret key (4 896 B pro 87, 4 032 B pro 65). */
  mlDsaSecretKey: Uint8Array;
  /** `ed25519_pk(32) || ml_dsa_pk(1 952 nebo 2 592)`. */
  publicKey: Uint8Array;
  /** `zpq1…` commitment na hybridní veřejný klíč. */
  address: string;
}

export const PQC_SIZES = {
  ed25519Pk: ED25519_PK_LEN,
  ed25519Sig: ED25519_SIG_LEN,
  mlDsa87Pk: MLDSA87_PK_LEN,
  mlDsa87Sig: MLDSA87_SIG_LEN,
  hybridPk: PQC_HYBRID_PK_LEN,
  hybridSig: PQC_HYBRID_SIG_LEN,
} as const;

export const PQC_SIZES_65 = {
  ed25519Pk: ED25519_PK_LEN,
  ed25519Sig: ED25519_SIG_LEN,
  mlDsa65Pk: MLDSA65_PK_LEN,
  mlDsa65Sig: MLDSA65_SIG_LEN,
  hybridPk: PQC_HYBRID_PK_LEN_65,
  hybridSig: PQC_HYBRID_SIG_LEN_65,
} as const;

function mlDsaForScheme(scheme: PqcScheme) {
  return scheme === 65 ? ml_dsa65 : ml_dsa87;
}

function schemeId(scheme: PqcScheme): number {
  return scheme === 65 ? PQC_HYBRID_SCHEME_65 : PQC_HYBRID_SCHEME_87;
}

function hybridPkLen(scheme: PqcScheme): number {
  return scheme === 65 ? PQC_HYBRID_PK_LEN_65 : PQC_HYBRID_PK_LEN;
}

function hybridSigLen(scheme: PqcScheme): number {
  return scheme === 65 ? PQC_HYBRID_SIG_LEN_65 : PQC_HYBRID_SIG_LEN;
}

/** Délky jednoznačně určují schéma (1 984 vs 2 624 B). */
function schemeFromPublicKey(publicKey: Uint8Array): PqcScheme {
  return publicKey.length === PQC_HYBRID_PK_LEN_65 ? 65 : 87;
}

function u64le(value: number): Uint8Array {
  const out = new Uint8Array(8);
  new DataView(out.buffer).setBigUint64(0, BigInt(value), true);
  return out;
}

function deriveSubseed(master: Uint8Array, label: Uint8Array): Uint8Array {
  return blake3(
    concatBytes(
      utf8ToBytes("ZION_PQC_KEY_DERIVATION_V1\0"),
      u64le(label.length),
      label,
      master,
    ),
  );
}

/** Message, which both schemes sign. Musí zůstat stabilní. */
export function hybridPqcSigningDigest(message: Uint8Array): Uint8Array {
  return blake3(
    concatBytes(
      utf8ToBytes("ZION_PQC_SIGNING_MESSAGE_V1\0"),
      u64le(message.length),
      message,
    ),
  );
}

/** BIP39 mnemonic → master seed prvních 32 B → hybridní keypair. */
export function deriveHybridPqcKeypairFromMnemonic(
  mnemonic: string,
  scheme: PqcScheme = 65,
  network: PqcNetwork = "mainnet",
): HybridPqcKeypair {
  const normalized = mnemonic.trim().replace(/\s+/g, " ");
  if (!validateMnemonic(normalized, wordlist)) throw new Error("invalid_mnemonic");
  const master = mnemonicToSeedSync(normalized).slice(0, 32);
  return deriveHybridPqcKeypairFromMasterSeed(master, scheme, network);
}

/** Deterministický keypair z 32B master seedu (test vectors, migrace). */
export function deriveHybridPqcKeypairFromMasterSeed(
  master: Uint8Array,
  scheme: PqcScheme = 65,
  network: PqcNetwork = "mainnet",
): HybridPqcKeypair {
  if (master.length !== 32) throw new Error("master_seed_must_be_32_bytes");

  const edSeed = deriveSubseed(master, utf8ToBytes("ed25519")).slice(0, 32);
  const edPublic = ed25519.getPublicKey(edSeed);

  const mlImpl = mlDsaForScheme(scheme);
  const label = scheme === 65 ? "ml-dsa-65" : "ml-dsa-87";
  const seedLen = mlImpl.lengths.seed ?? 32;
  const mlSeed = deriveSubseed(master, utf8ToBytes(label)).slice(0, seedLen);
  if (mlSeed.length !== seedLen) throw new Error("mldsa_seed_length");
  const ml = mlImpl.keygen(mlSeed);

  const publicKey = concatBytes(edPublic, ml.publicKey);
  if (publicKey.length !== hybridPkLen(scheme)) throw new Error("hybrid_pk_length");
  return {
    scheme,
    network,
    ed25519SecretKey: edSeed,
    mlDsaSecretKey: ml.secretKey,
    publicKey,
    address: derivePqcAddressForScheme(publicKey, scheme, network),
  };
}

/** Logical-AND hybridní podpis: `ed25519_sig(64) || ml_dsa87_sig(4627)`. */
export function hybridPqcSign(keypair: HybridPqcKeypair, message: Uint8Array): Uint8Array {
  const digest = hybridPqcSigningDigest(message);
  const edSig = ed25519.sign(digest, keypair.ed25519SecretKey);
  const mlSig = mlDsaForScheme(keypair.scheme).sign(digest, keypair.mlDsaSecretKey, {
    context: MLDSA_CONTEXT,
  });
  return concatBytes(edSig, mlSig);
}

/**
 * Raw logical-AND signing without the auth/challenge domain digest.
 * Used for L1 transaction witnesses: consensus signs the 32-byte
 * `signing_hash` directly with Ed25519 and ML-DSA (context ZION_L1_PQC_V1).
 */
export function hybridPqcSignRaw(keypair: HybridPqcKeypair, message: Uint8Array): Uint8Array {
  const edSig = ed25519.sign(message, keypair.ed25519SecretKey);
  const mlSig = mlDsaForScheme(keypair.scheme).sign(message, keypair.mlDsaSecretKey, {
    context: MLDSA_CONTEXT,
  });
  return concatBytes(edSig, mlSig);
}

/** Verify a raw logical-AND hybrid signature (no domain digest). */
export function hybridPqcVerifyRaw(
  publicKey: Uint8Array,
  message: Uint8Array,
  signature: Uint8Array,
): boolean {
  const scheme = schemeFromPublicKey(publicKey);
  if (publicKey.length !== hybridPkLen(scheme) || signature.length !== hybridSigLen(scheme)) {
    return false;
  }
  const edPk = publicKey.slice(0, ED25519_PK_LEN);
  const mlPk = publicKey.slice(ED25519_PK_LEN);
  const edSig = signature.slice(0, ED25519_SIG_LEN);
  const mlSig = signature.slice(ED25519_SIG_LEN);
  try {
    return (
      ed25519.verify(edSig, message, edPk) &&
      mlDsaForScheme(scheme).verify(mlSig, message, mlPk, { context: MLDSA_CONTEXT })
    );
  } catch {
    return false;
  }
}

/** Ověří obě složky; jakákoli chyba délky = false. */
export function hybridPqcVerify(
  publicKey: Uint8Array,
  message: Uint8Array,
  signature: Uint8Array,
): boolean {
  const scheme = schemeFromPublicKey(publicKey);
  if (publicKey.length !== hybridPkLen(scheme) || signature.length !== hybridSigLen(scheme)) {
    return false;
  }
  const edPk = publicKey.slice(0, ED25519_PK_LEN);
  const mlPk = publicKey.slice(ED25519_PK_LEN);
  const edSig = signature.slice(0, ED25519_SIG_LEN);
  const mlSig = signature.slice(ED25519_SIG_LEN);
  const digest = hybridPqcSigningDigest(message);
  try {
    return (
      ed25519.verify(edSig, digest, edPk) &&
      mlDsaForScheme(scheme).verify(mlSig, digest, mlPk, { context: MLDSA_CONTEXT })
    );
  } catch {
    return false;
  }
}

/** v2 adresa: `zpq1 + NET + SCH + base32(BLAKE3(...)) + 32bit checksum`. */
export function derivePqcAddress(publicKey: Uint8Array, network: PqcNetwork = "mainnet"): string {
  return derivePqcAddressForScheme(publicKey, schemeFromPublicKey(publicKey), network);
}

/** 32-byte commitment used in v2 address body and hybrid output script. */
function addressCommitment(
  publicKey: Uint8Array,
  scheme: PqcScheme,
  network: PqcNetwork,
): Uint8Array {
  if (publicKey.length !== hybridPkLen(scheme)) throw new Error("hybrid_pk_length");
  return blake3(
    concatBytes(
      PQC_ADDRESS_V2_DOMAIN,
      Uint8Array.of(NETWORK_ID[network]),
      Uint8Array.of(schemeId(scheme)),
      u64le(publicKey.length),
      publicKey,
    ),
  );
}

/** Adresa se explicitním schématem a sítí (mainnet je default). */
export function derivePqcAddressForScheme(
  publicKey: Uint8Array,
  scheme: PqcScheme,
  network: PqcNetwork = "mainnet",
): string {
  const hash = addressCommitment(publicKey, scheme, network);
  const body = base32Encode(hash);
  const sch = schemeCode(scheme);
  return `${PQC_ADDRESS_PREFIX}${NETWORK_CODE[network]}${sch}${body}${checksum(NETWORK_CODE[network], sch, body)}`;
}

/** On-chain hybrid output script `0x02 || commitment(32)`. */
export function hybridOutputScriptFromPublicKey(
  publicKey: Uint8Array,
  scheme: PqcScheme = 65,
  network: PqcNetwork = "mainnet",
): Uint8Array {
  const out = new Uint8Array(33);
  out[0] = 0x02;
  out.set(addressCommitment(publicKey, scheme, network), 1);
  return out;
}

function base32DecodeExact32(input: string): Uint8Array {
  if (input.length !== 52) throw new Error("hybrid_address_body_length");
  let buffer = 0;
  let bits = 0;
  const out: number[] = [];
  for (const char of input) {
    const value = ZION_BASE32_ALPHABET.indexOf(char);
    if (value < 0) throw new Error("hybrid_address_body_charset");
    buffer = (buffer << 5) | value;
    bits += 5;
    if (bits >= 8) {
      out.push((buffer >>> (bits - 8)) & 0xff);
      bits -= 8;
    }
  }
  // 52 base32 chars carry 4 zero padding bits for a 32-byte value.
  if (bits > 0 && (buffer & ((1 << bits) - 1)) !== 0) throw new Error("hybrid_address_padding");
  if (out.length !== 32) throw new Error("hybrid_address_body_length");
  return Uint8Array.from(out);
}

/** Build `0x02 || commitment(32)` from a valid QZION address body. */
export function hybridOutputScriptFromAddress(address: string): Uint8Array {
  if (typeof address !== "string" || !isValidPqcAddress(address)) {
    throw new Error("invalid_pqc_address");
  }
  const commitment = base32DecodeExact32(address.slice(7, 59));
  const out = new Uint8Array(33);
  out[0] = 0x02;
  out.set(commitment, 1);
  return out;
}

function u16le(value: number): Uint8Array {
  return Uint8Array.of(value & 0xff, (value >>> 8) & 0xff);
}

/**
 * Encode the consensus hybrid witness envelope:
 * `version(1) | scheme(1) | pk_len(2 LE) | ed_sig(64) | ml_sig_len(2 LE) |
 *  ml_sig | public_key`.
 */
export function encodeHybridWitness(publicKey: Uint8Array, signature: Uint8Array): Uint8Array {
  const scheme = schemeFromPublicKey(publicKey);
  if (publicKey.length !== hybridPkLen(scheme) || signature.length !== hybridSigLen(scheme)) {
    throw new Error("hybrid_witness_length");
  }
  const edSig = signature.slice(0, ED25519_SIG_LEN);
  const mlSig = signature.slice(ED25519_SIG_LEN);
  return concatBytes(
    Uint8Array.of(1, schemeId(scheme)),
    u16le(publicKey.length),
    edSig,
    u16le(mlSig.length),
    mlSig,
    publicKey,
  );
}

/**
 * Validace v2 adresy. Když je `network` zadaný, musí sedět i NET v adrese;
 * bez něj se akceptuje kterákoli známá síť. V1 (60 znaků) je odmítnuta.
 */
export function isValidPqcAddress(address: string, network?: PqcNetwork): boolean {
  if (address.length !== PQC_ADDRESS_LEN || !address.startsWith(PQC_ADDRESS_PREFIX)) return false;
  const netCode = address[4];
  const net = CODE_TO_NETWORK[netCode];
  if (!net || (network !== undefined && network !== net)) return false;
  const sch = address.slice(5, 7);
  if (sch !== "65" && sch !== "87") return false;
  const body = address.slice(7, 59);
  const ck = address.slice(59);
  for (const char of body + ck) {
    if (!ZION_BASE32_ALPHABET.includes(char)) return false;
  }
  return ck === checksum(netCode, sch, body);
}

/** Vrátí síť z platné adresy, nebo `null` pro nevalidní/neznámý NET. */
export function pqcAddressNetwork(address: string): PqcNetwork | null {
  if (!isValidPqcAddress(address)) return null;
  return CODE_TO_NETWORK[address[4]] ?? null;
}

function base32Encode(data: Uint8Array): string {
  let out = "";
  let buffer = 0;
  let bits = 0;
  for (const byte of data) {
    buffer = (buffer << 8) | byte;
    bits += 8;
    while (bits >= 5) {
      const idx = (buffer >>> (bits - 5)) & 0x1f;
      out += ZION_BASE32_ALPHABET[idx];
      bits -= 5;
    }
  }
  if (bits > 0) {
    const idx = (buffer << (5 - bits)) & 0x1f;
    out += ZION_BASE32_ALPHABET[idx];
  }
  return out;
}

function schemeCode(scheme: PqcScheme): string {
  return scheme === 65 ? "65" : "87";
}

function checksum(netCode: string, sch: string, body: string): string {
  const digest = sha256(
    concatBytes(
      utf8ToBytes(PQC_ADDRESS_PREFIX),
      utf8ToBytes(netCode),
      utf8ToBytes(sch),
      utf8ToBytes(body),
    ),
  );
  // 4 B = 32 bitů → 7 base32 znaků (poslední nese 2 bity).
  return base32Encode(digest.slice(0, 4));
}

export { bytesToHex, hexToBytes };
