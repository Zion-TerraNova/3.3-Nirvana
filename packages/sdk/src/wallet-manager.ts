/**
 * `WalletManager` — multi-wallet state machine nad úložištěm + RPC portem.
 *
 * Port `3.2apps/zion-wallet-sdk/src/wallet/wallet-manager.ts`, zúžený na to,
 * co 3.3 skutečně potřebuje:
 *
 *   - **klíče, adresy, šifrování** = `wallet.ts` + `wallet-crypto.ts`
 *     (stejná implementace jako weby, žádná třetí BIP39/Ed25519 cesta),
 *   - **RPC** = injektovaný `WalletRpcPort` (síťová politika zůstává v appce),
 *   - **hardware wallety** (Trezor/Ledger/HID) zůstávají ve fázi C
 *     (👤 sign-off, money-path) — manager je odmítne s vysvětlením, nikdy
 *     nevytvoří půlku profilu.
 *
 * Kompatibilita se starým SDK: klíče v úložišti (`zion_wallet_index`,
 * `zion_wallet_<id>`, `zion_wallet_active`), tvar `Wallet` i šifrovaný payload
 * zůstávají shodné, takže existující profily jdou načíst a odemknout.
 */

import { buildAccountTransaction, ACCOUNT_DEFAULT_FEE_FLOWERS, type AccountTransaction } from "./account-tx";
import type { WalletBalanceBreakdown, WalletRpcPort, WalletUtxo } from "./rpc-port";
import { PasswordSecretBox, type SecretBox } from "./secret-box";
import type { StorageInterface } from "./storage";
import { buildAndSign, buildAndSignHybrid, maxTxInputs, maxHybridTxInputs, transactionToRpcPayload, FLOWERS_PER_ZION, type RpcTransaction } from "./tx";
import { walletFromMnemonic, walletFromSecretKey, generateWallet, isValidZionAddress } from "./wallet";
import { generateQzionWallet, walletFromSecretAuto } from "./wallet-secret";
import { isValidPqcAddress } from "./pqc";
import { isHardwareKeyType, toPublicView, type Wallet, type WalletPublicView } from "./wallet-record";

const STORAGE_KEY_WALLETS = "zion_wallet_index";
const STORAGE_KEY_ACTIVE = "zion_wallet_active";
const WALLET_KEY_PREFIX = "zion_wallet_";
const QZION_HYBRID_KEY_TYPE = ["ml-dsa-65", "hybrid"].join("-");

export interface CreateWalletOptions {
  name?: string;
  /** U `PasswordSecretBox` povinné; u keychain režimu se ignoruje. */
  password?: string;
  /**
   * `qzion` (default) = fresh 24-word BIP39 seed → ML-DSA-65 hybrid
   * `zpq1m65…`; `legacy` = historical 12-word Ed25519 `zion1…` (explicit
   * compatibility choice only).
   */
  scheme?: "qzion" | "legacy";
  /** Legacy only: 128 = 12 words. QZION always uses 24 words (256 bits). */
  strength?: 128 | 256;
}

export interface ImportMnemonicOptions {
  mnemonic: string;
  name?: string;
  password?: string;
  /** Historical 24-word legacy import (old desktop profiles); default auto:
   *  12 words → legacy zion1…, 24 words → QZION zpq1m65…. */
  legacy?: boolean;
}

export interface ImportPrivateKeyOptions {
  privateKeyHex: string;
  name?: string;
  password?: string;
}

export interface SendOptions {
  walletId: string;
  toAddress: string;
  /** Částka v ZION (float). Pro přesnost použij `amountFlowers`. */
  amountZion?: number;
  /** Částka ve flowers (přesná cesta, má přednost před `amountZion`). */
  amountFlowers?: bigint;
  password?: string;
  memo?: string;
}

export interface WalletManagerOptions {
  storage: StorageInterface;
  rpc?: WalletRpcPort;
  /**
   * Čím se chrání tajemství. Default `PasswordSecretBox` (PBKDF2 + heslo);
   * Electron klient předá `KeychainSecretBox` a heslo neřeší.
   */
  secretBox?: SecretBox;
}

