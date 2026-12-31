/**
 * Lehký sdílený validátor adres pro appky (D-089/D-090).
 *
 * Záměrně importuje jen `./pqc` (ML-DSA, bez BigInt), ne `./index`, který
 * táhne celý wallet stack s BigInt literály — kvůli appkám s TS targetem
 * ES2017/ES2020. Žádné React/DOM/síť, žádné tajemství.
 */

import { sha256 } from "@noble/hashes/sha2.js";
import { utf8ToBytes } from "@noble/hashes/utils.js";

import { isValidPqcAddress } from "./pqc";

const ALPHABET = "023456789acdefghjklmnpqrstuvwxyz";

function legacyChecksum(body: string): string {
  const hash = sha256(utf8ToBytes("zion1" + body));
  let out = "";
  for (const byte of hash.slice(0, 2)) {
    out += ALPHABET[byte % 32];
    out += ALPHABET[Math.floor(byte / 32) % 32];
  }
  return out;
}

function isValidLegacyAddress(address: string): boolean {
  if (typeof address !== "string" || !address.startsWith("zion1") || address.length !== 44) return false;
  if (!/^[0-9a-z]+$/.test(address.slice(5))) return false;
  return legacyChecksum(address.slice(5, 40)) === address.slice(40, 44);
}

/**
 * Legacy `zion1…` (44) nebo mainnet hybrid `zpq1m65…` (66).
 * `0x01` (87) je na mainnetu fail-closed (D-090) — proto explicitní kontrola schématu.
 */
export function isQzionAddress(address: string): boolean {
  return (
    isValidLegacyAddress(address) ||
    (isValidPqcAddress(address, "mainnet") && address.slice(5, 7) === "65")
  );
}
