/**
 * Electron main — lifecycle (F9b–F9e).
 *
 * Pravidla (CLIENTS.md):
 * - renderer nemá node — vše přes preload contextBridge,
 * - miner je samostatný proces přes `MinerSupervisor`,
 * - seed jen v keychainu (`KeychainWalletStore`), nikdy v logu,
 * - klient nikdy nenechá viset proces mineru (quit → stop).
 *
 * Edice: `__ZION_EDITION__` je **build-time** konstanta (esbuild `define`),
 * takže Public a VIP se nemůžou plést za běhu; `ZION_DESKTOP_EDITION` slouží
 * jen pro vývoj (`npm start`).
 */

import { app, BrowserWindow, Menu, Tray, clipboard, ipcMain, nativeImage, safeStorage, shell } from 'electron';
import { appendFileSync, existsSync, mkdirSync, renameSync, statSync, writeFileSync } from 'node:fs';
import { execFile } from 'node:child_process';
import { join } from 'node:path';

import { resolveEdition, IPC } from '../shared/contract';
import { MinerSupervisor } from '../mining/supervisor';
import { MiningOrchestrator, type MiningConfig } from '../mining/orchestrator';
import { MiningConfigStore, defaultMiningConfig, publicConfigSanitize } from '../mining/config-store';
import { buildInvocation } from '../mining/streams';
import { parseProbeOutput, type HardwareProfile } from '../mining/gpu-probe';
import { EMPTY_SNAPSHOT, readMinerSnapshot, formatHashrate, type MinerSnapshot } from '../mining/stats';
import { ShareEventLog } from '../mining/share-events';
import { freeVramMib, planNeedMib } from '../mining/vram';
import { mergeSrbSnapshot, SrbSidecar, verifySrbIntegrity } from '../mining/srb-sidecar';
import { killStaleSrbProcesses, waitForPortFree } from '../mining/srb-cleanup';
import { planSrb, resolveSrbBinary, type SrbPlan } from '../mining/srb-config';
import { WalletVault } from '../wallet/vault';
import { electronKeychain } from '../wallet/electron-keychain';
import { ZisSessionStore } from '../wallet/session';
import {
  buildRouter,
  injectZisCookie,
  missingHandlers,
  openAppWindow,
  sweepTempWallets,
  type RouterContext,
} from './ipc';
import { buildBridgeState } from './engine-bridge';
import { classifyNavigation, engineHomeUrl, resolveEngineOrigin } from './engine-window-policy';
import type { DesktopTheme } from '@zion/desktop-bridge';
import { updaterChannel } from '../update/flow';
import { FileLicenceStore, EMPTY_LICENCE, type LicenceState } from '../update/licence-store';
import { SettingsStore } from '../settings/store';
import { LocalNode } from '../node/local-node';

declare const __ZION_EDITION__: string | undefined;

/** Headless smoke: `electron . --smoke` ověří kontrakt a skončí (CI gate). */
const SMOKE = process.argv.includes('--smoke');

const edition = resolveEdition(
  typeof __ZION_EDITION__ !== 'undefined' && __ZION_EDITION__
    ? __ZION_EDITION__
    : process.env.ZION_DESKTOP_EDITION,
);

const resourcesDir = app.isPackaged ? process.resourcesPath : join(app.getAppPath(), 'resources');
// `ZION_USER_DATA` = přenositelný/QA profil (jinak OS userData). Nikdy nemění
// chování produkce — bez proměnné se použije standardní cesta.
if (process.env.ZION_USER_DATA) app.setPath('userData', process.env.ZION_USER_DATA);
const userData = app.getPath('userData');
const logsDir = join(userData, 'logs');
const bin = (name: string): string =>
  join(resourcesDir, process.platform === 'win32' ? `${name}.exe` : name);

let window: BrowserWindow | null = null;
let nativeWindow: BrowserWindow | null = null;
let tray: Tray | null = null;
let quitting = false;
/** Kontext pro sestavení bridge payloadů v 2s stats ticku (plní se po buildRouter). */
let bridgeStateCtx: RouterContext | null = null;

function forEachClientWindow(fn: (w: BrowserWindow) => void): void {
  for (const w of [window, nativeWindow]) {
    if (w && !w.isDestroyed()) fn(w);
  }
}

/* ── logy (ring pro UI + soubor s rotací) ───────────────────────────── */

const LOG_LIMIT = 2000;
const logLines: string[] = [];
const minerLogFile = join(logsDir, 'miner.log');

function rotateLogIfNeeded(): void {
  try {
    if (existsSync(minerLogFile) && statSync(minerLogFile).size > 5 * 1024 * 1024) {
      renameSync(minerLogFile, `${minerLogFile}.1`);
    }
  } catch {
    /* rotace není kritická */
  }
}

function logLine(line: string): void {
  const stamped = `${new Date().toISOString()} ${line}`;
  logLines.push(stamped);
  if (logLines.length > LOG_LIMIT) logLines.splice(0, logLines.length - LOG_LIMIT);
  try {
    mkdirSync(logsDir, { recursive: true });
    appendFileSync(minerLogFile, `${stamped}\n`);
  } catch {
    /* disk plný / práva — UI má ring buffer */
  }
}

/* ── stav aplikace ──────────────────────────────────────────────────── */