export class WalletManager {
  private readonly storage: StorageInterface;
  private readonly rpc?: WalletRpcPort;
  private readonly box: SecretBox;
  private readonly wallets = new Map<string, Wallet>();
  private activeWalletId: string | null = null;
  /** Mutace běží sekvenčně, aby si navzájem nepřepsaly index/aktivní wallet. */
  private mutationTail: Promise<void> = Promise.resolve();
  /** Profily, které se nepodařilo načíst (poškozený JSON) — pro UI, ne pro tichý skip. */
  readonly loadErrors: string[] = [];

  constructor(options: WalletManagerOptions) {
    if (!options?.storage) throw new Error("storage_required");
    this.storage = options.storage;
    this.rpc = options.rpc;
    this.box = options.secretBox ?? new PasswordSecretBox();
  }

  /** `true` = tajemství chrání OS keychain, heslo se nepoužívá. */
  get passwordless(): boolean {
    return this.box.passwordless;
  }

  // ─── Načtení ──────────────────────────────────────────────────────────

  async initialize(): Promise<void> {
    const indexJson = await this.storage.getItem(STORAGE_KEY_WALLETS);
    if (indexJson) {
      const ids = parseIdIndex(indexJson, this.loadErrors);
      for (const id of ids) {
        const walletJson = await this.storage.getItem(WALLET_KEY_PREFIX + id);
        if (!walletJson) {
          this.loadErrors.push(`${id}:missing`);
          continue;
        }
        try {
          const wallet = JSON.parse(walletJson) as Wallet;
          if (!wallet?.id || !wallet.address) throw new Error("shape");
          this.wallets.set(wallet.id, wallet);
        } catch {
          this.loadErrors.push(`${id}:corrupt`);
        }
      }
    }

    const activeId = await this.storage.getItem(STORAGE_KEY_ACTIVE);
    if (activeId && this.wallets.has(activeId)) this.activeWalletId = activeId;
  }

  // ─── Vytvoření / import ───────────────────────────────────────────────

  async createWallet(options: CreateWalletOptions): Promise<WalletPublicView> {
    this.assertPassword(options.password);
    if ((options.scheme ?? "qzion") === "qzion") {
      const generated = generateQzionWallet();
      try {
        return await this.buildSoftwareWallet({
          name: options.name ?? "ZION Wallet",
          password: options.password,
          mnemonic: generated.mnemonic ?? null,
          secretKeyHex: generated.secretKey,
          publicKeyHex: generated.publicKey,
          address: generated.address,
          keyType: QZION_HYBRID_KEY_TYPE,
        });
      } finally {
        generated.wipe();
      }
    }
    if ((options.strength ?? 128) !== 128) {
      throw new Error("legacy_wallet_requires_12_words");
    }
    const generated = generateWallet(128);
    return this.buildSoftwareWallet({
      name: options.name ?? "ZION Wallet",
      password: options.password,
      mnemonic: generated.mnemonic,
      secretKeyHex: generated.secretKey,
      publicKeyHex: generated.publicKey,
      address: generated.address,
    });
  }

  async importFromMnemonic(options: ImportMnemonicOptions): Promise<WalletPublicView> {
    this.assertPassword(options.password);
    let derived: {
      address: string;
      publicKey: string;
      secretKey: string;
      mnemonic?: string;
      scheme?: string;
      wipe?: () => void;
    };
    if (options.legacy) {
      try {
        derived = walletFromMnemonic(options.mnemonic);
      } catch {
        throw new Error("invalid_mnemonic");
      }
    } else {
      try {
        derived = walletFromSecretAuto(options.mnemonic);
      } catch {
        throw new Error("invalid_mnemonic");
      }
    }
    try {
      return await this.buildSoftwareWallet({
        name: options.name ?? "Imported Wallet",
        password: options.password,
        mnemonic: derived.mnemonic ?? null,
        secretKeyHex: derived.secretKey,
        publicKeyHex: derived.publicKey,
        address: derived.address,
        keyType: derived.scheme === "qzion" ? QZION_HYBRID_KEY_TYPE : "ed25519",
      });
    } finally {
      derived.wipe?.();
    }
  }

