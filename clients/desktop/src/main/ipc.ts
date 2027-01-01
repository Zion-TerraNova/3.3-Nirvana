/**
 * IPC router (F9b–F9e). Mapuje kanály z `shared/contract.ts` na moduly.
 * Handler nemá přístup k oknu (renderer nemá node); vše prochází tudy.
 *
 * Peněženka (F9d): tajemství žije v OS keychainu (`WalletVault` = `WalletManager`
 * z `@zion/sdk` + `KeychainSecretBox`); pro CLI send se materializuje dočasný
 * soubor (mode 600, smaže se vždy). `confirmed`
 * z rendereru se v main znovu vynucuje — žádný „dialog fail → proceed“.
 *
 * Licence (F9e): klíč v keychainu + `validatedAt` na disku, takže offline
 * grace 30 dní přežije restart (skeleton měl stav jen v paměti).
 */

import { app, BrowserWindow, dialog, shell, session as electronSession } from 'electron';
import { existsSync, mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import {
  buildAndSign,
  buildAndSignHybrid,
  buildAndSignHybridConsolidation,
  isQzionAddress,
  maxHybridTxInputs,
  maxTxInputs,
  transactionToRpcPayload,
  walletFromSecretAuto,
} from '@zion/sdk';
import { IPC, type EditionConfig } from '../shared/contract';
import { MinerSupervisor, reapForeignMiners } from '../mining/supervisor';
import { MiningOrchestrator, type MiningConfig } from '../mining/orchestrator';
import type { GpuDevice, HardwareProfile } from '../mining/gpu-probe';
import { formatHashrate, acceptRate, type MinerSnapshot } from '../mining/stats';
import { planNeedMib, gpuHealth } from '../mining/vram';
import { WalletVault } from '../wallet/vault';
import { describeSendError } from '../wallet/send-error';
import { ZisLoginCoordinator } from '../wallet/zis-login';
import { ZisSessionStore, sessionCookieHeader } from '../wallet/session';
import {
  walletConsolidate,
  nodeCliRunnerAsync,
  nodeStdinCliRunner,
  withTempWalletFile,
} from '../wallet/cli';
import { decideUpdate, feedHeaders, feedUrl, type UpdateCandidate } from '../update/flow';
import {
  FileLicenceStore,
  graceEndsAt,
  inLicenceGrace,
  looksLikeLicenceKey,
  maskLicenceKey,
  normalizeLicenceKey,
  type LicenceState,
} from '../update/licence-store';
import type { LocalNode } from '../node/local-node';
import { readTelemetry } from '../telemetry';
import type { SettingsStore } from '../settings/store';
import { fetchPoolInfo, fetchMinerPoolInfo } from '../pool/api';
import { fetchQtcDetail, fetchPrlDetail, qtcSend } from '../coins/native';
import { aiChat, aiChatAvailable } from '../ai/chat';
import type { ShareEvent } from '../mining/share-events';
import { isDesktopTheme, planBridgeStart, type DesktopTheme } from '@zion/desktop-bridge';
import { buildBridgeState } from './engine-bridge';
import { APP_WINDOW_HOSTS, normalizeNativeTab } from './engine-window-policy';

export interface RouterContext {
  edition: EditionConfig;
  miner: MinerSupervisor;
  mining: MiningOrchestrator;
  wallets: WalletVault;
  session?: ZisSessionStore;
  zisUrl?: string;
  rpcUrl?: string;
  licence: FileLicenceStore;
  /** Cesta k `zion` CLI v resources (send/consolidate). */
  cliPath: string;
  /** Cesta k `derive_addr` (nativní QTC/PRL adresy z mnemonicu). */
  deriveAddrPath?: string;
  /** Uživatelská nastavení (spouštění, tray, kanál aktualizací). */
  settings: SettingsStore;
  /** RPC pro CLI ve tvaru host:port (ne URL). */
  cliRpc: string;
  licenceState: { current: LicenceState };
  /** Cache posledního snapshotu mineru (plní ji main každé 2 s). */
  snapshot: { current: MinerSnapshot };
  /** Poslední HW profil (plní main při startu / na vyžádání). */
  hardware: { current: HardwareProfile | null };
  /** Přeprobí HW profil (main dodá implementaci s reálným minerem). */
  probeHardware: () => Promise<HardwareProfile | null>;
  /** Volitelný lokální node (VIP). */
  node?: LocalNode;
  /** Otevře logy (adresář). */
  logsDir: string;
  /** Ring buffer logů pro UI (main ho plní). */
  logs: { tail: (limit?: number) => string[] };
  /** Ring buffer share/block událostí z miner stdout (main ho plní). */
  shares?: { tail: (limit?: number) => ShareEvent[] };
  /** Zápis do logu appky (main dodá `logLine`). */
  log: (line: string) => void;
  /** Update: stáhne/instaluje (main dodá electron-updater). */
  update?: {
    check: () => Promise<{ success: boolean; info?: unknown; error?: string }>;
    download: () => Promise<{ success: boolean; error?: string }>;
    install: () => Promise<{ success: boolean; error?: string }>;
  };
  version: string;
  /** Most ZionEngine: otevře/zviditelní nativní panel na daném tabu (main dodá). */
  openNativePanel?: (tab?: string) => Promise<{ success: boolean }>;
  /** Most ZionEngine: přepne hlavní okno zpět na apex ZionEngine (main dodá). */
  showZionEngine?: (retry?: boolean) => Promise<{ success: boolean }>;
  /** Most ZionEngine: po změně motivu v main (main pošle událost oknům). */
  onThemeChanged?: (theme: DesktopTheme) => void;
}

type Handler = (payload: unknown) => Promise<unknown> | unknown;

const rpcArg = (ctx: RouterContext): string => ctx.cliRpc;

/**
 * Zůstatek přes RPC (`getUtxos` s `limit:0`), ne přes CLI.
 *
 * `zion wallet balance` vyžaduje `--chain zion-l1 --address …` a **nemá**
 * `--rpc` (volá 127.0.0.1:9445) — na desktopu proto vždy selhal. `getUtxos`
 * vrací `total_amount` ve flowers (1 ZION = 1e6) a `total_count`.
 */
async function balanceViaRpc(
  ctx: RouterContext,
  address: string,
): Promise<{ ok: boolean; balanceZion?: number; flowers?: number; utxos?: number; error?: string }> {
  const url = ctx.edition.defaultRpc;
  try {
    const res = await fetch(url, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({
        jsonrpc: '2.0',
        id: 1,
        method: 'getUtxos',
        params: { address, limit: 0 },
      }),
      signal: AbortSignal.timeout(12_000),
    });
    if (!res.ok) return { ok: false, error: `RPC ${res.status}` };
    const body = (await res.json()) as {
      result?: { total_amount?: string | number; total_count?: number };
      error?: { message?: string };
    };
    if (body.error) return { ok: false, error: body.error.message ?? 'RPC error' };
    const flowers = Number(body.result?.total_amount ?? 0);
    if (!Number.isFinite(flowers)) return { ok: false, error: 'RPC nevrátil částku' };
    return {
      ok: true,
      flowers,
      balanceZion: flowers / 1_000_000,
      utxos: body.result?.total_count ?? 0,
    };
  } catch (error) {
    return { ok: false, error: `RPC nedostupné: ${String(error)}` };
  }
}