const snapshot: { current: MinerSnapshot } = { current: { ...EMPTY_SNAPSHOT } };
const hardware: { current: HardwareProfile | null } = { current: null };
const freeVram: { current: number | null } = { current: null };
// Jediný zdroj licence pro router i updater (router mutuje `.current`).
const licenceRef: { current: LicenceState } = { current: { ...EMPTY_LICENCE } };
let licenceStore: FileLicenceStore | null = null;

/** Share/block události z miner stdout → share log v rendereru. */
const shareLog = new ShareEventLog(120);

const miner = new MinerSupervisor(bin('zion-miner'), {
  onLine: (line) => {
    logLine(`[miner] ${line}`);
    const event = shareLog.push(line);
    if (event) {
      forEachClientWindow((w) => w.webContents.send('share-event', event));
    }
  },
});

/**
 * SRBMiner sidecar — QTU/PRL na AMD kartách. Binárka je volitelná; když
 * chybí (nebo neprojde SHA256), plán je prázdný a GPU stream zůstane
 * v zion-mineru. Nikdy nevypínáme těžbu „napůl“.
 */
const srbBinary = resolveSrbBinary({
  resourcesDir,
  configuredPath: process.env.ZION_SRBMINER_PATH,
  exists: existsSync,
});
const srb = new SrbSidecar({
  binaryPath: srbBinary.path ?? join(resourcesDir, 'srbminer', 'SRBMiner-MULTI'),
  binaryCustom: srbBinary.custom,
  logDir: logsDir,
  log: logLine,
});

function srbPlansFor(config: MiningConfig): SrbPlan[] {
  if (!srbBinary.path) return [];
  const integrity = verifySrbIntegrity(srbBinary.path);
  if (!integrity.ok && !srbBinary.custom) {
    logLine(`[srb] odmítám spustit: ${integrity.reason ?? 'sha256_mismatch'}`);
    return [];
  }
  const gpu = config.streams.find((stream) => stream.id === 'gpu');
  const gpu2 = config.streams.find((stream) => stream.id === 'gpu2');
  const plans = planSrb({
    gpuCoin: gpu?.coin,
    gpu2Coin: gpu2?.coin,
    gpuEnabled: gpu?.enabled === true,
    gpu2Enabled: gpu2?.enabled === true,
    poolAddr: config.poolAddr,
    walletAddress: config.walletAddress,
    workerName: config.workerName,
    config: config.srb,
    edition: edition.edition,
  });
  logLine(
    `[srb] plán=${plans.length} bin=${srbBinary.path} gpu=${gpu?.coin ?? '-'}:${gpu?.enabled === true} ` +
      `wallet=${config.srb?.wallet || '(default)'} gpuIds=${JSON.stringify(config.srb?.gpuIds ?? null)}`,
  );
  return plans;
}

/** Spustí miner jen na hardware JSON (rychlý, spolehlivý zdroj karet). */
function probeHardwareOnce(): Promise<HardwareProfile | null> {
  const path = bin('zion-miner');
  if (!existsSync(path)) return Promise.resolve(null);
  return new Promise((resolve) => {
    execFile(
      path,
      ['--print-hardware-json'],
      { timeout: 15_000, windowsHide: true, maxBuffer: 4 * 1024 * 1024 },
      (err, stdout) => {
        if (err) {
          resolve(null);
          return;
        }
        resolve(parseProbeOutput(String(stdout)));
      },
    );
  });
}

const wallets = new WalletVault({ dir: userData, keychain: electronKeychain() });
const appSettings = new SettingsStore(userData);
const session = new ZisSessionStore(userData);

const configFile = join(userData, 'mining.json');
const isPublicEdition = edition.edition === 'public';
const configStore = new MiningConfigStore(
  configFile,
  () => {
    const first = wallets.list()[0];
    return defaultMiningConfig({
      edition,
      walletAddress: first?.address ?? '',
      workerName: hostnameWorker(),
      gpuAvailable: (hardware.current?.devices.length ?? 0) > 0,
      threads: Math.max(1, Math.min(8, hardware.current?.cpuLogical ?? 4)),
      gpuCoins: edition.boostCoins,
    });
  },
  // Public = zero-config miner: i když mining.json nese staré hodnoty
  // (vlastní pool, pin GPU, vypnutý stream), load() vrátí vždy kanonické.
  isPublicEdition ? publicConfigSanitize(edition) : undefined,
);

