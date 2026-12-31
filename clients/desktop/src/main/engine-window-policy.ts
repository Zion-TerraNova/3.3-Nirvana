/**
 * Navigační politika hlavního okna ZionEngine v desktop klientovi (D-103).
 *
 * Hlavní okno patří ZionEngine (`oasis.zionterranova.com`, D-108):
 * - cesty v rámci apexu (`/`, `/oasis`, `/nirvana`, `/world/*`) navigují in-place,
 * - ostatní allowlistované subdomény otevírají existující in-app okno (s ZIS cookie),
 * - externí odkazy (např. GitHub instalátor) jdou do systémového prohlížeče,
 * - ne-http(s) schémata (`file:`, `javascript:`, `data:`) jsou vždy zablokovaná.
 *
 * Bez Electron importu — čistá funkce, testovatelná v Node.
 */

export const APP_WINDOW_HOSTS = new Set([
  'zionterranova.com',
  'www.zionterranova.com',
  'app.zionterranova.com',
  'nirvana.zionterranova.com',
  'market.zionterranova.com',
  'oasis.zionterranova.com',
  'pool.zionterranova.com',
  'auth.zionterranova.com',
  'dex.zionterranova.com',
  '3.3.zionterranova.com',
]);

export const DEFAULT_ENGINE_ORIGIN = 'https://oasis.zionterranova.com';

export type NavigationDecision = { kind: 'in-place' } | { kind: 'app-window' } | { kind: 'external' } | { kind: 'block' };

/** V dev (`!isPackaged`) dovolí `ZION_ENGINE_URL` (např. lokální vite na 127.0.0.1). */
export function resolveEngineOrigin(raw: string | undefined, isPackaged: boolean): string {
  if (isPackaged || !raw) return DEFAULT_ENGINE_ORIGIN;
  try {
    const u = new URL(raw);
    if (u.protocol === 'https:' || (u.protocol === 'http:' && (u.hostname === '127.0.0.1' || u.hostname === 'localhost'))) {
      return u.origin;
    }
  } catch {
    /* fallback na default */
  }
  return DEFAULT_ENGINE_ORIGIN;
}

export function engineHomeUrl(origin: string, edition: 'vip' | 'public'): string {
  const u = new URL('/', origin);
  u.searchParams.set('client', 'desktop');
  u.searchParams.set('edition', edition);
  return u.toString();
}

export function classifyNavigation(rawUrl: string, engineOrigin: string): NavigationDecision {
  let url: URL;
  try {
    url = new URL(rawUrl);
  } catch {
    return { kind: 'block' };
  }
  if (url.protocol !== 'https:' && !(url.protocol === 'http:' && url.origin === engineOrigin && engineOrigin.startsWith('http:'))) {
    return { kind: 'block' };
  }
  const host = url.hostname.toLowerCase();
  if (url.origin === engineOrigin || (host === 'oasis.zionterranova.com' && url.protocol === 'https:')) {
    return { kind: 'in-place' };
  }
  if (APP_WINDOW_HOSTS.has(host)) return { kind: 'app-window' };
  if (url.protocol === 'https:') return { kind: 'external' };
  return { kind: 'block' };
}

/** Povolené taby nativního panelu, které může most otevřít z webu. */
export const NATIVE_PANEL_TABS = new Set([
  'dash',
  'mine',
  'wallet',
  'licence',
  'node',
  'more',
  'settings',
  'ai',
  'logs',
  'about',
]);

export function normalizeNativeTab(raw: unknown): string {
  return typeof raw === 'string' && NATIVE_PANEL_TABS.has(raw) ? raw : 'dash';
}
