/**
 * Trezor peněženek desktopu — `WalletManager` nad OS keychainem.
 *
 * Proč ne vlastní store: do 2026-11-18 měl klient `KeychainWalletStore`
 * (jeden JSON, `safeStorage`, žádné rename/delete/active) a vedle toho
 * `generate.ts` s ruční detekcí mnemonicu. `WalletManager` z `@zion/sdk` řeší
 * totéž a je testovaný; tenhle soubor je jen **adaptér**:
 *
 *   - úložiště = jeden JSON dokument (`wallets.v2.json`, mode 0600, atomic),
 *   - tajemství šifruje **stejná vrstva jako dřív** = OS keychain
 *     (`KeychainSecretBox` + `safeStorage`); žádné nové heslo, žádná změna
 *     bezpečnostního modelu,
 *   - starý soubor `wallets.enc.json` (v1) se **jednorázově migruje**
 *     (dešifruj → znovu zapečeť) a zůstane na disku jako záloha.
 *
 * Payout cesta zůstává přes `zion` CLI (`wallet/cli.ts`) — tenhle modul
 * nikdy neskládá transakci sám (CLIENTS.md §5).
 */

import { existsSync, readFileSync } from 'node:fs';
import { join } from 'node:path';

import {
  KeychainSecretBox,
  WalletManager,
  walletFromMnemonic,
  walletFromSecretAuto,
  walletFromSecretKey,
  type KeychainCrypto,
  type StorageInterface,
} from '@zion/sdk';

import { writeFileAtomic } from '../shared/atomic';

export interface DesktopWallet {
  id: string;
  label: string;
  address: string;
  createdAt: string;
}

export interface WalletKeypair {
  address: string;
  publicKey: string;
  secretKey: string;
}

export interface WalletVaultOptions {
  /** Adresář appky (`app.getPath('userData')`). */
  dir: string;
  /** `safeStorage` adaptér; v testech náhrada. */
  keychain: KeychainCrypto;
}

interface V1Wallet {
  id?: string;
  label?: string;
  address?: string;
  createdAt?: string;
  /** `safeStorage` ciphertext, base64. */
  secretEnc?: string;
}

/** Jednoduché dokumentové úložiště pro `StorageInterface` (klíč → řetězec). */
class JsonFileStorage implements StorageInterface {
  constructor(private readonly file: string) {}

  async getItem(key: string): Promise<string | null> {
    const doc = this.read();
    return Object.prototype.hasOwnProperty.call(doc, key) ? doc[key] : null;
  }

  async setItem(key: string, value: string): Promise<void> {
    const doc = this.read();
    doc[key] = value;
    this.write(doc);
  }

  async removeItem(key: string): Promise<void> {
    const doc = this.read();
    if (!Object.prototype.hasOwnProperty.call(doc, key)) return;
    delete doc[key];
    this.write(doc);
  }

  private read(): Record<string, string> {
    if (!existsSync(this.file)) return {};
    try {
      const parsed = JSON.parse(readFileSync(this.file, 'utf8'));
      if (typeof parsed !== 'object' || parsed === null || Array.isArray(parsed)) return {};
      const out: Record<string, string> = {};
      for (const [k, v] of Object.entries(parsed)) if (typeof v === 'string') out[k] = v;
      return out;
    } catch {
      // Poškozený dokument = prázdné úložiště; `WalletManager.loadErrors`
      // hlásí chybějící záznamy, takže se nic netváří jako úspěch.
      return {};
    }
  }

  private write(doc: Record<string, string>): void {
    writeFileAtomic(this.file, JSON.stringify(doc, null, 2), 0o600);
  }
}

/**
 * `true` když tajemství vypadá jako BIP39 mnemonic. Rozhoduje se **validací**
 * (`walletFromMnemonic`), ne počítáním slov — starý regex i počet slov
 * propouštěly neplatné fráze.
 */
export function secretKind(secret: string): 'mnemonic' | 'secretKey' | 'unknown' {
  const trimmed = secret.trim();
  try {
    const words = trimmed.split(/\s+/);
    if (words.length >= 12 && words.length <= 24) {
      walletFromMnemonic(trimmed);
      return 'mnemonic';
    }
  } catch {
    // pokračuj na hex
  }
  return /^[0-9a-f]{64}$/i.test(trimmed) ? 'secretKey' : 'unknown';
}

export class WalletVault {
  private readonly manager: WalletManager;
  private readonly keychain: KeychainCrypto;
  private readonly file: string;
  private readonly legacyFile: string;
  private ready: Promise<void> | null = null;
  private cache: DesktopWallet[] = [];
  /** Proč se některé profily nepodařilo načíst/migrovat (pro UI/log). */
  readonly problems: string[] = [];
  private migrated: { wallets: number; skipped: number } = { wallets: 0, skipped: 0 };

  constructor(options: WalletVaultOptions) {
    if (!options?.dir) throw new Error('dir_required');
    if (!options?.keychain) throw new Error('keychain_required');
    this.keychain = options.keychain;
    this.file = join(options.dir, 'wallets.v2.json');
    this.legacyFile = join(options.dir, 'wallets.enc.json');
    this.manager = new WalletManager({
      storage: new JsonFileStorage(this.file),
      secretBox: new KeychainSecretBox(options.keychain),
    });
  }

  /** Idempotentní inicializace + jednorázová migrace starého souboru. */
  async ensure(): Promise<void> {
    if (!this.ready) this.ready = this.load();
    return this.ready;
  }

  /** Synchronní pohled z cache (tray/mining potřebují adresu bez await). */
  list(): DesktopWallet[] {
    return [...this.cache];
  }

  get migration(): { wallets: number; skipped: number } {
    return { ...this.migrated };
  }

