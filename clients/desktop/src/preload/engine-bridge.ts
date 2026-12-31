/**
 * Preload hlavního okna pro ZionEngine (D-103) — ZÚŽENÝ kontrakt `window.zionMiner`.
 *
 * Na rozdíl od `index.ts` tady NENÍ peněženkové `window.zion` API (žádný seed,
 * žádný send, žádný licence klíč). Web smí jen číst stav těžby a ovládat miner
 * (start nové payout adresy mimo vault si v main vyžádá nativní OS dialog).
 *
 * Bridge se vystaví pouze na očekávaném originu (`--zion-engine-origin=…`, v
 * produkci `https://oasis.zionterranova.com`, D-108) nebo na lokální `file:` offline stránce.
 */

import { contextBridge, ipcRenderer } from 'electron';
import { IPC } from '../shared/contract';
import {
  isDesktopTheme,
  type DesktopMinerBridge,
  type DesktopMinerBridgeState,
  type DesktopTheme,
} from '@zion/desktop-bridge';

const originArg = process.argv.find((a) => a.startsWith('--zion-engine-origin='));
const expectedOrigin = originArg ? originArg.slice('--zion-engine-origin='.length) : 'https://oasis.zionterranova.com';

const isAllowedOrigin =
  location.protocol === 'file:' || (!!expectedOrigin && location.origin === expectedOrigin);

if (isAllowedOrigin) {
  const bridge: DesktopMinerBridge = {
    platform: 'zion-desktop',
    getState: () => ipcRenderer.invoke(IPC.engineStateGet),
    startMining: (req) => ipcRenderer.invoke(IPC.engineStartMining, { walletAddress: req?.walletAddress }),
    stopMining: () => ipcRenderer.invoke(IPC.engineStopMining),
    openNativePanel: (tab) => ipcRenderer.invoke(IPC.engineOpenNative, { tab }),
    backToEngine: () => ipcRenderer.invoke(IPC.engineBackToEngine),
    retryEngine: () => ipcRenderer.invoke(IPC.engineRetry),
    openApp: (url) => ipcRenderer.invoke(IPC.openApp, { url }),
    setTheme: (theme: DesktopTheme) => ipcRenderer.invoke(IPC.engineThemeSet, { theme }),
    onStats: (cb) => {
      const listener = (_event: unknown, state: DesktopMinerBridgeState): void => {
        if (state && state.ok === true && state.platform === 'zion-desktop') cb(state);
      };
      ipcRenderer.on('engine-bridge-stats', listener);
      return () => ipcRenderer.removeListener('engine-bridge-stats', listener);
    },
    onTheme: (cb) => {
      const listener = (_event: unknown, theme: unknown): void => {
        if (isDesktopTheme(theme)) cb(theme);
      };
      ipcRenderer.on('zion-theme-change', listener);
      return () => ipcRenderer.removeListener('zion-theme-change', listener);
    },
  };

  contextBridge.exposeInMainWorld('zionMiner', bridge);
}
