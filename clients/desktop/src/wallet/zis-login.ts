/**
 * ZIS session přes systémový prohlížeč (F9d).
 *
 * Pravidlo (CLIENTS.md §5 + `AGENTS.md` §7):
 * - Přihlášení jde **systémovým prohlížečem** — klient si otevře ZIS a ZIS
 *   ho přesměruje zpět na `http://127.0.0.1:<port>/callback`.
 * - Klient **nikdy** neposílá identitu v těle requestu — token si přebírá
 *   z callbacku a drží ho v OS keychainu.
 * - Callback musí být single-use a ověřený `state` (CSRF): kdokoli, kdo
 *   localhost obvolá, nesmí klienta přihlásit cizí session.
 *
 * Tento modul je záměrně **bez Electronu** (node:http + node:crypto), aby
 * šel testovat bez okna. Electron pouze otevře prohlížeč (`shell.openExternal`).
 */

import { createServer, type IncomingMessage, type Server, type ServerResponse } from 'node:http';
import { randomBytes } from 'node:crypto';
import { AddressInfo } from 'node:net';

/** Jak dlouho čekáme na callback (ms). */
export const LOGIN_TIMEOUT_MS = 5 * 60 * 1000;

export interface ZisLoginUrlParams {
  /** Základní URL ZIS (např. https://auth.zionterranova.com). */
  zisUrl: string;
  /** CSRF state — 32 hex znaků. */
  state: string;
  /** Kam ZIS přesměruje (`http://127.0.0.1:<port>/callback`). */
  redirectUri: string;
  /** Volitelný klientský identifikátor pro audit. */
  client?: string;
}

/** Nový CSRF state — 16 bajtů entropie, hex. */
export function createLoginState(): string {
  return randomBytes(16).toString('hex');
}

/**
 * URL, který klient otevře v prohlížeči.
 *
 * Kontrakt se ZIS stranou (F9d): `GET /authorize` na ZIS —
 *   `?redirect=<http://127.0.0.1:<port>/callback>&state=<csrf>&response_type=token&client=…`
 * ZIS po přihlášení přesměruje na `redirect` s `token` + `state`.
 *
 * `redirect` smí ZIS jen na loopback — jinak request odmítne (token by se
 * poslal cizímu hostu).
 */
export function buildZisLoginUrl(params: ZisLoginUrlParams): string {
  const url = new URL('/authorize', params.zisUrl);
  url.searchParams.set('redirect', params.redirectUri);
  url.searchParams.set('state', params.state);
  url.searchParams.set('client', params.client ?? 'zion-desktop');
  url.searchParams.set('response_type', 'token');
  return url.toString();
}

export type CallbackResult =
  | { ok: true; token: string }
  | { ok: false; error: 'state-mismatch' | 'missing-token' | 'bad-request' | 'timeout' | 'closed' };

/**
 * Parsuje callback URL a ověří `state`. Token se nikdy neloguje.
 *
 * Bereme i relativní cestu (`/callback?…`) — tak to přichází z `req.url`.
 */
export function parseCallback(rawUrl: string, expectedState: string): CallbackResult {
  let url: URL;
  try {
    // Relativní URL (`/callback?...`) dotáhneme na dummy základ — jinak by
    // `new URL()` vyhodil.
    url = new URL(rawUrl, 'http://127.0.0.1');
  } catch {
    return { ok: false, error: 'bad-request' };
  }
  const state = url.searchParams.get('state');
  if (!state || state !== expectedState) return { ok: false, error: 'state-mismatch' };
  const token = url.searchParams.get('token') ?? url.searchParams.get('session') ?? url.searchParams.get('jwt');
  if (!token || token.length < 16) return { ok: false, error: 'missing-token' };
  return { ok: true, token };
}

/** HTML odpověď do prohlížeče — bez tokenu, jen informace. */
const PAGE_OK = `<!doctype html><html lang="cs"><head><meta charset="utf-8"><title>ZION — přihlášeno</title>
<style>body{background:#0d1520;color:#e8f0f7;font:16px/1.6 system-ui,sans-serif;display:grid;place-items:center;height:100vh;margin:0}
.card{max-width:34rem;padding:2rem;border:1px solid #1e3a52;border-radius:12px;background:#101c2b}</style></head>
<body><div class="card"><h1>Přihlášeno</h1><p>Klient ZION Desktop je přihlášený. Můžeš zavřít tuto kartu.</p></div></body></html>`;

