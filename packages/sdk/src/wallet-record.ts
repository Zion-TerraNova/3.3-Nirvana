/**
 * Záznam peněženky + veřejný (bezpečný) pohled.
 *
 * Tvar `Wallet` je shodný s 3.2 (`wallet/wallet.ts`), protože se v tomto tvaru
 * ukládá do úložiště — změna pole by rozbila existující profily.
 */

import type { WalletData } from "./storage";

export type Wallet = WalletData;

/** Co smí ven do UI / logu: žádné klíče, žádný mnemonic. */
export interface WalletPublicView {
  id: string;
  name: string;
  address: string;
  keyType: string;
  path: string | null;
  createdAt: string;
  updatedAt: string;
}

/** Typy klíčů, u kterých tajemství nikdy neopustí zařízení. */
export const HARDWARE_KEY_TYPES = ["trezor", "ledger", "hid"] as const;

export function isHardwareKeyType(keyType: string): boolean {
  return (HARDWARE_KEY_TYPES as readonly string[]).includes(keyType);
}

export function toPublicView(wallet: Wallet): WalletPublicView {
  return {
    id: wallet.id,
    name: wallet.name,
    address: wallet.address,
    keyType: wallet.keyType,
    path: wallet.path,
    createdAt: wallet.createdAt,
    updatedAt: wallet.updatedAt,
  };
}