const mining = new MiningOrchestrator(
  miner,
  configStore,
  {
    // VRAM gate: potřebu známe z coinů, volnou VRAM z OS probe (když ji
    // neumíme zjistit, gate se nepředstírá — viz vram.ts).
    vramBudget: (stream) => {
      // CPU stream VRAM nepotřebuje; SRB streamy běží v jiném procesu na
      // AMD kartě, takže je nesmí blokovat volná VRAM NVIDIA karty.
      if (stream.id === 'cpu') {
        return { freeMib: Number.POSITIVE_INFINITY, dagMib: 0, reserveMib: 0 };
      }
      const config = configStore.load();
      const srbHandled = planSrb({
        gpuCoin: config.streams.find((s) => s.id === 'gpu')?.coin,
        gpu2Coin: config.streams.find((s) => s.id === 'gpu2')?.coin,
        gpuEnabled: config.streams.find((s) => s.id === 'gpu')?.enabled === true,
        gpu2Enabled: config.streams.find((s) => s.id === 'gpu2')?.enabled === true,
        poolAddr: config.poolAddr,
        walletAddress: config.walletAddress,
        workerName: config.workerName,
        config: config.srb,
        edition: edition.edition,
      }).some((plan) => plan.streamId === stream.id);
      if (srbHandled) {
        return { freeMib: Number.POSITIVE_INFINITY, dagMib: 0, reserveMib: 0 };
      }
      const free = freeVram.current;
      return {
        freeMib: free ?? Number.POSITIVE_INFINITY,
        dagMib: planNeedMib([stream.coin]),
        reserveMib: 0,
      };
    },
    invocation: (config) =>
      {
        const plans = srbPlansFor(config);
        const gpuHandled = plans.some((plan) => plan.streamId === 'gpu');
        const gpu2Handled = plans.some((plan) => plan.streamId === 'gpu2');
        // Když QTU přebírá SRB na AMD kartě, nesmí zion-miner obsadit stejnou
        // kartu ZION streamem (jinak SRB padá z ~70 MH/s na ~7 MH/s kvůli
        // nedostatku VRAM). ZION jede na CPU; GPU patří sidecaru.
        const invocation = buildInvocation({
          edition,
          plan: config.streams,
          poolAddr: config.poolAddr,
          walletAddress: config.walletAddress,
          workerName: config.workerName,
          threads: config.threads,
          // Když SRB sidecar obsadí GPU, ZION stream 1 jede na CPU — ale jen
          // pokud uživatel nevynutil konkrétní backend (např. `cuda` na NVIDIA
          // 1070 Ti, zatímco SRB QTU běží na AMD GPU0: dvě odlišné karty,
          // ZION CUDA 1024 = ~648 MiB vedle Hiranu, žádný souboj o VRAM).
          // (`--no-gpu` v mineru vypíná jen externí streamy, ZION by na GPU zůstal).
          gpuBackend:
            gpuHandled && config.gpuBackend === 'auto' ? 'cpu' : config.gpuBackend,
          gpuDevices: config.gpuDevices,
          autonomous: config.autonomous,
          gpuStreamEnabled: gpuHandled ? false : undefined,
          gpu2StreamEnabled: gpu2Handled ? false : undefined,
          // Menší workspace drží ZION kernel v ~2,5 GB a nechá SRB dost
          // VRAM na RX 5600 (starý 3.2 agent měl tuned_ws=4096).
          // Drž vždy configured `gpuWorkSize` (např. 1024 = 512 MiB při sdílení
          // 8GB NVIDIA karty s Hiranem); jinak default mineru 8192 vezme 4 GB VRAM.
          gpuWorkSize: config.gpuWorkSize ?? (gpuHandled ? 4096 : undefined),
          zionGpuDutyPct: gpuHandled ? config.zionGpuDutyPct : undefined,
        });
        logLine(
          `[invoke] gpuHandled=${gpuHandled} gpu2Handled=${gpu2Handled} args=${invocation.args.join(' ')}`,
        );
        return invocation;
      },
    sidecar: {
      start: (config) => {
        const plans = srbPlansFor(config);
        if (plans.length === 0) return;
        // Osiřelý SRBMiner z padlého klienta drží API port i kartu — ukončíme
        // ho a počkáme, až port uvolní (jinak „API daemon failed to start").
        const stale = killStaleSrbProcesses(srbBinary.path ?? undefined);
        if (stale.length > 0) logLine(`[srb] ukončuji osiřelé procesy: ${stale.join(', ')}`);
        const ports = plans.map((plan) => plan.apiPortBase);
        void waitForPortFree(ports, 20_000).then((free) => {
          if (!free) logLine(`[srb] API port ${ports.join(',')} ještě nedostupný — spouštím SRB přesto`);
          const result = srb.start(plans, config.workerName, config.srb?.extraArgs);
          if (!result.started) logLine(`[srb] start selhal: ${result.error ?? 'unknown'}`);
        });
      },
      stop: () => srb.stop(),
    },
  },
  (event, payload) => {
    logLine(`[orchestrator] ${event} ${payload ? JSON.stringify(payload) : ''}`);
    refreshTray();
  },
);

const node =
  edition.edition === 'vip'
    ? new LocalNode({
        binaryPath: bin('zion-node'),
        dataDir: join(userData, 'node'),
        rpcAddr: '127.0.0.1:9445',
        p2pAddr: '0.0.0.0:8333',
        peers: [process.env.ZION_SEED_PEER ?? '207.180.217.100:8335'],
        nodeId: `zion-desktop-${Math.random().toString(16).slice(2, 10)}`,
      })
    : undefined;

function hostnameWorker(): string {
  const raw = process.env.ZION_WORKER ?? '';
  if (raw) return raw;
  const host = (process.env.COMPUTERNAME ?? process.env.HOSTNAME ?? 'desktop').toLowerCase();
  return host.replace(/[^a-z0-9-]/g, '-').slice(0, 24) || 'desktop';
}

/* ── statistiky ─────────────────────────────────────────────────────── */

let statsTimer: NodeJS.Timeout | null = null;

let statsPollCount = 0;