  async create(label: string, scheme: 'qzion' | 'legacy' = 'qzion'): Promise<DesktopWallet> {
    await this.ensure();
    const view = await this.manager.createWallet({ name: label.trim() || 'Wallet', scheme });
    return this.remember(view);
  }

  async importFromMnemonic(label: string, mnemonic: string): Promise<DesktopWallet> {
    await this.ensure();
    const view = await this.manager.importFromMnemonic({ mnemonic, name: label.trim() || 'Imported' });
    return this.remember(view);
  }

  async importFromSecretKey(label: string, secretKeyHex: string): Promise<DesktopWallet> {
    await this.ensure();
    const view = await this.manager.importFromPrivateKey({
      privateKeyHex: secretKeyHex,
      name: label.trim() || 'Imported (key)',
    });
    return this.remember(view);
  }

  /** Obnovovací fráze, nebo (u papírové zálohy) hex klíč. Stejné jako v1. */
  async revealSeed(id: string): Promise<string> {
    await this.ensure();
    return this.manager.hasMnemonic(id)
      ? this.manager.exportMnemonic(id)
      : this.manager.exportPrivateKey(id);
  }

  /** Klíč pro dočasný wallet soubor CLI (nikdy se neukládá). */
  async keypair(id: string): Promise<WalletKeypair> {
    await this.ensure();
    if (this.manager.listWallets().every((w) => w.id !== id)) throw new Error(`wallet ${id} not found`);
    const secretKey = await this.manager.exportPrivateKey(id);
    const derived = walletFromSecretAuto(secretKey);
    try {
      if (derived.scheme === 'qzion') throw new Error('hybrid_wallet_send_not_supported');
      return { address: derived.address, publicKey: derived.publicKey, secretKey: derived.secretKey };
    } finally {
      derived.wipe();
    }
  }

  async rename(id: string, label: string): Promise<DesktopWallet> {
    await this.ensure();
    const view = await this.manager.renameWallet(id, label);
    return this.remember(view);
  }

  async remove(id: string): Promise<void> {
    await this.ensure();
    await this.manager.deleteWallet(id);
    this.refresh();
  }

  async setActive(id: string): Promise<void> {
    await this.ensure();
    await this.manager.setActiveWallet(id);
  }

  // ─── Interní ──────────────────────────────────────────────────────────

  private async load(): Promise<void> {
    await this.manager.initialize();
    this.problems.push(...this.manager.loadErrors);
    await this.migrateLegacy();
    this.refresh();
  }

  /**
   * v1 → v2. Starý soubor drží jen jedno tajemství na peněženku (mnemonic
   * NEBO hex klíč) zašifrované `safeStorage`; `WalletManager` chce obojí.
   * Proto se tajemství jednou dešifruje, ověří se, že z něj vychází stejná
   * adresa, a znovu zapečetí.
   */
  private async migrateLegacy(): Promise<void> {
    if (existsSync(this.file) || !existsSync(this.legacyFile)) return;

    let parsed: { wallets?: V1Wallet[] };
    try {
      parsed = JSON.parse(readFileSync(this.legacyFile, 'utf8')) as { wallets?: V1Wallet[] };
    } catch {
      this.problems.push('legacy:corrupt');
      return;
    }

    for (const wallet of parsed.wallets ?? []) {
      const label = (wallet.label ?? '').trim() || 'Wallet';
      if (!wallet.secretEnc) {
        this.migrated.skipped += 1;
        this.problems.push(`${wallet.id ?? '?'}:missing_secret`);
        continue;
      }
      let secret: string;
      try {
        secret = await this.keychain.decrypt(Buffer.from(wallet.secretEnc, 'base64'));
      } catch {
        this.migrated.skipped += 1;
        this.problems.push(`${wallet.id ?? '?'}:decrypt`);
        continue;
      }

      const kind = secretKind(secret);
      if (kind === 'unknown') {
        this.migrated.skipped += 1;
        this.problems.push(`${wallet.id ?? '?'}:secret_shape`);
        continue;
      }

      const autoDerived = kind === 'mnemonic' ? walletFromSecretAuto(secret) : null;
      try {
        const legacyDerived =
          kind === 'mnemonic' ? walletFromMnemonic(secret).address : walletFromSecretKey(secret).address;
        const legacyMatches = legacyDerived === wallet.address;
        const autoMatches = autoDerived?.address === wallet.address;
        if (wallet.address && !legacyMatches && !autoMatches) {
          this.migrated.skipped += 1;
          this.problems.push(`${wallet.id ?? '?'}:address_mismatch`);
          continue;
        }
        if (kind === 'mnemonic') {
          await this.manager.importFromMnemonic({
            mnemonic: secret,
            name: label,
            legacy: legacyMatches && !autoMatches,
          });
        } else {
          await this.manager.importFromPrivateKey({ privateKeyHex: secret, name: label });
        }
        this.migrated.wallets += 1;
      } catch (error) {
        this.migrated.skipped += 1;
        this.problems.push(`${wallet.id ?? '?'}:${String(error).slice(0, 80)}`);
      } finally {
        autoDerived?.wipe();
      }
    }
  }

  private remember(view: { id: string; name: string; address: string; createdAt: string }): DesktopWallet {
    this.refresh();
    return { id: view.id, label: view.name, address: view.address, createdAt: view.createdAt };
  }

  private refresh(): void {
    this.cache = this.manager.listWallets().map((w) => ({
      id: w.id,
      label: w.name,
      address: w.address,
      createdAt: w.createdAt,
    }));
  }
}

/** Soubor v2 vedle v1 — pro diagnostiku a testy. */
export function vaultFiles(dir: string): { current: string; legacy: string } {
  return { current: join(dir, 'wallets.v2.json'), legacy: join(dir, 'wallets.enc.json') };
}
