/**
 * Electron úložiště peněženky — šifrování přes OS keychain (`safeStorage`).
 *
 * Node-only modul: importuj z `@zion/sdk/electron-storage`, nikdy z hlavního
 * indexu (index musí zůstat bundlovatelný do prohlížeče).
 *
 * Cesta i názvy souborů jsou shodné se starým SDK
 * (`~/.zion/wallet-storage/<key>.enc`), takže profily z 3.2 zůstávají čitelné.
 * `safeStorage` se **injektuje** (žádný `require('electron')`), takže modul
 * jde testovat v Node bez Electronu.
 *
 * Tvrdá pravidla:
 *   - bez dostupného šifrování se **odmítne zápis** (nikdy plaintext na disk),
 *   - Linux backend `basic_text` = žádné reálné šifrování → odmítnout,
 *   - zápis je atomický (tmp → fsync → rename → fsync dir), práva 0600.
 */

import { closeSync, existsSync, fsyncSync, mkdirSync, openSync, readFileSync, renameSync, rmSync, writeSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join } from "node:path";

import type { StorageInterface } from "./storage";

/** Podmnožina Electron `safeStorage`, kterou úložiště potřebuje. */
export interface SafeStorageLike {
  isEncryptionAvailable?(): boolean;
  getSelectedStorageBackend?(): string;
  encryptString(text: string): Uint8Array;
  decryptString(buffer: Uint8Array): string;
}

export interface ElectronStorageOptions {
  /** Electron `safeStorage` (injektované — modul sám Electron neimportuje). */
  safeStorage: SafeStorageLike;
  /** Výchozí `~/.zion/wallet-storage` (shodné se starým SDK). */
  dir?: string;
}

export class ElectronStorage implements StorageInterface {
  private readonly safeStorage: SafeStorageLike;
  private readonly dir: string;

  constructor(options: ElectronStorageOptions) {
    if (!options?.safeStorage) throw new Error("safe_storage_required");
    this.safeStorage = options.safeStorage;
    this.dir = options.dir ?? join(homedir(), ".zion", "wallet-storage");
  }

  async getItem(key: string): Promise<string | null> {
    const file = this.fileFor(key);
    if (!existsSync(file)) return null;
    const encrypted = readFileSync(file);
    if (encrypted.length === 0) return null;
    return this.safeStorage.decryptString(new Uint8Array(encrypted));
  }

  async setItem(key: string, value: string): Promise<void> {
    this.assertEncryptionAvailable();
    const encrypted = this.safeStorage.encryptString(value);
    writeFileAtomic(this.fileFor(key), Buffer.from(encrypted), 0o600);
  }

  async removeItem(key: string): Promise<void> {
    const file = this.fileFor(key);
    if (existsSync(file)) rmSync(file, { force: true });
  }

  private fileFor(key: string): string {
    if (!/^[A-Za-z0-9._-]+$/.test(key)) throw new Error("invalid_storage_key");
    return join(this.dir, `${key}.enc`);
  }

  private assertEncryptionAvailable(): void {
    const { safeStorage } = this;
    if (typeof safeStorage.isEncryptionAvailable === "function" && !safeStorage.isEncryptionAvailable()) {
      throw new Error("safe_storage_unavailable");
    }
    // Linux bez keychainu vrací `basic_text` = jen base64, žádné šifrování.
    if (typeof safeStorage.getSelectedStorageBackend === "function") {
      const backend = safeStorage.getSelectedStorageBackend();
      if (backend === "basic_text") {
        throw new Error("safe_storage_backend_basic_text");
      }
    }
  }
}

function writeFileAtomic(file: string, data: Uint8Array, mode: number): void {
  const dir = dirname(file);
  mkdirSync(dir, { recursive: true });
  const tmp = join(dir, `.${Date.now()}-${process.pid}-${Math.random().toString(16).slice(2)}.tmp`);

  try {
    const fd = openSync(tmp, "w", mode);
    try {
      const written = writeSync(fd, data);
      if (written !== data.length) {
        throw new Error(`short_write: expected ${data.length} bytes, wrote ${written}`);
      }
      fsyncSync(fd);
    } finally {
      closeSync(fd);
    }

    renameSync(tmp, file);
    if (process.platform !== "win32") {
      try {
        const dirFd = openSync(dir, "r");
        try {
          fsyncSync(dirFd);
        } finally {
          closeSync(dirFd);
        }
      } catch {
        // fsync adresáře není na všech FS dostupný — rename už proběhl.
      }
    }
  } catch (error) {
    // Neúplný tmp se nikdy nesmí dostat pod cílové jméno ani zůstat na disku.
    rmSync(tmp, { force: true });
    throw error;
  }
}