function startStatsPolling(): void {
  if (statsTimer) return;
  statsTimer = setInterval(() => {
    void readMinerSnapshot().then((snap) => {
      const srbSnap = srb.snapshot();
      snapshot.current = mergeSrbSnapshot(snap, srbSnap);
      statsPollCount += 1;
      if (statsPollCount % 30 === 0) {
        logLine(
          `[stats] srb streams=${srbSnap.streams.length} srbHr=${Math.round(srbSnap.totalHashrate)} merged=${snapshot.current.streams.length} ids=${snapshot.current.streams.map((x) => `${x.id}:${x.coin}`).join(',')}`,
        );
      }
      forEachClientWindow((w) => {
        w.webContents.send('stats-update', {
          ...snapshot.current,
          totalHashrateLabel: formatHashrate(snapshot.current.totalHashrate),
          state: mining.currentState,
        });
      });
      if (bridgeStateCtx) {
        const bctx = bridgeStateCtx;
        void buildBridgeState(bctx)
          .then((state) => forEachClientWindow((w) => w.webContents.send('engine-bridge-stats', state)))
          .catch(() => undefined);
      }
      refreshTray();
    });
  }, 2000);
}

function stopStatsPolling(): void {
  if (statsTimer) clearInterval(statsTimer);
  statsTimer = null;
}

/* ── tray ───────────────────────────────────────────────────────────── */

function trayImage(): Electron.NativeImage {
  const file = app.isPackaged
    ? join(process.resourcesPath, 'trayTemplate.png')
    : join(app.getAppPath(), 'build', 'trayTemplate.png');
  const img = existsSync(file) ? nativeImage.createFromPath(file) : nativeImage.createEmpty();
  if (process.platform === 'darwin') img.setTemplateImage(true);
  return img;
}

function refreshTray(): void {
  if (!tray) return;
  const running = mining.currentState === 'running';
  const hr = formatHashrate(snapshot.current.totalHashrate);
  tray.setToolTip(`${edition.productName} — ${running ? `těží ${hr}` : 'pauza'}`);
  const address = wallets.list()[0]?.address;
  tray.setContextMenu(
    Menu.buildFromTemplate([
      { label: running ? `Těží ${hr}` : 'Netěží', enabled: false },
      ...(address
        ? [
            {
              label: `Kopírovat adresu (${address.slice(0, 8)}…)`,
              click: () => clipboard.writeText(address),
            } as Electron.MenuItemConstructorOptions,
          ]
        : []),
      { type: 'separator' },
      {
        label: running ? 'Zastavit těžbu' : 'Spustit těžbu',
        click: () => {
          void (running ? mining.stop() : mining.start());
        },
      },
      {
        label: 'Otevřít ZionEngine',
        click: () => {
          if (window && !window.isDestroyed()) {
            window.show();
            window.focus();
          } else {
            createWindow();
          }
        },
      },
      {
        label: 'Miner a hardware panel (pokročilý)',
        click: () => {
          void openNativeWindow('dash');
        },
      },
      { type: 'separator' },
      {
        label: 'Ukončit',
        click: () => {
          quitting = true;
          app.quit();
        },
      },
    ]),
  );
}

function createTray(): void {
  tray = new Tray(trayImage());
  tray.on('click', () => {
    if (window) {
      window.show();
      window.focus();
    }
  });
  refreshTray();
}

/* ── okno ───────────────────────────────────────────────────────────── */

function handleExternalNavigation(url: string, engineOrigin: string): void {
  const decision = classifyNavigation(url, engineOrigin);
  if (decision.kind === 'app-window') {
    openAppWindow(url, session.read());
  } else if (decision.kind === 'external') {
    void shell.openExternal(url).catch(() => undefined);
  }
}

/** Hlavní okno = kanonický ZionEngine na apexu se zúženým mostem `window.zionMiner` (D-103). */
function createEngineWindow(): BrowserWindow {
  const origin = resolveEngineOrigin(process.env.ZION_ENGINE_URL, app.isPackaged);
  const win = new BrowserWindow({
    width: 1440,
    height: 900,
    minWidth: 1024,
    minHeight: 680,
    title: `${edition.productName} · ZionEngine`,
    backgroundColor: '#05070c',
    autoHideMenuBar: true,
    webPreferences: {
      preload: join(__dirname, '../preload/engine-bridge.cjs'),
      contextIsolation: true,
      nodeIntegration: false,
      // Bundlovaný preload používá jen `electron` (ipcRenderer/contextBridge) → sandbox jde zapnout.
      sandbox: true,
      additionalArguments: [`--zion-engine-origin=${origin}`],
    },
  });

  win.webContents.on('will-navigate', (event, url) => {
    const decision = classifyNavigation(url, origin);
    if (decision.kind === 'in-place') return;
    event.preventDefault();
    handleExternalNavigation(url, origin);
  });
  win.webContents.setWindowOpenHandler(({ url }) => {
    const decision = classifyNavigation(url, origin);
    if (decision.kind === 'in-place' || decision.kind === 'app-window') {
      // Otevři řízené in-app okno (sandbox, allowlist, ZIS cookie) místo nevlastněného okna Electronu.
      openAppWindow(url, session.read());
    } else if (decision.kind === 'external') {
      void shell.openExternal(url).catch(() => undefined);
    }
    return { action: 'deny' };
  });
  win.webContents.on('did-fail-load', (_event, errorCode, _desc, validatedURL, isMainFrame) => {
    // -3 = ERR_ABORTED (běžná přesměrování / uživatelská navigace), není výpadek.
    if (!isMainFrame || errorCode === -3 || quitting || validatedURL.startsWith('file:')) return;
    logLine(`[engine] ZionEngine nedostupný (${errorCode}), přepínám na offline shell`);
    void win.loadFile(join(__dirname, '../renderer/engine-offline.html')).catch(() => undefined);
  });
  // Zkratka Alt+M otevře plný nativní panel i bez myši.
  win.webContents.on('before-input-event', (event, input) => {
    const mods = input.modifiers ?? [];
    if (input.type === 'keyDown' && mods.includes('alt') && !mods.includes('control') && !mods.includes('ctrl') && input.key.toLowerCase() === 'm') {
      event.preventDefault();
      void openNativeWindow();
    }
  });
  win.on('focus', () => {
    void injectZisCookie(session.read());
  });

  void injectZisCookie(session.read()).finally(() => {
    if (!win.isDestroyed()) void win.loadURL(engineHomeUrl(origin, edition.edition));
  });

  win.on('close', (event) => {
    if (quitting) return;
    const keepInTray = appSettings.load().minimizeToTray !== false;
    if (keepInTray) {
      event.preventDefault();
      win.hide();
    } else {
      quitting = true;
      app.quit();
    }
  });
  win.on('closed', () => {
    if (window === win) window = null;
  });
  return win;
}