  async importFromPrivateKey(options: ImportPrivateKeyOptions): Promise<WalletPublicView> {
    this.assertPassword(options.password);
    let derived;
    try {
      derived = walletFromSecretKey(options.privateKeyHex);
    } catch {
      throw new Error("invalid_private_key");
    }
    return this.buildSoftwareWallet({
      name: options.name ?? "Imported Wallet",
      password: options.password,
      mnemonic: null,
      secretKeyHex: derived.secretKey,
      publicKeyHex: derived.publicKey,
      address: derived.address,
    });
  }

  // ─── Čtení ────────────────────────────────────────────────────────────

  listWallets(): WalletPublicView[] {
    return [...this.wallets.values()].map(toPublicView);
  }

  getWallet(id: string): WalletPublicView | null {
    const wallet = this.wallets.get(id);
    return wallet ? toPublicView(wallet) : null;
  }

  getActiveWallet(): WalletPublicView | null {
    if (!this.activeWalletId) return null;
    return this.getWallet(this.activeWalletId);
  }

  get activeId(): string | null {
    return this.activeWalletId;
  }

  /** `true` = u peněženky je uložený mnemonic (nejen privátní klíč). */
  hasMnemonic(walletId: string): boolean {
    return this.requireWallet(walletId).mnemonic !== null;
  }

  async setActiveWallet(id: string): Promise<void> {
    await this.runMutation([STORAGE_KEY_ACTIVE], async () => {
      if (!this.wallets.has(id)) throw new Error("wallet_not_found");
      this.activeWalletId = id;
      await this.storage.setItem(STORAGE_KEY_ACTIVE, id);
    });
  }

  async renameWallet(id: string, name: string): Promise<WalletPublicView> {
    return this.runMutation([WALLET_KEY_PREFIX + id, STORAGE_KEY_WALLETS], async () => {
      const wallet = this.requireWallet(id);
      const trimmed = name.trim();
      if (!trimmed) throw new Error("wallet_name_required");
      const next: Wallet = { ...wallet, name: trimmed, updatedAt: new Date().toISOString() };
      await this.saveWallet(next);
      return toPublicView(next);
    });
  }

  async deleteWallet(id: string): Promise<void> {
    await this.runMutation([WALLET_KEY_PREFIX + id, STORAGE_KEY_WALLETS, STORAGE_KEY_ACTIVE], async () => {
      this.requireWallet(id);
      this.wallets.delete(id);
      await this.storage.removeItem(WALLET_KEY_PREFIX + id);
      await this.saveIndex();

      if (this.activeWalletId === id) {
        const remaining = [...this.wallets.keys()];
        this.activeWalletId = remaining[0] ?? null;
        if (this.activeWalletId) {
          await this.storage.setItem(STORAGE_KEY_ACTIVE, this.activeWalletId);
        } else {
          await this.storage.removeItem(STORAGE_KEY_ACTIVE);
        }
      }
    });
  }

  // ─── Tajemství ────────────────────────────────────────────────────────

  async exportMnemonic(walletId: string, password?: string): Promise<string> {
    const wallet = this.requireWallet(walletId);
    if (isHardwareKeyType(wallet.keyType)) throw new Error("hardware_wallet_mnemonic_never_leaves_device");
    if (!wallet.mnemonic) throw new Error("no_mnemonic_for_wallet");
    return this.box.open(wallet.mnemonic, password);
  }

  async exportPrivateKey(walletId: string, password?: string): Promise<string> {
    const wallet = this.requireWallet(walletId);
    if (isHardwareKeyType(wallet.keyType)) throw new Error("hardware_wallet_private_key_never_leaves_device");
    return this.box.open(wallet.privateKey, password);
  }

