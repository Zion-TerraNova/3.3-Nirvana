/**
 * Nativní sítě odvozené z jednoho seedu — QTC (Quantus) a PRL (Pearl).
 *
 * Zdroje dat (vše veřejné, read-only kromě QTC send):
 *  - `GET https://app.zionterranova.com/api/qtc?addr=<ss58-189>`
 *      → `wallet.balance.free_qtc` + `wallet.history[]`
 *  - `GET https://app.zionterranova.com/api/prl?addr=<prl1…>`
 *      → `wallet.balance.confirmed_prl` + `wallet.history[]`
 *  - QTC send: `derive_addr --qtc-send <dest> <planks>` (mnemonic přes STDIN).
 *
 * PRL send v referenčním agentovi 3.2 **nebyl** (jen balance+history) —
 * tady držíme stejný rozsah; parita, ne vymyšlená funkce.
 */

import { spawn } from 'node:child_process';
import { existsSync } from 'node:fs';

const APP_API = (process.env.ZION_APP_API_URL ?? 'https://app.zionterranova.com').replace(/\/+$/, '');

/** QTC má 12 desetinných míst (planks); 1 QTC = 1e12 planks. */
export const QTC_PLANKS_PER_COIN = 1e12;

async function fetchJson<T>(url: string, timeoutMs = 9000): Promise<T | null> {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), timeoutMs);
  try {
    const res = await fetch(url, {
      signal: controller.signal,
      headers: { accept: 'application/json' },
    });
    if (!res.ok) return null;
    return (await res.json()) as T;
  } catch {
    return null;
  } finally {
    clearTimeout(timer);
  }
}

/* ── QTC ─────────────────────────────────────────────────────────────── */

export interface QtcHistoryRow {
  direction: 'in' | 'out';
  counterparty: string | null;
  amountQtc: number;
  feeQtc: number;
  height: number | null;
  ts: number | string | null;
  extrinsic: string | null;
}

export interface QtcDetail {
  ok: boolean;
  address: string;
  valid?: boolean;
  balanceQtc: number | null;
  nonce: number | null;
  history: QtcHistoryRow[];
  error?: string;
}

interface RawQtcWallet {
  address?: string;
  valid?: boolean;
  balance?: { free_qtc?: number | string; nonce?: number } | null;
  history?: Array<{
    direction?: string;
    counterparty?: string | null;
    amount_qtc?: number | string;
    fee_qtc?: number | string;
    height?: number;
    ts?: number | string;
    extrinsic?: string | null;
  }>;
}

export async function fetchQtcDetail(address: string): Promise<QtcDetail> {
  const data = await fetchJson<{ ok?: boolean; wallet?: RawQtcWallet }>(
    `${APP_API}/api/qtc?addr=${encodeURIComponent(address)}`,
  );
  const w = data?.wallet;
  if (!w) return { ok: false, address, balanceQtc: null, nonce: null, history: [], error: 'API neodpovědělo' };
  if (w.valid === false) {
    return { ok: true, address, valid: false, balanceQtc: null, nonce: null, history: [] };
  }
  const free = w.balance?.free_qtc;
  return {
    ok: true,
    address,
    valid: true,
    balanceQtc: free === undefined || free === null ? null : Number(free),
    nonce: w.balance?.nonce ?? null,
    history: (w.history ?? []).map((r) => ({
      direction: r.direction === 'out' ? 'out' : 'in',
      counterparty: r.counterparty ?? null,
      amountQtc: Number(r.amount_qtc ?? 0),
      feeQtc: Number(r.fee_qtc ?? 0),
      height: r.height ?? null,
      ts: r.ts ?? null,
      extrinsic: r.extrinsic ?? null,
    })),
  };
}

/* ── PRL ─────────────────────────────────────────────────────────────── */

export interface PrlHistoryRow {
  txid: string | null;
  direction: 'in' | 'out';
  amountPrl: number;
  confirmations: number | null;
  ts: number | string | null;
}

export interface PrlDetail {
  ok: boolean;
  address: string;
  valid?: boolean;
  balancePrl: number | null;
  utxoUnspent: number | null;
  history: PrlHistoryRow[];
  error?: string;
}