/** Vedlejší nativní panel (plné `window.zion` API): hardware, peněženka, licence, node, logy. */
function openNativeWindow(tab?: string): Promise<{ success: boolean }> {
  if (nativeWindow && !nativeWindow.isDestroyed()) {
    nativeWindow.show();
    nativeWindow.focus();
    if (tab) nativeWindow.webContents.send('native-navigate', tab);
    return Promise.resolve({ success: true });
  }
  const win = new BrowserWindow({
    width: 1180,
    height: 780,
    minWidth: 940,
    minHeight: 620,
    title: `${edition.productName} · Miner a hardware`,
    backgroundColor: '#101C2B',
    autoHideMenuBar: true,
    webPreferences: {
      preload: join(__dirname, '../preload/index.cjs'),
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: false,
    },
  });
  nativeWindow = win;
  void win.loadFile(join(__dirname, '../renderer/index.html'), {
    query: { shell: '1', ...(tab ? { tab } : {}) },
  });
  win.on('close', (event) => {
    if (quitting) return;
    // Zavření vedlejšího panelu nesmí ukončit těžbu ani hlavní ZionEngine okno.
    event.preventDefault();
    win.hide();
  });
  win.on('closed', () => {
    if (nativeWindow === win) nativeWindow = null;
  });
  return Promise.resolve({ success: true });
}

/** Primární nativní okno pro QA `--screenshot` (původní chování zachováno). */
function createNativeScreenshotWindow(): void {
  window = new BrowserWindow({
    width: 1180,
    height: 780,
    minWidth: 940,
    minHeight: 620,
    title: edition.productName,
    backgroundColor: '#101C2B',
    webPreferences: {
      preload: join(__dirname, '../preload/index.cjs'),
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: false,
    },
  });
  const shotIndex = process.argv.indexOf('--screenshot');
  const shotPath = shotIndex > 0 ? process.argv[shotIndex + 1] : null;
  window.loadFile(
    join(__dirname, '../renderer/index.html'),
    shotPath
      ? { query: { skipWizard: '1', tab: process.env.ZION_SHOT_TAB ?? 'dash' } }
      : undefined,
  );
  if (shotPath) {
    // QA utilita: vyfotí okno po načtení a skončí (nepoužívá se v produkci).
    const shotScroll = Number(process.env.ZION_SHOT_SCROLL ?? '0');
    if (shotScroll > 0) {
      window.webContents.once('did-finish-load', () => {
        setTimeout(() => {
          void window?.webContents.executeJavaScript(
            `document.querySelector('main')?.scrollTo(0, ${shotScroll})`,
          );
        }, 2200);
      });
    }
    window.webContents.once('did-finish-load', () => {
      setTimeout(() => {
        void window?.webContents
          .capturePage()
          .then((image) => {
            writeFileSync(shotPath, image.toPNG());
            logLine(`[screenshot] ${shotPath}`);
          })
          .finally(() => {
            quitting = true;
            app.quit();
          });
      }, 2500);
    });
  }
  window.on('close', (event) => {
    if (quitting) return;
    // Výchozí chování = schovat do tray (těžba běží dál); kdo chce ukončit,
    // má to v tray menu. `minimizeToTray: false` nechá okno opravdu zavřít.
    const keepInTray = appSettings.load().minimizeToTray !== false;
    if (keepInTray) {
      event.preventDefault();
      window?.hide();
    } else {
      quitting = true;
      app.quit();
    }
  });
  window.on('closed', () => {
    window = null;
  });
}

function createWindow(): void {
  if (process.argv.includes('--screenshot') || process.argv.includes('--native-main')) {
    createNativeScreenshotWindow();
    return;
  }
  if (window && !window.isDestroyed()) {
    window.show();
    window.focus();
    return;
  }
  window = createEngineWindow();
}

/* ── update (electron-updater, jen v packaged buildu) ───────────────── */