  /**
   * Přešifruje tajemství současným počtem iterací (upgrade legacy profilu
   * z 3.2 po úspěšném odemčení). Vrací `true`, pokud se něco přešifrovalo.
   */
  async upgradeWalletEncryption(walletId: string, password?: string): Promise<boolean> {
    return this.runMutation([WALLET_KEY_PREFIX + walletId, STORAGE_KEY_WALLETS], async () => {
      const wallet = this.requireWallet(walletId);
      if (isHardwareKeyType(wallet.keyType)) return false;

      const secretKeyHex = await this.exportPrivateKey(walletId, password);
      const mnemonic = wallet.mnemonic ? await this.exportMnemonic(walletId, password) : null;

      const needsUpgrade =
        this.box.stale(wallet.privateKey) || (wallet.mnemonic !== null && this.box.stale(wallet.mnemonic));
      if (!needsUpgrade) return false;

      const next: Wallet = {
        ...wallet,
        privateKey: await this.box.reseal(secretKeyHex, password),
        mnemonic: mnemonic === null ? null : await this.box.reseal(mnemonic, password),
        updatedAt: new Date().toISOString(),
      };
      await this.saveWallet(next);
      return true;
    });
  }

  // ─── Zůstatek a historie (RPC port) ───────────────────────────────────

  async getBalance(address: string): Promise<number> {
    return this.requireRpc().getBalance(address);
  }

  async getBalanceBreakdown(address: string): Promise<WalletBalanceBreakdown> {
    return this.requireRpc().getBalanceBreakdown(address);
  }

  async getTransactionHistory(address: string, limit = 50): Promise<unknown[]> {
    const rpc = this.requireRpc();
    if (!rpc.getTransactionHistory) throw new Error("rpc_history_not_supported");
    return rpc.getTransactionHistory(address, limit);
  }

  // ─── Odeslání ─────────────────────────────────────────────────────────

  /**
   * Odešle ZION. UTXO model je primární; account ledger se použije **jen**
   * když adresa nemá žádné UTXO (premine wallety). Chyba „roztříštěná sada /
   * nedostatečný UTXO zůstatek“ se propaguje — nikdy se nemaskuje jako
   * „have 0“, protože by to poslalo uživatele hledat problém jinam.
   */
  async send(options: SendOptions): Promise<string> {
    const wallet = this.requireWallet(options.walletId);
    if (isHardwareKeyType(wallet.keyType)) {
      throw new Error("hardware_wallet_signing_not_supported");
    }
    const isQzionWallet = wallet.address.startsWith("zpq1");
    const targetOk =
      isValidZionAddress(options.toAddress) ||
      (options.toAddress.startsWith("zpq1m65") && isValidPqcAddress(options.toAddress, "mainnet"));
    if (!targetOk) throw new Error("invalid_recipient_address");

    const amountFlowers = resolveAmountFlowers(options);
    if (amountFlowers <= 0n) throw new Error("amount_must_be_positive");

    const rpc = this.requireRpc();

    if (isQzionWallet) {
      const secretJson = await this.exportPrivateKey(options.walletId, options.password);
      const secretWallet = walletFromSecretAuto(secretJson);
      try {
        if (secretWallet.scheme !== "qzion" || secretWallet.address !== wallet.address) {
          throw new Error("wallet_secret_mismatch");
        }
        const memoLen = options.memo ? new TextEncoder().encode(options.memo).length : 0;
        const inputCap = Math.max(1, maxHybridTxInputs(2, memoLen));
        const utxos = await rpc.fetchUtxosForAmount(wallet.address, amountFlowers, inputCap);
        if (utxos.length === 0) {
          throw new Error(`insufficient_balance: no spendable UTXOs for ${wallet.address}`);
        }
        const signed = buildAndSignHybrid({
          wallet: secretWallet,
          utxos: normalizeUtxos(utxos, wallet.address),
          to: options.toAddress,
          amount: amountFlowers,
          changeAddress: wallet.address,
          memo: options.memo,
        });
        return rpc.broadcastTransaction(transactionToRpcPayload(signed.transaction));
      } finally {
        secretWallet.wipe();
      }
    }

    const secretKeyHex = await this.exportPrivateKey(options.walletId, options.password);

    const memoLen = options.memo ? new TextEncoder().encode(options.memo).length : 0;
    const inputCap = Math.max(1, maxTxInputs(2, memoLen));

    const utxos = await rpc.fetchUtxosForAmount(wallet.address, amountFlowers, inputCap);
    if (utxos.length > 0) {
      const signed = buildAndSign({
        utxos: normalizeUtxos(utxos, wallet.address),
        to: options.toAddress,
        amount: amountFlowers,
        changeAddress: wallet.address,
        secretKeyHex,
        publicKeyHex: wallet.publicKey,
        memo: options.memo,
      });
      const payload: RpcTransaction = transactionToRpcPayload(signed.transaction);
      return rpc.broadcastTransaction(payload);
    }

    // Account model — jen když UTXO sada je prázdná. Výpadek RPC se musí
    // propagovat; náhradní nula by ho maskovala jako insufficient_balance.
    const breakdown = await rpc.getBalanceBreakdown(wallet.address);
    const accountFlowers = BigInt(breakdown.accountFlowers);
    const needed = amountFlowers + ACCOUNT_DEFAULT_FEE_FLOWERS;
    if (accountFlowers < needed) {
      const have = formatZion(accountFlowers);
      const account = formatZion(BigInt(breakdown.accountFlowers));
      const utxo = formatZion(BigInt(breakdown.utxoFlowers));
      throw new Error(
        `insufficient_balance: need ${formatZion(needed)} + fee ZION, have ${have} ZION ` +
          `(account: ${account} ZION, utxo: ${utxo} ZION)`,
      );
    }

    const accountTx: AccountTransaction = buildAccountTransaction({
      fromAddress: wallet.address,
      toAddress: options.toAddress,
      amountFlowers,
      secretKey: secretKeyHex,
      memo: options.memo,
    });
    return rpc.broadcastAccountTransaction(accountTx);
  }