/**
 * Obecný JSON-RPC POST na veřejné RPC (`defaultRpc`) — pro `getTransactionHistory`
 * a `getTransaction`. Vrací `result` nebo `{error}`; nikdy nehází.
 */
async function rpcCall(
  ctx: RouterContext,
  method: string,
  params: Record<string, unknown>,
  timeoutMs = 12_000,
): Promise<{ ok: boolean; result?: unknown; error?: string }> {
  try {
    const res = await fetch(ctx.edition.defaultRpc, {
      method: 'POST',
      headers: { 'content-type': 'application/json', accept: 'application/json' },
      body: JSON.stringify({ jsonrpc: '2.0', id: 1, method, params }),
      signal: AbortSignal.timeout(timeoutMs),
    });
    if (!res.ok) return { ok: false, error: `RPC ${res.status}` };
    const body = (await res.json()) as { result?: unknown; error?: { message?: string } };
    if (body.error) return { ok: false, error: body.error.message ?? 'RPC error' };
    return { ok: true, result: body.result };
  } catch (error) {
    return { ok: false, error: `RPC nedostupné: ${String(error)}` };
  }
}

/** Adresář pro dočasné wallet soubory (`userData/tmp`, mode 700). */
function tempWalletDir(): string {
  const dir = join(userDataDir(), 'tmp');
  try {
    mkdirSync(dir, { recursive: true, mode: 0o700 });
  } catch {
    /* fallback na výchozí */
  }
  return dir;
}

/** Jednorázový úklid zbytků po pádu (složky `zion-wallet-*` v tmp). */
export function sweepTempWallets(): void {
  try {
    const dir = tempWalletDir();
    const { readdirSync, rmSync, statSync } = require('node:fs') as typeof import('node:fs');
    for (const name of readdirSync(dir)) {
      if (!name.startsWith('zion-wallet-')) continue;
      const p = join(dir, name);
      try {
        if (Date.now() - statSync(p).mtimeMs > 60_000) rmSync(p, { recursive: true, force: true });
      } catch {
        /* soubor mezitím pryč */
      }
    }
  } catch {
    /* úklid není kritický */
  }
}

/** Za CLI pošle peněženku z keychainu (dočasný soubor, vždy smazán). */
async function withWalletFile<T>(
  ctx: RouterContext,
  id: string,
  fn: (walletFile: string) => Promise<T> | T,
): Promise<T> {
  const pair = await ctx.wallets.keypair(id);
  return withTempWalletFile(pair.address, pair.publicKey, pair.secretKey, (file) => fn(file), tempWalletDir());
}

interface DesktopSpendableUtxo {
  tx_hash: string;
  output_index: number;
  amount: string;
}

/** Načte spendable UTXO stránkovaně přes RPC (společné pro legacy i QZION send). */
async function fetchSpendableUtxos(
  ctx: RouterContext,
  address: string,
  maxUtxos = 500,
): Promise<{ ok: true; utxos: DesktopSpendableUtxo[] } | { ok: false; error: string }> {
  const utxos: DesktopSpendableUtxo[] = [];
  let offset = 0;
  while (utxos.length < maxUtxos) {
    const res = await rpcCall(ctx, 'getUtxos', { address, limit: 200, offset }, 15_000);
    if (!res.ok) return { ok: false, error: res.error ?? 'RPC error' };
    const result = res.result as
      | { utxos?: Array<{ tx_hash?: unknown; output_index?: unknown; amount?: unknown }> }
      | undefined;
    const page = Array.isArray(result?.utxos) ? result.utxos : [];
    for (const u of page) {
      if (
        typeof u.tx_hash === 'string' &&
        Number.isInteger(u.output_index) &&
        (typeof u.amount === 'string' || typeof u.amount === 'number')
      ) {
        utxos.push({
          tx_hash: u.tx_hash,
          output_index: u.output_index as number,
          amount: String(u.amount),
        });
      }
    }
    if (page.length < 200) break;
    offset += page.length;
  }
  return { ok: true, utxos };
}

/** Odešle podepsanou UTXO tx do L1 RPC; `accepted:true` + `tx_id` je důkaz. */
async function submitSignedUtxo(
  ctx: RouterContext,
  transaction: ReturnType<typeof buildAndSign>['transaction'],
): Promise<{ ok: true; txId: string } | { ok: false; txId: string | null; error: string }> {
  const submit = await rpcCall(
    ctx,
    'submitUtxoTransaction',
    { transaction: transactionToRpcPayload(transaction) },
    60_000,
  );
  if (!submit.ok) return { ok: false, txId: null, error: submit.error ?? 'RPC error' };
  const result = submit.result as
    | { accepted?: boolean; tx_id?: string; error?: { message?: string } | string }
    | undefined;
  if (!result?.accepted) {
    const reason =
      typeof result?.error === 'string'
        ? result.error
        : result?.error?.message ?? 'broadcast not accepted';
    return { ok: false, txId: result?.tx_id ?? null, error: reason };
  }
  if (!result.tx_id) return { ok: false, txId: null, error: 'broadcast unproven (no tx id)' };
  return { ok: true, txId: result.tx_id };
}

/** Whosty, které smí klient otevřít ve svém okně (nic jiného). */
// APP_WINDOW_HOSTS je sdílený s navigační politikou hlavního okna (engine-window-policy.ts).

/** Otevřená okna držíme, aby je GC nezavřel. */
const appWindows: BrowserWindow[] = [];

/**
 * Přihlášení do oken klienta: ZIS token držíme v keychainu, ale webové appky
 * čtou cookie `zion_session`. Bez tohoto by se Market/OASIS/Nirvana otevřely
 * nepřihlášené a uživatel by se přihlašoval dvakrát.
 *
 * Cookie se nastavuje na `.zionterranova.com` (platí pro všechny subdomény),
 * `httpOnly` + `secure`; hodnota nikdy nejde do rendereru.
 */
export async function injectZisCookie(token: string | null): Promise<void> {
  if (!token) return;
  try {
    await electronSession.defaultSession.cookies.set({
      url: 'https://app.zionterranova.com',
      name: 'zion_session',
      value: token,
      domain: '.zionterranova.com',
      path: '/',
      secure: true,
      httpOnly: true,
      sameSite: 'lax',
      expirationDate: Math.floor(Date.now() / 1000) + 30 * 24 * 3600,
    });
  } catch {
    // Cookie je nadstavba — okno se musí otevřít i bez ní (nepřihlášené).
  }
}