interface UpdaterLike {
  autoDownload: boolean;
  autoInstallOnAppQuit: boolean;
  allowPrerelease: boolean;
  allowDowngrade: boolean;
  channel: string;
  requestHeaders: Record<string, string> | null;
  checkForUpdates: () => Promise<{ updateInfo?: { version?: string } } | null>;
  downloadUpdate: () => Promise<unknown>;
  quitAndInstall: (isSilent?: boolean, isForceRunAfter?: boolean) => void;
  on: (event: string, listener: (...args: unknown[]) => void) => void;
}

let updaterConfigured = false;

/**
 * `electron-updater` čte feed z `app-update.yml` (generic = updates. pro VIP,
 * github = Releases pro Public). VIP musí posílat licenční hlavičku i na
 * artefakty — jinak by si klíčem chráněný feed stáhl kdokoli.
 */
function updater(): UpdaterLike | null {
  if (!app.isPackaged) return null;
  try {
    // Líný require: v dev režimu modul nepotřebujeme a nesmí shodit start.
    // eslint-disable-next-line @typescript-eslint/no-var-requires
    const mod = require('electron-updater') as { autoUpdater: UpdaterLike };
    const up = mod.autoUpdater;
    up.autoDownload = false;
    up.autoInstallOnAppQuit = true;
    const channel =
      process.env.ZION_UPDATE_CHANNEL === 'beta' || appSettings.load().updateChannel === 'beta'
        ? 'beta'
        : 'stable';
    up.channel = updaterChannel(edition, channel);
    // Setter `channel` v electron-updater zapíná downgrade — nechceme ho.
    up.allowDowngrade = false;
    up.allowPrerelease = channel === 'beta';
    up.requestHeaders =
      edition.updateChannel === 'licence-gated' && licenceRef.current.key
        ? { 'X-License-Key': licenceRef.current.key }
        : null;

    if (!updaterConfigured) {
      updaterConfigured = true;
      const send = (event: string, payload?: unknown): void => {
        logLine(`[update] ${event} ${payload ? JSON.stringify(payload) : ''}`);
        forEachClientWindow((w) => w.webContents.send('update-event', { event, payload }));
      };
      up.on('checking-for-update', () => send('checking'));
      up.on('update-available', (info) => {
        send('available', info);
        // Stáhnout hned (autoInstallOnAppQuit=true to doinstaluje při ukončení).
        if (autoUpdateEnabled()) {
          void up.downloadUpdate().catch((error: unknown) => {
            send('error', `download: ${String(error)}`);
          });
        }
      });
      up.on('update-not-available', (info) => send('not-available', info));
      up.on('download-progress', (progress) => send('progress', progress));
      up.on('update-downloaded', (info) => send('downloaded', info));
      up.on('error', (error) => send('error', String(error)));
    }
    return up;
  } catch {
    return null;
  }
}

/**
 * Má se aktualizace kontrolovat sama?
 *
 * VIP feed je **licence-gated** (bez klíče vrací 401), takže automatická
 * kontrola bez licence by jen plnila log chybami — kontroluje se až po
 * aktivaci. Public jede z GitHub Releases, tam licence není potřeba.
 * Vypnout jde přes `ZION_UPDATE_AUTO=0` (třeba pro testy).
 */
function autoUpdateEnabled(): boolean {
  if (process.env.ZION_UPDATE_AUTO === '0') return false;
  if (!app.isPackaged) return false;
  if (edition.updateChannel === 'licence-gated') {
    const licence = licenceRef.current;
    return Boolean(licence.key && licence.valid);
  }
  return true;
}

/**
 * Automatická kontrola: 12 s po startu (ať se okno stihne načíst) a pak
 * každých 6 h. Když je aktualizace k dispozici, rovnou se stáhne
 * (`autoDownload=false` + explicitní download) a nainstaluje při ukončení.
 */
function startAutoUpdate(): void {
  const up = updater();
  if (!up) return;
  const run = (): void => {
    if (!autoUpdateEnabled()) return;
    void up.checkForUpdates().catch((error: unknown) => {
      logLine(`[update] auto-check: ${String(error)}`);
    });
  };
  setTimeout(run, 12_000);
  setInterval(run, 6 * 60 * 60 * 1000);
}

/* ── boot ───────────────────────────────────────────────────────────── */