interface RawPrlWallet {
  balance?: { confirmed_prl?: number; utxo_unspent?: number; utxo_checked?: number } | null;
  history?: Array<{
    txid?: string;
    direction?: string;
    amount_prl?: number | string;
    confirmations?: number;
    ts?: number | string;
  }>;
}

export async function fetchPrlDetail(address: string): Promise<PrlDetail> {
  const data = await fetchJson<{ ok?: boolean; wallet?: RawPrlWallet }>(
    `${APP_API}/api/prl?addr=${encodeURIComponent(address)}`,
  );
  const w = data?.wallet;
  if (!w) return { ok: false, address, balancePrl: null, utxoUnspent: null, history: [], error: 'API neodpovědělo' };
  const bal = w.balance;
  return {
    ok: true,
    address,
    balancePrl: bal?.confirmed_prl === undefined || bal?.confirmed_prl === null ? null : Number(bal.confirmed_prl),
    utxoUnspent: bal?.utxo_unspent ?? null,
    history: (w.history ?? []).map((r) => ({
      txid: r.txid ?? null,
      direction: r.direction === 'out' ? 'out' : 'in',
      amountPrl: Number(r.amount_prl ?? 0),
      confirmations: r.confirmations ?? null,
      ts: r.ts ?? null,
    })),
  };
}

/* ── QTC send (derive_addr helper) ───────────────────────────────────── */

export interface QtcSendResult {
  ok: boolean;
  txHash?: string;
  error?: string;
}

/**
 * Odešle QTC přes `derive_addr --qtc-send <dest> <planks>`.
 * Mnemonic jde přes STDIN (nikdy argv/`ps`). Částka se převádí na planks
 * (12 desetinných míst). Výstup hledáme `txhash=…`/`extrinsic=…`/`0x…`.
 */
export function qtcSend(
  toolPath: string,
  mnemonic: string,
  destAddress: string,
  amountQtc: number,
): Promise<QtcSendResult> {
  return new Promise((resolve) => {
    if (!existsSync(toolPath)) {
      resolve({ ok: false, error: 'derive_addr není v balíčku' });
      return;
    }
    if (!Number.isFinite(amountQtc) || amountQtc <= 0) {
      resolve({ ok: false, error: 'neplatná částka' });
      return;
    }
    const planks = BigInt(Math.round(amountQtc * QTC_PLANKS_PER_COIN));
    if (planks <= 0n) {
      resolve({ ok: false, error: 'částka je příliš malá' });
      return;
    }
    const child = spawn(toolPath, ['--qtc-send', destAddress, planks.toString()], {
      stdio: ['pipe', 'pipe', 'pipe'],
      windowsHide: true,
    });
    let stdout = '';
    let stderr = '';
    const timer = setTimeout(() => {
      try {
        child.kill('SIGKILL');
      } catch {
        /* ignore */
      }
      resolve({ ok: false, error: 'derive_addr timeout' });
    }, 30_000);
    child.stdout.on('data', (c: Buffer) => {
      stdout += c.toString('utf8');
    });
    child.stderr.on('data', (c: Buffer) => {
      stderr += c.toString('utf8');
    });
    child.on('error', (err) => {
      clearTimeout(timer);
      resolve({ ok: false, error: `spawn: ${err.message}` });
    });
    child.on('close', (code) => {
      clearTimeout(timer);
      const out = `${stdout}\n${stderr}`;
      if (code !== 0) {
        const tail = out.trim().split('\n').filter(Boolean).pop() ?? '';
        resolve({ ok: false, error: tail.slice(0, 200) || `exit ${code}` });
        return;
      }
      const hash =
        stdout.match(/txhash=([0-9a-fA-Fx]+)/i)?.[1] ??
        stdout.match(/extrinsic[=:]\s*([0-9a-fA-Fx]+)/i)?.[1] ??
        stdout.match(/\b(0x[0-9a-fA-F]{16,})\b/)?.[1] ??
        null;
      resolve({ ok: true, txHash: hash ?? undefined });
    });
    // Mnemonic na stdin — zavře se hned po zápisu. Helper může skončit dřív,
    // než ho přečte (chyba hned na startu) → EPIPE na stdin nesmí shodit
    // hlavní proces; výsledek řeší `close`.
    child.stdin.on('error', () => undefined);
    try {
      child.stdin.write(mnemonic.trim() + '\n');
      child.stdin.end();
    } catch {
      /* ignore */
    }
  });
}