export function openAppWindow(rawUrl: string, zisToken: string | null): { success: boolean; error?: string } {
  let url: URL;
  try {
    url = new URL(rawUrl);
  } catch {
    return { success: false, error: 'neplatná URL' };
  }
  if (url.protocol !== 'https:' || !APP_WINDOW_HOSTS.has(url.hostname)) {
    return { success: false, error: `doména ${url.hostname} není povolená` };
  }
  const engineTitle =
    url.hostname === 'oasis.zionterranova.com'
      ? url.pathname.startsWith('/nirvana')
        ? 'ZionEngine · Nirvana'
        : url.pathname.startsWith('/oasis') || url.pathname.startsWith('/world/')
          ? 'ZionEngine · OASIS'
          : 'ZionEngine · Endurance'
      : url.hostname;
  const win = new BrowserWindow({
    width: 1280,
    height: 820,
    title: engineTitle,
    backgroundColor: '#101C2B',
    autoHideMenuBar: true,
    webPreferences: { nodeIntegration: false, contextIsolation: true, sandbox: true },
  });
  // Přihlášení z keychainu → cookie pro tenhle okno (a všechny další).
  void injectZisCookie(zisToken).finally(() => {
    if (!win.isDestroyed()) void win.loadURL(url.toString());
  });
  appWindows.push(win);
  win.on('closed', () => {
    const i = appWindows.indexOf(win);
    if (i >= 0) appWindows.splice(i, 1);
  });
  return { success: true };
}