  // ─── Interní ──────────────────────────────────────────────────────────

  private async buildSoftwareWallet(input: {
    name: string;
    password?: string;
    mnemonic: string | null;
    secretKeyHex: string;
    publicKeyHex: string;
    address: string;
    keyType?: string;
  }): Promise<WalletPublicView> {
    const now = new Date().toISOString();
    const wallet: Wallet = {
      id: generateWalletId(),
      name: input.name,
      address: input.address,
      publicKey: input.publicKeyHex,
      privateKey: await this.box.seal(input.secretKeyHex, input.password),
      mnemonic: input.mnemonic === null ? null : await this.box.seal(input.mnemonic, input.password),
      keyType: input.keyType ?? "ed25519",
      path: null,
      createdAt: now,
      updatedAt: now,
    };

    return this.runMutation(
      [WALLET_KEY_PREFIX + wallet.id, STORAGE_KEY_WALLETS, STORAGE_KEY_ACTIVE],
      async () => {
        await this.saveWallet(wallet);
        if (!this.activeWalletId) {
          this.activeWalletId = wallet.id;
          await this.storage.setItem(STORAGE_KEY_ACTIVE, wallet.id);
        }
        return toPublicView(wallet);
      },
    );
  }

  private requireWallet(id: string): Wallet {
    const wallet = this.wallets.get(id);
    if (!wallet) throw new Error("wallet_not_found");
    return wallet;
  }

  private requireRpc(): WalletRpcPort {
    if (!this.rpc) throw new Error("rpc_not_configured");
    return this.rpc;
  }