const PAGE_ERR = `<!doctype html><html lang="cs"><head><meta charset="utf-8"><title>ZION — přihlášení selhalo</title>
<style>body{background:#0d1520;color:#e8f0f7;font:16px/1.6 system-ui,sans-serif;display:grid;place-items:center;height:100vh;margin:0}
.card{max-width:34rem;padding:2rem;border:1px solid #5a2a2a;border-radius:12px;background:#101c2b}</style></head>
<body><div class="card"><h1>Přihlášení selhalo</h1><p>Požadavek nebyl platný. Zkus to v klientu znovu.</p></div></body></html>`;

export interface ZisLoginCoordinatorOptions {
  /** Základní URL ZIS. */
  zisUrl: string;
  /** Klientský identifikátor pro audit. */
  client?: string;
  /** Timeout callbacku (ms). */
  timeoutMs?: number;
}

/**
 * Zvedne jednorázový HTTP listener na 127.0.0.1 a čeká na callback.
 *
 * - bind **jen** na 127.0.0.1 (nikde jinde neposlouchej),
 * - přijímá **jen** `GET /callback`,
 * - `state` musí sednout,
 * - po prvním pokusu (úspěch i chyba) se listener zavírá.
 */
export class ZisLoginCoordinator {
  private server: Server | null = null;
  private state = '';
  private port = 0;
  private timer: NodeJS.Timeout | null = null;
  private settle: ((result: CallbackResult) => void) | null = null;

  constructor(private readonly options: ZisLoginCoordinatorOptions) {}

  get redirectUri(): string {
    return `http://127.0.0.1:${this.port}/callback`;
  }

  get loginUrl(): string {
    return buildZisLoginUrl({
      zisUrl: this.options.zisUrl,
      state: this.state,
      redirectUri: this.redirectUri,
      client: this.options.client,
    });
  }

  /** Spustí listener a vrátí URL pro prohlížeč. */
  async start(): Promise<string> {
    if (this.server) throw new Error('login už běží');
    this.state = createLoginState();
    this.server = createServer((req, res) => this.handle(req, res));
    await new Promise<void>((resolve, reject) => {
      this.server!.once('error', reject);
      // Port 0 = OS vybere volný port (žádný pevný port = žádný konflikt).
      this.server!.listen(0, '127.0.0.1', () => {
        this.port = (this.server!.address() as AddressInfo).port;
        resolve();
      });
    });
    this.timer = setTimeout(() => this.finish({ ok: false, error: 'timeout' }), this.options.timeoutMs ?? LOGIN_TIMEOUT_MS);
    return this.loginUrl;
  }

  /** Čeká na token (promise) — po `start()`. */
  waitForToken(): Promise<CallbackResult> {
    if (!this.server) return Promise.resolve({ ok: false, error: 'closed' });
    return new Promise<CallbackResult>((resolve) => {
      this.settle = resolve;
    });
  }

  /** Ruší čekání (uživatel zavřel okno). */
  cancel(): void {
    this.finish({ ok: false, error: 'closed' });
  }

  private handle(req: IncomingMessage, res: ServerResponse): void {
    const url = req.url ?? '';
    if (req.method !== 'GET' || !url.startsWith('/callback')) {
      res.writeHead(404, { 'content-type': 'text/plain; charset=utf-8' });
      res.end('not found');
      return;
    }
    const result = parseCallback(url, this.state);
    res.writeHead(result.ok ? 200 : 400, { 'content-type': 'text/html; charset=utf-8' });
    res.end(result.ok ? PAGE_OK : PAGE_ERR);
    this.finish(result);
  }

  private finish(result: CallbackResult): void {
    if (this.timer) {
      clearTimeout(this.timer);
      this.timer = null;
    }
    const settle = this.settle;
    this.settle = null;
    const server = this.server;
    this.server = null;
    if (server) server.close();
    settle?.(result);
  }
}
