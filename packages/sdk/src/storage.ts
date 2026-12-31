/**
 * Úložiště peněženky — platformově neutrální rozhraní.
 *
 * Port `3.2apps/zion-wallet-sdk/src/storage/*`. Klíče a tvar uložených dat
 * zůstávají **shodné se starým SDK** (`zion_wallet_index`,
 * `zion_wallet_<id>`, `zion_wallet_active`), takže existující profily jdou
 * načíst beze změny.
 *
 * Implementace:
 *   - `MemoryStorage`  — testy, SSR (nic nepřežije reload),
 *   - `WebStorage`     — prohlížeč (`localStorage`),
 *   - `ElectronStorage`— `@zion/sdk/electron-storage` (Node-only: `safeStorage` + fs).
 *
 * Rozhraní je záměrně minimální (get/set/remove) — šifrování tajemství řeší
 * vrstva nad ním (`wallet-crypto.ts`), ne úložiště.
 */

/** Záznam peněženky; tajemství jsou **šifrovaný JSON** (`EncryptedPayload`). */
export interface WalletData {
  id: string;
  name: string;
  address: string;
  publicKey: string;
  /** Šifrovaný 32B Ed25519 secret key (hex) — `JSON.stringify(EncryptedPayload)`. */
  privateKey: string;
  /** Šifrovaný mnemonic, nebo null u importu jen podle klíče. */
  mnemonic: string | null;
  keyType: "ed25519" | "trezor" | "ledger" | "hid" | string;
  path: string | null;
  createdAt: string;
  updatedAt: string;
}

export interface StorageInterface {
  getItem(key: string): Promise<string | null>;
  setItem(key: string, value: string): Promise<void>;
  removeItem(key: string): Promise<void>;
}

/** In-memory úložiště — deterministické testy bez souborů a bez DOM. */
export class MemoryStorage implements StorageInterface {
  private readonly items = new Map<string, string>();

  async getItem(key: string): Promise<string | null> {
    return this.items.has(key) ? (this.items.get(key) as string) : null;
  }

  async setItem(key: string, value: string): Promise<void> {
    this.items.set(key, value);
  }

  async removeItem(key: string): Promise<void> {
    this.items.delete(key);
  }

  /** Diagnostika/testy — klíče v úložišti. */
  keys(): string[] {
    return [...this.items.keys()];
  }
}

function browserStorage(): Storage | null {
  try {
    const store = (globalThis as { localStorage?: Storage }).localStorage;
    return store ?? null;
  } catch {
    // Safari private mode / SSR může přístup vyhodit.
    return null;
  }
}

/**
 * Prohlížečové úložiště (`localStorage`). Mimo prohlížeč se chová jako
 * prázdné úložiště (`getItem` → null) a zápis odmítne — nikdy tiše nezahodí
 * tajemství.
 */
export class WebStorage implements StorageInterface {
  async getItem(key: string): Promise<string | null> {
    return browserStorage()?.getItem(key) ?? null;
  }

  async setItem(key: string, value: string): Promise<void> {
    const store = browserStorage();
    if (!store) throw new Error("localstorage_unavailable");
    store.setItem(key, value);
  }

  async removeItem(key: string): Promise<void> {
    const store = browserStorage();
    if (!store) throw new Error("localstorage_unavailable");
    store.removeItem(key);
  }
}