export function buildRouter(ctx: RouterContext): Record<string, Handler> {
  const routes: Record<string, Handler> = {
    [IPC.configGet]: () => ({
      edition: ctx.edition.edition,
      productName: ctx.edition.productName,
      simplifiedUi: ctx.edition.simplifiedUi,
      profitRouter: ctx.edition.profitRouter,
      updateChannel: ctx.edition.updateChannel,
      boostCoins: ctx.edition.boostCoins,
      defaultPool: ctx.edition.defaultPool,
      defaultRpc: ctx.edition.defaultRpc,
      version: ctx.version,
      mining: ctx.mining.currentState,
      miningConfig: ctx.mining.currentConfig(),
      licence: {
        masked: maskLicenceKey(ctx.licenceState.current.key),
        valid: ctx.licenceState.current.valid,
        graceEndsAt: graceEndsAt(ctx.licenceState.current),
      },
    }),

    [IPC.configSave]: async (payload: unknown) => {
      // Public = zero-config: těžební config je uzamčená (UI to ani nevidí,
      // tohle je pojistka proti craftnutému IPC).
      if (ctx.edition.edition === 'public') {
        return { success: true, applied: 'saved' };
      }
      const patch = (payload ?? {}) as Partial<MiningConfig>;
      return ctx.mining.applyMiningConfig(patch);
    },

    /* ── mining (F9c) ── */
    [IPC.miningStart]: async (payload: unknown) => {
      const rawPatch = (payload ?? {}) as Partial<MiningConfig>;
      // Public bere jen payout adresu — pool/streamy/threads/backend
      // jsou vynucené edicí (zero-config, liquidity na jednom poolu).
      const patch =
        ctx.edition.edition === 'public' ? {} : rawPatch;
      // Peněženka musí existovat dřív, než miner dostane payout adresu.
      // Výjimka = rig režim po migraci: starý šifrovaný vault nejde přečíst,
      // ale těžba potřebuje jen payout adresu (žádný privkey v klientu).
      const wallets = ctx.wallets.list();
      const current = ctx.mining.currentConfig();
      const payout = wallets[0]?.address ?? current.walletAddress;
      if (!payout) return { success: false, error: 'nejdřív vytvoř nebo importuj peněženku' };
      if (!wallets.length && current.rigMode !== true) {
        return { success: false, error: 'nejdřív vytvoř nebo importuj peněženku' };
      }
      const merged = { walletAddress: payout, ...patch };
      if (!isQzionAddress(merged.walletAddress ?? '')) {
        return { success: false, error: 'payout adresa není platná zion1 / zpq1m65 adresa' };
      }
      // Jeden miner na stroj: uklidit cizí procesy (jinak si rozbijí VRAM).
      const reaped = await reapForeignMiners(true);
      if (reaped.length > 0) {
        ctx.log(`[reaper] ukončeny cizí minery: ${reaped.map((p) => p.pid).join(', ')}`);
      }
      return ctx.mining.start(merged);
    },
    [IPC.miningConfigApply]: async (payload: unknown) => {
      // Public: žádné změny configu — konfigurace je vynucená edicí.
      if (ctx.edition.edition === 'public') {
        return { success: true, applied: 'saved' };
      }
      const patch = (payload ?? {}) as Partial<MiningConfig>;
      // Hot-swap nesmí spadnout na prázdnou payout adresu (defaults vznikly
      // dřív, než uživatel vytvořil peněženku).
      const wallet = ctx.wallets.list()[0];
      if (wallet && !patch.walletAddress) patch.walletAddress = wallet.address;
      return ctx.mining.applyMiningConfig(patch);
    },
    [IPC.miningStop]: async () => ctx.mining.stop(),

    /* ── Zúžený most pro ZionEngine (window.zionMiner, D-103) ── */
    [IPC.engineStateGet]: async () => {
      try {
        await ctx.wallets.ensure();
      } catch {
        /* vault může chybět — stav mostu se vrátí i tak */
      }
      return buildBridgeState(ctx);
    },
    [IPC.engineStartMining]: async (payload: unknown) => {
      const reqWallet = (payload as { walletAddress?: unknown } | undefined)?.walletAddress;
      try {
        await ctx.wallets.ensure();
      } catch {
        /* pokračujeme s cache list() */
      }
      const vault = ctx.wallets.list().map((w) => w.address);
      const current = ctx.mining.currentConfig();
      const plan = planBridgeStart({
        requestedWallet: typeof reqWallet === 'string' ? reqWallet : undefined,
        edition: ctx.edition.edition,
        vaultAddresses: vault,
        currentWallet: current.walletAddress ?? '',
      });
      if (plan.action === 'error') {
        return { success: false, code: plan.code, error: plan.message };
      }
      const targetAddress = typeof plan.payload.walletAddress === 'string' ? plan.payload.walletAddress : undefined;
      // Autoritativní bech32/base32 checksum kontrola v main, ne jen UI prefiltr.
      if (targetAddress && !isQzionAddress(targetAddress)) {
        return { success: false, code: 'INVALID_WALLET', error: 'payout adresa není platná zion1 / zpq1m65 adresa' };
      }
      if (plan.needsConfirm && plan.confirmAddress) {
        const answer = await dialog.showMessageBox({
          type: 'warning',
          buttons: ['Těžit na tuto adresu', 'Zrušit'],
          defaultId: 1,
          cancelId: 1,
          title: 'Změna výplatní adresy těžby',
          message: 'Použít pro těžební odměny novou adresu?',
          detail: `${plan.confirmAddress}\n\nAdresu zadal webový pohled ZionEngine. Ověř ji znak po znaku — bez potvrzení se payout nezmění.`,
        });
        if (answer.response !== 0) {
          return { success: false, code: 'CANCELLED', error: 'změna payout adresy zrušena uživatelem' };
        }
      }
      // Volá přesně stávající nativní miningStart cestu (reaper, config lock, orchestrator).
      const res = (await routes[IPC.miningStart]!(plan.payload)) as { success?: boolean; error?: string };
      return {
        success: res?.success === true,
        error: res?.error,
        code: res?.success ? undefined : 'START_FAILED',
        walletAddress: ctx.mining.currentConfig().walletAddress,
      };
    },
    [IPC.engineStopMining]: async () => ctx.mining.stop(),
    [IPC.engineOpenNative]: (payload: unknown) => {
      const tab = normalizeNativeTab((payload as { tab?: unknown } | undefined)?.tab);
      return ctx.openNativePanel ? ctx.openNativePanel(tab) : { success: false };
    },
    [IPC.engineBackToEngine]: async () =>
      ctx.showZionEngine ? ctx.showZionEngine(false) : { success: false },
    [IPC.engineRetry]: async () => ctx.showZionEngine ? ctx.showZionEngine(true) : { success: false },
    [IPC.engineThemeSet]: (payload: unknown) => {
      const theme = (payload as { theme?: unknown } | undefined)?.theme;
      if (!isDesktopTheme(theme)) {
        const cur = ctx.settings.load().theme;
        return { theme: isDesktopTheme(cur) ? cur : 'dark' };
      }
      const saved = ctx.settings.save({ theme });
      ctx.onThemeChanged?.(saved.theme);
      return { theme: saved.theme };
    },

    [IPC.statsGet]: async () => {
      const snap = ctx.snapshot.current;
      return {
        ...snap,
        totalHashrateLabel: formatHashrate(snap.totalHashrate),
        acceptRate: acceptRate(snap),
        state: ctx.mining.currentState,
      };
    },

    [IPC.gpuInfo]: async (payload: unknown) => {
      const force = (payload as { force?: boolean } | undefined)?.force === true;
      if (!ctx.hardware.current || force) await ctx.probeHardware();
      const hw = ctx.hardware.current;
      const health = await gpuHealth();
      // `probeHardware()` enumeruje kartu, kterou používá miner (často jen
      // NVIDIA/CUDA). Doplň AMD z SRBMiner telemetrie, aby UI vidělo obě karty
      // — stejně jako referenční 3.2 agent.
      const telemetry = await readTelemetry();
      const devices = [...(hw?.devices ?? [])];
      for (const g of telemetry.gpus) {
        if (devices.some((d) => d.name.toLowerCase() === g.name.toLowerCase())) continue;
        devices.push({
          index: g.index,
          name: g.name,
          backend: 'amdgpu',
          cus: 0,
          mhz: g.clockMhz ?? 0,
          vramMb: g.memTotalMb ?? 0,
        });
        if (!health.some((h) => h.index === g.index)) {
          health.push({ index: g.index, tempC: g.tempC, utilizationPct: g.utilPct });
        }
      }
      const profile = hw ? { ...hw, devices } : hw;
      return {
        profile,
        health,
        devices,
        planNeedMib: planNeedMib(['QTU']),
      };
    },
    [IPC.gpuDevices]: async () => (ctx.hardware.current?.devices ?? []) as GpuDevice[],
    [IPC.gpuBenchmark]: async () => ({
      success: false,
      error: 'benchmark není v této verzi zapnutý (použij hash rate z běžícího mineru)',
    }),

    /* ── peněženka (F9d) — seed/tajemství do rendereru jen na vyžádání ── */
    [IPC.walletList]: async () => {
      await ctx.wallets.ensure();
      return ctx.wallets.list();
    },
    [IPC.walletGenerate]: async (payload: unknown) => {
      const { label } = (payload ?? {}) as { label?: string };
      return ctx.wallets.create(label ?? '');
    },
    [IPC.walletImport]: async (payload: unknown) => {
      const { label, mnemonic, secretKey } = (payload ?? {}) as {
        label?: string;
        mnemonic?: string;
        secretKey?: string;
      };
      return mnemonic
        ? ctx.wallets.importFromMnemonic(label ?? '', mnemonic)
        : ctx.wallets.importFromSecretKey(label ?? '', secretKey ?? '');
    },
    [IPC.walletRevealSeed]: async (payload: unknown) => {
      const { id, confirmed } = (payload ?? {}) as { id?: string; confirmed?: boolean };
      if (!id) return { success: false, error: 'id required' };
      if (confirmed !== true) {
        const answer = await dialog.showMessageBox({
          type: 'warning',
          buttons: ['Zobrazit', 'Zrušit'],
          defaultId: 1,
          cancelId: 1,
          title: 'Zobrazit obnovovací frázi?',
          message: 'Na obrazovce se objeví tvá obnovovací fráze (seed).',
          detail:
            'Kdokoli, kdo ji uvidí, může utratit všechny prostředky. Nikdy ji nefoť ani neposílej.',
        });
        if (answer.response !== 0) return { success: false, error: 'zrušeno' };
      }
      return { success: true, secret: await ctx.wallets.revealSeed(id) };
    },
    [IPC.walletBalance]: async (payload: unknown) => {
      const { id } = (payload ?? {}) as { id?: string };
      if (!id) return { ok: false, error: 'id required' };
      await ctx.wallets.ensure();
      const record = ctx.wallets.list().find((w) => w.id === id);
      if (!record) return { ok: false, error: 'peněženka nenalezena' };
      return balanceViaRpc(ctx, record.address);
    },
    [IPC.walletQr]: async (payload: unknown) => {
      const { id } = (payload ?? {}) as { id?: string };
      await ctx.wallets.ensure();
      const record = ctx.wallets.list().find((w) => w.id === id);
      if (!record) return { success: false, error: 'peněženka nenalezena' };
      try {
        // eslint-disable-next-line @typescript-eslint/no-require-imports
        const QR = require('qrcode') as {
          toDataURL: (
            text: string,
            opts?: Record<string, unknown>,
          ) => Promise<string>;
        };
        const dataUrl = await QR.toDataURL(record.address, {
          width: 240,
          margin: 1,
          color: { dark: '#0A1824', light: '#F0E1BE' },
        });
        return { success: true, dataUrl, address: record.address };
      } catch (error) {
        return { success: false, error: String(error) };
      }
    },
    [IPC.walletBackup]: async (payload: unknown) => {
      const { id } = (payload ?? {}) as { id?: string };
      if (!id) return { success: false, error: 'id required' };
      await ctx.wallets.ensure();
      const record = ctx.wallets.list().find((w) => w.id === id);
      if (!record) return { success: false, error: 'peněženka nenalezena' };
      const confirm = await dialog.showMessageBox({
        type: 'warning',
        buttons: ['Uložit záložní soubor', 'Zrušit'],
        defaultId: 1,
        cancelId: 1,
        title: 'Záloha peněženky',
        message: 'Uložit obnovovací frázi do souboru?',
        detail:
          'Soubor bude obsahovat frázi v otevřeném textu (práva 600). Ulož ho mimo počítač, nejlépe na šifrovaný disk.',
      });
      if (confirm.response !== 0) return { success: false, error: 'zrušeno' };

      const save = await dialog.showSaveDialog({
        title: 'Uložit zálohu peněženky',
        defaultPath: `zion-wallet-${(record.label || 'wallet').replace(/[^a-zA-Z0-9-_]/g, '-')}.txt`,
        filters: [{ name: 'Text', extensions: ['txt'] }],
      });
      if (save.canceled || !save.filePath) return { success: false, error: 'zrušeno' };

      const secret = await ctx.wallets.revealSeed(id);
      const body = [
        'ZION TerraNova — záloha peněženky',
        `Vytvořeno: ${new Date().toISOString()}`,
        `Název: ${record.label || 'peněženka'}`,
        `Adresa: ${record.address}`,
        '',
        'Obnovovací fráze (12–24 slov):',
        secret,
        '',
        '⚠️ Tento soubor obsahuje tajemství v otevřeném textu.',
        'Kdokoli s ním může utratit prostředky. Nikdy ho nesdílej.',
        'Pro obnovu: aplikace → Peněženka → Importovat frázi.',
        '',
      ].join('\n');
      const target = save.filePath;
      if (!target) return { success: false, error: 'zrušeno' };
      try {
        writeFileSync(target, body, { mode: 0o600 });
        return { success: true, path: target };
      } catch (error) {
        return { success: false, error: String(error) };
      }
    },
    [IPC.walletSend]: async (payload: unknown) => {
      const { id, to, amount, memo, confirmed } = (payload ?? {}) as {
        id?: string;
        to?: string;
        amount?: number;
        memo?: string;
        confirmed?: boolean;
      };
      if (!id || !to || !amount) return { sent: false, txId: null, error: 'id, to, amount required' };
      await ctx.wallets.ensure();
      const record = ctx.wallets.list().find((w) => w.id === id);
      if (!record) return { sent: false, txId: null, error: 'peněženka nenalezena' };
      if (confirmed !== true) return { sent: false, txId: null, error: 'not confirmed by user' };
      if (!Number.isFinite(amount) || amount <= 0) {
        return { sent: false, txId: null, error: 'amount must be a positive number' };
      }
      const target = to.trim();
      if (!isQzionAddress(target)) {
        return { sent: false, txId: null, error: 'invalid recipient address' };
      }
      let secretWallet: ReturnType<typeof walletFromSecretAuto> | null = null;
      let legacyPair: { address: string; publicKey: string; secretKey: string } | null = null;
      try {
        if (record.address.startsWith('zpq1')) {
          const seed = await ctx.wallets.revealSeed(id);
          secretWallet = walletFromSecretAuto(seed);
          if (secretWallet.scheme !== 'qzion' || secretWallet.address !== record.address) {
            secretWallet.wipe();
            return { sent: false, txId: null, error: 'wallet_secret_mismatch' };
          }
        } else {
          // Legacy wallets derive the raw Ed25519 keypair from the stored
          // secret (works for 12-word, historical 24-word legacy and raw hex).
          legacyPair = await ctx.wallets.keypair(id);
          if (legacyPair.address !== record.address) {
            return { sent: false, txId: null, error: 'wallet_secret_mismatch' };
          }
        }
      } catch (error) {
        secretWallet?.wipe();
        return { sent: false, txId: null, error: `peněženka: ${String(error)}` };
      }
      let utxos: DesktopSpendableUtxo[] = [];
      try {
        const fetched = await fetchSpendableUtxos(ctx, record.address);
        if (!fetched.ok) return { sent: false, txId: null, error: fetched.error };
        utxos = fetched.utxos;
        if (utxos.length === 0) {
          return { sent: false, txId: null, error: 'no spendable UTXOs for this wallet' };
        }
        const amountFlowers = BigInt(Math.round(amount * 1_000_000));
        const built = secretWallet
          ? buildAndSignHybrid({
              wallet: secretWallet,
              utxos: fetched.utxos,
              to: target,
              amount: amountFlowers,
              changeAddress: record.address,
              memo: memo?.trim() || undefined,
            })
          : buildAndSign({
              utxos: fetched.utxos,
              to: target,
              amount: amountFlowers,
              changeAddress: record.address,
              secretKeyHex: legacyPair!.secretKey,
              publicKeyHex: legacyPair!.publicKey,
              memo: memo?.trim() || undefined,
            });
        const submitted = await submitSignedUtxo(ctx, built.transaction);
        if (!submitted.ok) {
          return { sent: false, txId: submitted.txId, error: submitted.error };
        }
        return { sent: true, txId: submitted.txId };
      } catch (error) {
        const memoBytes = Buffer.byteLength(memo?.trim() ?? '', 'utf8');
        const maxInputs = secretWallet ? maxHybridTxInputs(2, memoBytes) : maxTxInputs(2, memoBytes);
        return { sent: false, txId: null, error: describeSendError(error, utxos, maxInputs) };
      } finally {
        secretWallet?.wipe();
      }
    },
    [IPC.walletConsolidate]: async (payload: unknown) => {
      const { id, rounds, confirmed } = (payload ?? {}) as {
        id?: string;
        rounds?: number;
        confirmed?: boolean;
      };
      if (!id) return { sent: false, txId: null, error: 'id required' };
      await ctx.wallets.ensure();
      const record = ctx.wallets.list().find((w) => w.id === id);
      if (!record) return { sent: false, txId: null, error: 'peněženka nenalezena' };
      if (record.address.startsWith('zpq1')) {
        if (confirmed !== true) return { sent: false, txId: null, error: 'not confirmed by user' };
        let seed: string;
        try {
          seed = await ctx.wallets.revealSeed(id);
        } catch (error) {
          return { sent: false, txId: null, error: `peněženka: ${String(error)}` };
        }
        const secretWallet = walletFromSecretAuto(seed);
        try {
          if (secretWallet.scheme !== 'qzion' || secretWallet.address !== record.address) {
            return { sent: false, txId: null, error: 'wallet_secret_mismatch' };
          }
          const fetched = await fetchSpendableUtxos(ctx, record.address);
          if (!fetched.ok) return { sent: false, txId: null, error: fetched.error };
          if (fetched.utxos.length <= 1) {
            return { sent: false, txId: null, error: 'nothing to consolidate (wallet has ≤1 UTXO)' };
          }
          const sorted = fetched.utxos
            .map((utxo) => ({ ...utxo, amountBig: BigInt(utxo.amount) }))
            .filter((utxo) => utxo.amountBig > 0n)
            .sort((a, b) => (a.amountBig === b.amountBig ? 0 : a.amountBig > b.amountBig ? -1 : 1));
          const maxInputs = Math.max(2, maxHybridTxInputs(1, 'CONSOLIDATE'.length));
          const maxRounds = Math.min(Math.max(1, Math.floor(rounds ?? 20)), 50);
          let cursor = 0;
          let lastTxId: string | null = null;
          let broadcast = 0;
          for (let round = 1; round <= maxRounds; round++) {
            const batch = sorted.slice(cursor, cursor + maxInputs);
            cursor += batch.length;
            if (batch.length < 2) break;
            let built: ReturnType<typeof buildAndSignHybridConsolidation>;
            try {
              built = buildAndSignHybridConsolidation({
                wallet: secretWallet,
                utxos: batch.map(({ tx_hash, output_index, amount }) => ({ tx_hash, output_index, amount })),
                maxInputs: batch.length,
                memo: 'CONSOLIDATE',
              });
            } catch (error) {
              if (broadcast > 0) break;
              return { sent: false, txId: null, error: `consolidation failed: ${String(error)}` };
            }
            const submitted = await submitSignedUtxo(ctx, built.transaction);
            if (!submitted.ok) {
              return { sent: broadcast > 0, txId: lastTxId ?? submitted.txId, error: submitted.error };
            }
            lastTxId = submitted.txId;
            broadcast += 1;
          }
          if (!lastTxId) {
            return { sent: false, txId: null, error: 'no consolidation transaction was broadcast (dust or ≤1 UTXO)' };
          }
          return { sent: true, txId: lastTxId };
        } catch (error) {
          return { sent: false, txId: null, error: `consolidation failed: ${String(error)}` };
        } finally {
          secretWallet.wipe();
        }
      }
      const runner = nodeCliRunnerAsync(ctx.cliPath);
      return withWalletFile(ctx, id, (file) =>
        walletConsolidate(runner, {
          cliPath: ctx.cliPath,
          walletFile: file,
          rounds,
          rpc: rpcArg(ctx),
          confirmed: confirmed === true,
        }),
      );
    },
    [IPC.addressValidate]: (payload: unknown) => {
      const { address } = (payload ?? {}) as { address?: string };
      return { valid: Boolean(address && isQzionAddress(address)) };
    },

    /* ── historie transakcí a lookup (veřejné RPC) ── */
    [IPC.walletHistory]: async (payload: unknown) => {
      const { id, limit } = (payload ?? {}) as { id?: string; limit?: number };
      if (!id) return { ok: false, error: 'id required' };
      await ctx.wallets.ensure();
      const record = ctx.wallets.list().find((w) => w.id === id);
      if (!record) return { ok: false, error: 'peněženka nenalezena' };
      const res = await rpcCall(ctx, 'getTransactionHistory', {
        address: record.address,
        limit: Math.min(Math.max(1, limit ?? 50), 200),
      });
      if (!res.ok) return { ok: false, error: res.error };
      return { ok: true, result: res.result };
    },
    [IPC.walletTx]: async (payload: unknown) => {
      const { txid } = (payload ?? {}) as { txid?: string };
      if (!txid) return { ok: false, error: 'txid required' };
      const res = await rpcCall(ctx, 'getTransaction', { txid });
      if (!res.ok) return { ok: false, error: res.error };
      return { ok: true, result: res.result };
    },

    /* ── nativní sítě: QTC/PRL detail + QTC send ── */
    [IPC.coinQtcDetail]: async (payload: unknown) => {
      const { address } = (payload ?? {}) as { address?: string };
      if (!address) return { ok: false, error: 'address required' };
      return fetchQtcDetail(address);
    },
    [IPC.coinPrlDetail]: async (payload: unknown) => {
      const { address } = (payload ?? {}) as { address?: string };
      if (!address) return { ok: false, error: 'address required' };
      return fetchPrlDetail(address);
    },
    [IPC.coinQtcSend]: async (payload: unknown) => {
      const { id, to, amountQtc, confirmed } = (payload ?? {}) as {
        id?: string;
        to?: string;
        amountQtc?: number;
        confirmed?: boolean;
      };
      if (!id || !to || !(amountQtc && amountQtc > 0)) {
        return { ok: false, error: 'id, to, amountQtc required' };
      }
      if (confirmed !== true) return { ok: false, error: 'nepotvrzeno' };
      const tool = ctx.deriveAddrPath;
      if (!tool || !existsSync(tool)) return { ok: false, error: 'derive_addr není v balíčku' };
      let mnemonic: string;
      try {
        mnemonic = await ctx.wallets.revealSeed(id);
      } catch (error) {
        return { ok: false, error: `peněženka: ${String(error)}` };
      }
      const res = await qtcSend(tool, mnemonic, to, amountQtc);
      ctx.log(`[qtc-send] ${res.ok ? `ok tx=${res.txHash ?? '?'}` : `fail ${res.error}`}`);
      return res;
    },

    /* ── pool / síť (veřejné API) ── */
    [IPC.poolInfo]: async () => fetchPoolInfo(),
    [IPC.poolMiner]: async (payload: unknown) => {
      const { address } = (payload ?? {}) as { address?: string };
      if (!address) return { ok: false, error: 'address required' };
      return fetchMinerPoolInfo(address);
    },

    /* ── share/block události (miner stdout) ── */
    [IPC.shareEventsTail]: (payload: unknown) => {
      const { limit } = (payload ?? {}) as { limit?: number };
      return { events: ctx.shares?.tail(limit ?? 50) ?? [] };
    },

    /* ── AI chat (Hiran, veřejný endpoint) ── */
    [IPC.aiChatStatus]: async () => ({ available: await aiChatAvailable() }),
    [IPC.aiChat]: async (payload: unknown) => {
      const { prompt } = (payload ?? {}) as { prompt?: string };
      return aiChat(prompt ?? '');
    },

    /* ── lokální node (VIP, default off) ── */
    [IPC.nodeStart]: async () => {
      if (!ctx.node) return { success: false, error: 'lokální node je jen ve VIP edici' };
      return ctx.node.start((line) => console.log(`[node] ${line}`));
    },
    [IPC.nodeStop]: async () => {
      await ctx.node?.stop();
      return { success: true };
    },
    [IPC.nodeStatus]: async () =>
      ctx.node ? ctx.node.status() : { running: false, pid: null, rpcAddr: '', height: null },
    [IPC.nodeDetail]: async () =>
      ctx.node
        ? ctx.node.detail()
        : {
            running: false,
            rpcAddr: '',
            height: null,
            peers: null,
            peerList: null,
            mempoolSize: null,
            mempoolBytes: null,
          },

    /* ── ZIS session přes systémový prohlížeč (F9d) ── */
    [IPC.zisLoginUrl]: async () => {
      const zisUrl = ctx.zisUrl ?? 'https://auth.zionterranova.com';
      const coordinator = new ZisLoginCoordinator({ zisUrl, client: ctx.edition.edition });
      const url = await coordinator.start();
      void coordinator.waitForToken().then((result) => {
        if (result.ok) ctx.session?.save(result.token);
      });
      await shell.openExternal(url).catch(() => undefined);
      return { success: true, url };
    },
    [IPC.zisMe]: async () => {
      const token = ctx.session?.read();
      if (!token) return { success: false, authenticated: false };
      const zisUrl = ctx.zisUrl ?? 'https://auth.zionterranova.com';
      try {
        const res = await fetch(`${zisUrl}/api/auth/me`, {
          headers: { cookie: sessionCookieHeader(token), accept: 'application/json' },
        });
        if (!res.ok) return { success: false, authenticated: false };
        return { success: true, authenticated: true, user: await res.json() };
      } catch {
        return { success: false, authenticated: false };
      }
    },
    [IPC.zisLogout]: () => {
      ctx.session?.clear();
      return { success: true };
    },

    /* ── update + licence (F9e) ── */
    [IPC.updateSettings]: () => ({
      edition: ctx.edition.edition,
      channel: ctx.edition.updateChannel,
      feed: feedUrl(ctx.edition, 'stable'),
      licenceValid: ctx.licenceState.current.valid,
      licenceMasked: maskLicenceKey(ctx.licenceState.current.key),
      licenceValidatedAt: ctx.licenceState.current.validatedAt,
      graceEndsAt: graceEndsAt(ctx.licenceState.current),
      currentVersion: ctx.version,
    }),
    [IPC.updateCheck]: async () => {
      // VIP bez licence (a mimo grace) se nesmí ptát na update — server by
      // ho stejně odmítl a UI by mátlo „nedostupné“.
      if (ctx.edition.updateChannel === 'licence-gated' && !inLicenceGrace(ctx.licenceState.current)) {
        return {
          success: true,
          decision: {
            action: 'blocked-licence',
            reason: 'licence není aktivní — update je licence-gated',
            graceEndsAt: graceEndsAt(ctx.licenceState.current),
          },
        };
      }
      if (ctx.update?.check) return ctx.update.check();

      // Dev / unpacked: přímý feed + rozhodovací logika (bez electron-updateru).
      const url = feedUrl(ctx.edition, 'stable');
      try {
        const res = await fetch(url, { headers: feedHeaders(ctx.edition, ctx.licenceState.current) });
        if (!res.ok) return { success: false, error: `feed ${res.status}` };
        const candidate = (await res.json()) as UpdateCandidate;
        const decision = decideUpdate({
          edition: ctx.edition,
          licence: ctx.licenceState.current,
          currentVersion: ctx.version,
          candidate,
          channel: 'stable',
        });
        return { success: true, decision };
      } catch (error) {
        return { success: false, error: String(error) };
      }
    },
    [IPC.updateDownload]: async () =>
      ctx.update ? ctx.update.download() : { success: false, error: 'update není v této buildu dostupný' },
    [IPC.updateInstall]: async () =>
      ctx.update ? ctx.update.install() : { success: false, error: 'update není v této buildu dostupný' },

    [IPC.licenceGet]: () => ({
      masked: maskLicenceKey(ctx.licenceState.current.key),
      valid: ctx.licenceState.current.valid,
      validatedAt: ctx.licenceState.current.validatedAt,
      graceEndsAt: graceEndsAt(ctx.licenceState.current),
      inGrace: inLicenceGrace(ctx.licenceState.current),
    }),
    [IPC.licenceSet]: async (payload: unknown) => {
      const { key } = (payload ?? {}) as { key?: string };
      if (!key || !looksLikeLicenceKey(key)) {
        return { success: false, error: 'klíč nemá tvar ZION-VIP-XXXX-XXXX-XXXX-XXXX' };
      }
      const normalized = normalizeLicenceKey(key);
      // Ověření proti serveru: platná licence odemkne `beta` feed.
      const result = await validateLicenceOnline(normalized, ctx);
      const next: LicenceState = {
        key: normalized,
        validatedAt: result.ok ? Date.now() : ctx.licenceState.current.validatedAt,
        valid: result.ok || inLicenceGrace(ctx.licenceState.current),
      };
      ctx.licenceState.current = next;
      ctx.licence.save(next);
      return {
        success: result.ok,
        error: result.ok ? undefined : (result.reason ?? 'server licenci nepotvrdil'),
        masked: maskLicenceKey(next.key),
        grace: inLicenceGrace(next),
      };
    },
    [IPC.licenceValidate]: async () => {
      const state = ctx.licenceState.current;
      if (!state.key) return { valid: false, reason: 'no_key' };
      const result = await validateLicenceOnline(state.key, ctx);
      if (result.ok) {
        const next: LicenceState = { ...state, valid: true, validatedAt: Date.now() };
        ctx.licenceState.current = next;
        ctx.licence.save(next);
      }
      return {
        valid: result.ok || inLicenceGrace(ctx.licenceState.current),
        online: result.ok,
        reason: result.reason,
        inGrace: inLicenceGrace(ctx.licenceState.current),
        graceEndsAt: graceEndsAt(ctx.licenceState.current),
      };
    },

    [IPC.openApp]: (payload: unknown) => {
      const { url } = (payload ?? {}) as { url?: string };
      if (!url) return { success: false, error: 'url required' };
      return openAppWindow(url, ctx.session?.read() ?? null);
    },
    [IPC.autostartGet]: () => {
      try {
        return { enabled: app.getLoginItemSettings().openAtLogin };
      } catch {
        return { enabled: false, supported: false };
      }
    },
    [IPC.autostartSet]: (payload: unknown) => {
      const { enabled } = (payload ?? {}) as { enabled?: boolean };
      try {
        app.setLoginItemSettings({ openAtLogin: enabled === true, openAsHidden: true });
        return { success: true, enabled: app.getLoginItemSettings().openAtLogin };
      } catch (error) {
        return { success: false, error: String(error) };
      }
    },
    [IPC.telemetryRead]: () => readTelemetry(),
    [IPC.settingsGet]: () => ctx.settings.load(),
    [IPC.settingsSave]: (payload: unknown) => {
      const patch = (payload ?? {}) as Partial<{
        startMiningOnLaunch: boolean;
        minimizeToTray: boolean;
        updateChannel: 'stable' | 'beta';
        notifications: boolean;
        theme: 'dark' | 'parchment';
      }>;
      return { success: true, settings: ctx.settings.save(patch) };
    },
    [IPC.coinsAddresses]: async (payload: unknown) => {
      const { id } = (payload ?? {}) as { id?: string };
      if (!id) return { ok: false, error: 'id required' };
      const tool = ctx.deriveAddrPath;
      if (!tool || !existsSync(tool)) {
        return { ok: false, error: 'derive_addr není v balíčku' };
      }
      let secret: string;
      try {
        secret = await ctx.wallets.revealSeed(id);
      } catch (error) {
        return { ok: false, error: `peněženka: ${String(error)}` };
      }
      // `derive_addr` čte mnemonic ze STDIN (nikdy argv — neukáže se v `ps`).
      const runner = nodeStdinCliRunner(tool);
      const res = await runner(['--json'], secret);
      if (!res.ok || res.status !== 0) {
        return { ok: false, error: `derive_addr: ${(res.stderr || '').trim().slice(0, 200) || 'selhal'}` };
      }
      const line = res.stdout.split(/\r?\n/).find((l) => l.trim().startsWith('{'));
      if (!line) return { ok: false, error: 'derive_addr nevrátil JSON' };
      try {
        // Do rendereru jdou **jen adresy** — klíče nikdy neopustí main.
        const raw = JSON.parse(line) as Record<string, { address?: string; chain?: string }>;
        const pick = (key: string): string | null => raw[key]?.address ?? null;
        return {
          ok: true,
          zion: pick('zion') ?? pick('zion-l1'),
          evm: pick('evm'),
          bitcoin: pick('bitcoin'),
          solana: pick('solana'),
          qtc: pick('quantus') ?? pick('qtc'),
          prl: pick('pearl') ?? pick('prl'),
        };
      } catch (error) {
        return { ok: false, error: `parse: ${String(error)}` };
      }
    },
    [IPC.coinsQtcBalance]: async (payload: unknown) => {
      const { address } = (payload ?? {}) as { address?: string };
      const tool = ctx.deriveAddrPath;
      if (!address || !tool || !existsSync(tool)) return { ok: false, error: 'unavailable' };
      const runner = nodeStdinCliRunner(tool);
      const res = await runner(['--qtc-balance', address], '');
      if (!res.ok || res.status !== 0) {
        return { ok: false, error: (res.stderr || 'RPC nedostupné').trim().slice(0, 160) };
      }
      const match = res.stdout.match(/([0-9]+(?:\.[0-9]+)?)\s*QTC/i) ?? res.stdout.match(/balance[=: ]+([0-9.]+)/i);
      const amount = match ? Number(match[1]) : Number.parseFloat(res.stdout.trim());
      return Number.isFinite(amount) ? { ok: true, balance: amount } : { ok: false, error: 'neparsovatelné' };
    },
    [IPC.logsOpen]: async () => {
      await shell.openPath(ctx.logsDir);
      return { success: true };
    },
    [IPC.logsGet]: (payload: unknown) => {
      const { limit } = (payload ?? {}) as { limit?: number };
      return { lines: ctx.logs.tail(limit ?? 300) };
    },
    [IPC.openExternal]: async (payload: unknown) => {
      const { url } = (payload ?? {}) as { url?: string };
      if (!url || !/^https?:\/\//i.test(url)) return { success: false, error: 'jen http(s) odkazy' };
      await shell.openExternal(url);
      return { success: true };
    },
    [IPC.dialogConfirm]: async (payload: unknown) => {
      const { title, message, detail, confirmLabel, destructive } = (payload ?? {}) as {
        title?: string;
        message?: string;
        detail?: string;
        confirmLabel?: string;
        destructive?: boolean;
      };
      const answer = await dialog.showMessageBox({
        type: destructive ? 'warning' : 'question',
        buttons: [confirmLabel ?? 'Potvrdit', 'Zrušit'],
        defaultId: destructive ? 1 : 0,
        cancelId: 1,
        title: title ?? 'Potvrzení',
        message: message ?? '',
        detail,
      });
      return { confirmed: answer.response === 0 };
    },
  };
  return routes;
}

/** Stabilní identita zařízení pro device limit (žádné secrety, jen HW popis). */
function agentId(): string {
  // eslint-disable-next-line @typescript-eslint/no-require-imports
  const os = require('node:os') as typeof import('node:os');
  return `${os.hostname()}|${process.platform}|${process.arch}`.slice(0, 160);
}

/**
 * Ověří licenci proti `update-server`.
 *
 * 1. `POST /api/licenses/activate` — započítá zařízení a vrátí device limit
 *    (`activation_limit` = 403 s vysvětlením).
 * 2. Fallback `GET feed` s `X-License-Key` — starší server bez activate
 *    endpointu (404/405) nebo když activate neodpovídá.
 *
 * Offline / 5xx = `false` (volající pak drží offline grace 30 dní).
 */
async function validateLicenceOnline(
  key: string,
  ctx: RouterContext,
): Promise<{ ok: boolean; reason?: string }> {
  const feed = feedUrl(ctx.edition, 'beta');
  const origin = new URL(feed).origin;
  try {
    const activate = await fetch(`${origin}/api/licenses/activate`, {
      method: 'POST',
      headers: { 'content-type': 'application/json', accept: 'application/json' },
      body: JSON.stringify({ key, agent: agentId() }),
    });
    if (activate.ok) return { ok: true };
    if (activate.status !== 404 && activate.status !== 405) {
      const body = (await activate.json().catch(() => ({}))) as { error?: string };
      const reason =
        body.error === 'activation_limit'
          ? 'licence je už aktivní na maximálním počtu zařízení'
          : body.error === 'licence_revoked'
            ? 'licence byla revokována'
            : body.error === 'licence_expired'
              ? 'licence vypršela'
              : body.error === 'licence_invalid'
                ? 'licence není platná'
                : `server vrátil ${activate.status}`;
      return { ok: false, reason };
    }

    // Starší server: ověříme přes licence-gated feed.
    const feedRes = await fetch(feed, {
      headers: { accept: 'application/json', 'X-License-Key': key },
    });
    return feedRes.ok ? { ok: true } : { ok: false, reason: `feed ${feedRes.status}` };
  } catch {
    return { ok: false, reason: 'server nedostupný' };
  }
}

/** Skeleton guard — neregistrované kanály jdou explicitně k zemi, ne do ticha. */
export function missingHandlers(channels: readonly string[], router: Record<string, Handler>): string[] {
  return channels.filter((c) => !(c in router));
}

export function userDataDir(): string {
  return app.getPath('userData');
}