  /**
   * Sekvenčně provede mutaci nad snapshotem paměti i dotčených storage klíčů.
   * Při jakékoli chybě se stav vrátí; selhání rollbacku nezakryje původní
   * chybu, ale v paměti nikdy nezůstane „phantom“ wallet/aktivní id.
   */
  private async runMutation<T>(storageKeys: string[], mutation: () => Promise<T>): Promise<T> {
    const run = this.mutationTail.then(async () => {
      const storageSnapshot = new Map<string, string | null>();
      for (const key of new Set(storageKeys)) {
        storageSnapshot.set(key, await this.storage.getItem(key));
      }

      const walletsBefore = new Map(this.wallets);
      const activeBefore = this.activeWalletId;
      try {
        return await mutation();
      } catch (error) {
        this.wallets.clear();
        for (const [id, wallet] of walletsBefore) this.wallets.set(id, wallet);
        this.activeWalletId = activeBefore;
        try {
          await this.restoreStorage(storageSnapshot);
        } catch {
          // Původní storage chyba je pro volajícího důležitější než rollback.
        }
        throw error;
      }
    });

    // Odmítnutá mutace nesmí zablokovat další operace ve frontě.
    this.mutationTail = run.then(
      () => undefined,
      () => undefined,
    );
    return run;
  }

  private async restoreStorage(snapshot: ReadonlyMap<string, string | null>): Promise<void> {
    const errors: unknown[] = [];
    for (const [key, value] of [...snapshot.entries()].reverse()) {
      try {
        if (value === null) await this.storage.removeItem(key);
        else await this.storage.setItem(key, value);
      } catch (error) {
        errors.push(error);
      }
    }
    if (errors.length > 0) throw errors[0];
  }

  private async saveWallet(wallet: Wallet): Promise<void> {
    this.wallets.set(wallet.id, wallet);
    await this.storage.setItem(WALLET_KEY_PREFIX + wallet.id, JSON.stringify(wallet));
    await this.saveIndex();
  }

  private async saveIndex(): Promise<void> {
    await this.storage.setItem(STORAGE_KEY_WALLETS, JSON.stringify([...this.wallets.keys()]));
  }

  /** Heslo se vyžaduje jen u `PasswordSecretBox`; keychain režim ho nezná. */
  private assertPassword(password: string | undefined): void {
    if (this.box.passwordless) return;
    if (!password || password.length === 0) throw new Error("password_required");
  }
}

function parseIdIndex(json: string, errors: string[]): string[] {
  try {
    const parsed = JSON.parse(json);
    if (!Array.isArray(parsed)) throw new Error("shape");
    return parsed.filter((id): id is string => typeof id === "string" && id.length > 0);
  } catch {
    errors.push("index:corrupt");
    return [];
  }
}

/**
 * RPC adaptér může vrátit starý tvar (`txid`/`vout`). Normalizace je tady,
 * aby `buildAndSign` dostal jediný tvar a nespadl na `undefined`.
 */
function normalizeUtxos(utxos: WalletUtxo[], ownerAddress: string): Array<WalletUtxo & { address: string }> {
  return utxos.map((utxo) => {
    const raw = utxo as unknown as Record<string, unknown>;
    const txHash = String(raw.tx_hash ?? raw.txid ?? "");
    const index = Number(raw.output_index ?? raw.vout ?? 0);
    if (!/^[0-9a-f]{64}$/i.test(txHash)) throw new Error("rpc_utxo_missing_tx_hash");
    if (!Number.isInteger(index) || index < 0) throw new Error("rpc_utxo_invalid_index");
    return { tx_hash: txHash, output_index: index, amount: String(raw.amount ?? "0"), address: ownerAddress };
  });
}

function resolveAmountFlowers(options: SendOptions): bigint {
  if (options.amountFlowers !== undefined) {
    if (options.amountFlowers < 0n) throw new Error("amount_must_be_positive");
    return options.amountFlowers;
  }
  if (options.amountZion === undefined || !Number.isFinite(options.amountZion)) {
    throw new Error("amount_required");
  }
  if (options.amountZion < 0) throw new Error("amount_must_be_positive");
  return BigInt(Math.round(options.amountZion * Number(FLOWERS_PER_ZION)));
}

function formatZion(flowers: bigint): string {
  const whole = flowers / FLOWERS_PER_ZION;
  const rest = flowers % FLOWERS_PER_ZION;
  return `${whole}.${rest.toString().padStart(6, "0")}`;
}

function generateWalletId(): string {
  const suffix = Math.random().toString(36).slice(2, 9);
  return `w_${Date.now()}_${suffix}`;
}
