/**
 * AI chat klient — Hiran přes veřejný endpoint `app.zionterranova.com/api/ai-chat`.
 *
 * Kontrakt (ověřeno z `apps/nirvana/src/app/api/hiran/route.ts`):
 *  - `GET /api/ai-chat`  → `{ available: boolean }` (probe)
 *  - `POST /api/ai-chat` `{ prompt }` → `{ response, model }` |
 *    `{ error }` (model spí — stav, ne crash) | `{ offline: true }`
 *
 * Žádná autentizace, žádné klíče — veřejný endpoint. Timeouty: probe 6 s,
 * chat 120 s (stejně jako webový proxy).
 */

const AI_CHAT_URL = (process.env.ZION_AI_CHAT_URL ?? 'https://app.zionterranova.com/api/ai-chat').replace(/\/+$/, '');
const PROBE_TIMEOUT_MS = 6_000;
const CHAT_TIMEOUT_MS = 120_000;
const MAX_PROMPT_LEN = 2_000;

export interface AiChatResult {
  ok: boolean;
  answer?: string;
  model?: string | null;
  /** Model je offline/spí — uživatel to má vidět jako stav, ne chybu. */
  offline?: boolean;
  error?: string;
}

async function fetchJson<T>(url: string, init: RequestInit, timeoutMs: number): Promise<T | null> {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), timeoutMs);
  try {
    const res = await fetch(url, { ...init, signal: controller.signal });
    if (!res.ok) return null;
    return (await res.json()) as T;
  } catch {
    return null;
  } finally {
    clearTimeout(timer);
  }
}

/** Dostupnost modelu (lehký probe). */
export async function aiChatAvailable(): Promise<boolean> {
  const data = await fetchJson<{ available?: boolean }>(
    AI_CHAT_URL,
    { method: 'GET', headers: { accept: 'application/json' } },
    PROBE_TIMEOUT_MS,
  );
  return data?.available === true;
}

/** Zeptá se Hiran. Nikdy nehází — výsledek vždy v `AiChatResult`. */
export async function aiChat(prompt: string): Promise<AiChatResult> {
  const text = String(prompt ?? '').trim();
  if (!text) return { ok: false, error: 'prázdný prompt' };
  if (text.length > MAX_PROMPT_LEN) {
    return { ok: false, error: `prompt je delší než ${MAX_PROMPT_LEN} znaků` };
  }
  const data = await fetchJson<{
    response?: string;
    model?: string;
    error?: string;
    offline?: boolean;
  }>(
    AI_CHAT_URL,
    {
      method: 'POST',
      headers: { 'content-type': 'application/json', accept: 'application/json' },
      body: JSON.stringify({ prompt: text }),
    },
    CHAT_TIMEOUT_MS,
  );
  if (!data) return { ok: false, error: 'endpoint nedostupný' };
  if (typeof data.response === 'string' && data.response.trim()) {
    return {
      ok: true,
      answer: data.response,
      model: typeof data.model === 'string' ? data.model : null,
    };
  }
  if (data.offline === true || typeof data.error === 'string') {
    return { ok: false, offline: true, error: data.error ?? 'model offline' };
  }
  return { ok: false, error: 'neočekávaná odpověď serveru' };
}