const singleInstance = app.requestSingleInstanceLock();
if (!singleInstance) {
  app.quit();
} else {
  app.on('second-instance', () => {
    if (window) {
      window.show();
      window.focus();
    }
  });

  app.whenReady().then(async () => {
    app.setAppUserModelId(edition.appId);

    // Licence: klíč v OS keychainu, `validatedAt` na disku (atomic).
    const codec = safeStorage.isEncryptionAvailable()
      ? {
          encrypt: (plain: string) => safeStorage.encryptString(plain).toString('base64'),
          decrypt: (cipher: string) => safeStorage.decryptString(Buffer.from(cipher, 'base64')),
        }
      : null;
    licenceStore = new FileLicenceStore(join(userData, 'licence.json'), codec);
    licenceRef.current = licenceStore.load();

    // Peněženky: inicializace + jednorázová migrace v1 profilů (safeStorage).
    // Běží před routerem, aby tray i mining viděly adresu.
    await wallets.ensure();
    const migration = wallets.migration;
    if (migration.wallets > 0 || migration.skipped > 0) {
      logLine(
        `[wallet] migrace profilů: ${migration.wallets} přeneseno, ${migration.skipped} přeskočeno`,
      );
    }
    for (const problem of wallets.problems.slice(0, 10)) logLine(`[wallet] ${problem}`);
    refreshTray();

    // HW profil + volná VRAM (asynchronně, start okna nečeká).
    hardware.current = await probeHardwareOnce();
    freeVram.current = await freeVramMib();

    // Dočasné wallet soubory žijí v `userData/tmp` — uklidíme zbytky po pádu.
    sweepTempWallets();

    const routerCtx: RouterContext = {
      edition,
      miner,
      mining,
      cliPath: bin('zion'),
      cliRpc: edition.cliRpc,
      deriveAddrPath: bin('derive_addr'),
      settings: appSettings,
      wallets,
      session,
      node,
      licence: licenceStore,
      licenceState: licenceRef,
      snapshot,
      hardware,
      probeHardware: async () => {
        hardware.current = await probeHardwareOnce();
        freeVram.current = await freeVramMib();
        return hardware.current;
      },
      logsDir,
      logs: { tail: (limit = 300) => logLines.slice(-limit) },
      openNativePanel: (tab) => openNativeWindow(tab),
      showZionEngine: async (retry = false) => {
        if (!window || window.isDestroyed()) {
          window = createEngineWindow();
          return { success: true };
        }
        window.show();
        window.focus();
        const currentUrl = window.webContents.getURL();
        if (retry || currentUrl.startsWith('file:') || !currentUrl) {
          const origin = resolveEngineOrigin(process.env.ZION_ENGINE_URL, app.isPackaged);
          await injectZisCookie(session.read());
          await window.loadURL(engineHomeUrl(origin, edition.edition));
        }
        return { success: true };
      },
      onThemeChanged: (theme: DesktopTheme) => {
        forEachClientWindow((w) => w.webContents.send('zion-theme-change', theme));
      },
      shares: { tail: (limit = 50) => shareLog.tail(limit) },
      log: logLine,
      version: app.getVersion(),
      update: updater()
        ? {
            check: async () => {
              const up = updater();
              if (!up) return { success: false, error: 'updater není dostupný (dev build)' };
              try {
                const result = await up.checkForUpdates();
                return { success: true, info: result?.updateInfo ?? null };
              } catch (error) {
                return { success: false, error: String(error) };
              }
            },
            download: async () => {
              const up = updater();
              if (!up) return { success: false, error: 'updater není dostupný' };
              try {
                await up.downloadUpdate();
                return { success: true };
              } catch (err) {
                return { success: false, error: String(err) };
              }
            },
            install: async () => {
              const up = updater();
              if (!up) return { success: false, error: 'updater není dostupný' };
              quitting = true;
              up.quitAndInstall(false, true);
              return { success: true };
            },
          }
        : undefined,
    };
    bridgeStateCtx = routerCtx;
    const router = buildRouter(routerCtx);

    const missing = missingHandlers(Object.values(IPC), router);
    if (missing.length > 0) {
      // Fail-fast: chybějící handler je bug kontraktu, ne runtime překvapení.
      logLine(`[ipc] CHYBÍ handlery: ${missing.join(', ')}`);
      console.error(`[ipc] chybějící handlery: ${missing.join(', ')}`);
    }

    for (const [channel, handler] of Object.entries(router)) {
      ipcMain.handle(channel, (_event, payload: unknown) => handler(payload));
    }

    // QA háček (nikdy v podepsaném balíčku): `--qa-send <walletId> <to> <amount>`
    // projde **stejnou** cestou jako UI (router → CLI), takže důkaz platí i pro appku.
    // QA: `--qa-wallet <label>` vytvoří peněženku ve zvoleném profilu.
    const qaWallet = process.argv.indexOf('--qa-wallet');
    if (qaWallet > 0 && !app.isPackaged) {
      void (async () => {
        try {
          const res = await router[IPC.walletGenerate]({ label: process.argv[qaWallet + 1] ?? 'QA' });
          const list = await router[IPC.walletList](undefined);
          console.log(JSON.stringify({ qaWallet: res, list }, null, 2));
        } catch (error) {
          console.log(JSON.stringify({ qaWallet: { error: String(error) } }, null, 2));
        } finally {
          quitting = true;
          app.exit(0);
        }
      })();
      return;
    }

    const qaSend = process.argv.indexOf('--qa-send');
    if (qaSend > 0 && !app.isPackaged) {
      const [walletId, to, amount] = process.argv.slice(qaSend + 1, qaSend + 4);
      const qaLog = join(userData, 'qa-send.json');
      const emit = (obj: unknown): void => {
        try {
          writeFileSync(qaLog, JSON.stringify(obj, null, 2));
        } catch {
          /* ignore */
        }
        console.log(JSON.stringify(obj));
      };
      void (async () => {
        try {
          const res = await router[IPC.walletSend]({
            id: walletId,
            to,
            amount: Number(amount),
            confirmed: true,
          });
          const bal = await router[IPC.walletBalance]({ id: walletId });
          emit({ qaSend: res, qaBalance: bal });
        } catch (error) {
          emit({ qaSend: { error: String(error) } });
        } finally {
          quitting = true;
          app.exit(0);
        }
      })();
      return;
    }

    // QA: `--qa-licence <key>` uloží licenci do profilu (stejná cesta jako UI).
    const qaLicence = process.argv.indexOf('--qa-licence');
    if (qaLicence > 0) {
      const key = process.argv[qaLicence + 1] ?? '';
      licenceRef.current = { key, validatedAt: Date.now(), valid: Boolean(key) };
      licenceStore?.save(licenceRef.current);
      if (updater()) updater()!.requestHeaders = { 'X-License-Key': key };
      logLine(`[qa] licence uložena (${key ? 'klíč zadán' : 'prázdný'}), ${licenceRef.current.valid ? 'valid' : 'invalid'}`);
    }

    // QA: `--qa-update` zkontroluje feed a zapíše výsledek (důkaz auto-update).
    const qaUpdate = process.argv.indexOf('--qa-update');
    if (qaUpdate > 0) {
      const out: Record<string, unknown> = {
        current: app.getVersion(),
        edition: edition.edition,
        licence: Boolean(licenceRef.current.key && licenceRef.current.valid),
      };
      void (async () => {
        try {
          const up = updater();
          if (!up) {
            out.error = 'updater není dostupný';
          } else {
            const result = await up.checkForUpdates();
            out.remote = result?.updateInfo?.version ?? null;
            out.available = Boolean(out.remote && out.remote !== out.current);
            if (out.available && process.argv.includes('--qa-download')) {
              await up.downloadUpdate();
              out.downloaded = true;
            }
          }
        } catch (error) {
          out.error = String(error);
        }
        try {
          writeFileSync(join(userData, 'qa-update.json'), JSON.stringify(out, null, 2));
        } catch {
          /* ignore */
        }
        console.log(JSON.stringify(out));
        quitting = true;
        app.exit(0);
      })();
      return;
    }

    if (SMOKE) {
      // Bez okna: jen ověření, že appka nastartuje, kontrakt je kompletní
      // a binárky existují. Exit code = počet chybějících handlerů.
      const missingBins = ['zion-miner', 'zion'].filter((b) => !existsSync(bin(b)));
      const problems = [...missing.map((m) => `ipc:${m}`), ...missingBins.map((b) => `bin:${b}`)];
      console.log(
        JSON.stringify(
          {
            ok: problems.length === 0,
            edition: edition.edition,
            version: app.getVersion(),
            ipcChannels: Object.keys(router).length,
            hardware: hardware.current?.gpuBackend ?? null,
            gpus: hardware.current?.devices.length ?? 0,
            problems,
          },
          null,
          2,
        ),
      );
      app.exit(problems.length === 0 ? 0 : 1);
      return;
    }

    // QA: `--qa-mining [seconds]` spustí těžbu stejnou cestou jako UI a po
    // N sekundách vypíše snapshot (hashrate streamů, SRB, chyby) a skončí.
    // Jen v dev buildu; slouží k akceptaci SRB sidecaru bez klikání.
    const qaMining = process.argv.indexOf('--qa-mining');
    if (qaMining > 0 && !app.isPackaged) {
      const seconds = Math.max(10, Number(process.argv[qaMining + 1] ?? 60) || 60);
      void (async () => {
        const cfg = configStore.load();
        const result = await mining.start({ walletAddress: cfg.walletAddress });
        logLine(`[qa-mining] start=${JSON.stringify(result)} payout=${cfg.walletAddress} rigMode=${cfg.rigMode === true}`);
        setTimeout(() => {
          void (async () => {
            const snap = mergeSrbSnapshot(await readMinerSnapshot(), srb.snapshot());
            const out = {
              result,
              state: mining.currentState,
              payout: cfg.walletAddress,
              rigMode: cfg.rigMode === true,
              streams: snap.streams.map((s) => ({
                id: s.id,
                coin: s.coin,
                engine: s.engine ?? 'zion-miner',
                hashrate: s.hashrate,
                accepted: s.accepted,
                rejected: s.rejected,
              })),
              totalHashrate: snap.totalHashrate,
              srb: srb.snapshot(),
              logs: logLines.slice(-20),
            };
            console.log(JSON.stringify(out, null, 2));
            srb.stop();
            void miner.stop();
            quitting = true;
            app.exit(result.success ? 0 : 1);
          })();
        }, seconds * 1000);
      })();
      return;
    }

    createWindow();
    createTray();
    startStatsPolling();
    startAutoUpdate();

    if (appSettings.load().startMiningOnLaunch) {
      setTimeout(() => {
        void mining.start().catch((error: unknown) => {
          logLine(`[mining] autostart selhal: ${String(error)}`);
        });
      }, 3000);
    }
    rotateLogIfNeeded();

    app.on('activate', () => {
      if (BrowserWindow.getAllWindows().length === 0) createWindow();
      else if (window && !window.isDestroyed()) {
        window.show();
        window.focus();
      }
    });
  });

  // Klient nikdy nenechá viset proces mineru (ani node).
  app.on('before-quit', () => {
    quitting = true;
    stopStatsPolling();
    srb.stop();
    void miner.stop();
    void node?.stop();
  });

  app.on('window-all-closed', () => {
    // macOS: aplikace zůstává v menu baru (tray), těžba běží dál.
    if (process.platform !== 'darwin') {
      srb.stop();
      void miner.stop();
      void node?.stop();
      app.quit();
    }
  });
}
