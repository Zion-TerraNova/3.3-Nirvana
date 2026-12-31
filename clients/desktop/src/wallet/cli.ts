/**
 * Peněženka přes `zion` CLI (F9d).
 *
 * Invariant (CLIENTS.md §5): **payout cesta jen přes `zion` CLI** — klient
 * neskládá raw transakci vlastní rukou (na rozdíl od 3.2 `utxo-builder.js`,
 * který se nepřebírá). Podpis a výběr UTXO dělá native v3 TX builder v CLI.
 *
 * Důkaz broadcastu (lekce z 3.2): úspěch **jen** když exit 0 **a** parsovatelný
 * tx id — exit 0 bez důkazu je failure, ne „sent“.
 *
 * Bez Electronu — runner je injektovaný (testy = fake stdout/exit).
 */

export interface CliRunnerResult {
  ok: boolean;
  status: number | null;
  stdout: string;
  stderr: string;
}

export type CliRunner = (args: readonly string[]) => Promise<CliRunnerResult> | CliRunnerResult;

/** Adresa na stejné síti = legacy `zion1…` nebo mainnet QZION `zpq1m65…`. */
export function isZionAddress(address: string): boolean {
  return /^(zion1[0-9a-z]+|zpq1m65[0-9a-z]+)$/.test(address.trim());
}

export interface SendParams {
  /** Cesta k `zion` CLI (resources/zion). */
  cliPath: string;
  /** Soubor peněženky (JSON `{address, public_key, secret_key}`, mode 600). */
  walletFile: string;
  to: string;
  /** Částka v ZION (ne flowers). */
  amount: number;
  memo?: string;
  rpc?: string;
  fee?: string;
  /** Uživatel výslovně potvrdil v UI (renderer dialog). Bez true se nic neodešle. */
  confirmed: boolean;
}

export interface SendResult {
  sent: boolean;
  txId: string | null;
  error?: string;
}

/** Parsuje tx id z výstupu CLI (řádek `tx_id: <hex64>` / `txid <hex64>` / JSON). */
export function parseTxId(output: string): string | null {
  const hex64 = /[0-9a-f]{64}/i;
  const jsonMatch = output.match(/"tx[_\s-]?id"?\s*[:=]\s*"([0-9a-f]{64})"/i);
  if (jsonMatch) return jsonMatch[1];
  const lineMatch = output.match(/(?:tx[_\s-]?id|transaction[_\s-]?id)\s*[:=]?\s*([0-9a-f]{64})/i);
  if (lineMatch) return lineMatch[1];
  const bare = output.match(hex64);
  return bare ? bare[0] : null;
}

export function walletSendArgs(p: SendParams): string[] {
  const args = ['wallet', 'send', '-w', p.walletFile, '-t', p.to, '-a', String(p.amount), '-f', p.fee ?? 'auto'];
  if (p.memo) args.push('-m', p.memo);
  if (p.rpc) args.push('--rpc', p.rpc);
  return args;
}

/**
 * Odešle transakci přes CLI — **jen** s explicitním `confirmed: true`
 * (potvrzení v rendereru; main ho vynucuje znovu — žádný „dialog fail → proceed“).
 */
export async function walletSend(runner: CliRunner, p: SendParams): Promise<SendResult> {
  if (!p.confirmed) return { sent: false, txId: null, error: 'not confirmed by user' };
  if (!isZionAddress(p.to)) return { sent: false, txId: null, error: 'target must be a zion1… or zpq1m65… address' };
  if (!(p.amount > 0) || !Number.isFinite(p.amount)) {
    return { sent: false, txId: null, error: 'amount must be a positive number' };
  }

  const res = await runner(walletSendArgs(p));
  const output = `${res.stdout}\n${res.stderr}`;
  const txId = parseTxId(output);
  if (res.ok && res.status === 0 && txId) {
    return { sent: true, txId };
  }
  // Exit 0 bez tx id = **failure** (žádný phantom „sent“ — lekce z 3.2 payoutů).
  // Do chyby se dostane i důvod z CLI (fragmentace, málo prostředků, RPC) —
  // bez něj UI ukazovalo jen „broadcast unproven“ a uživatel nevěděl proč.
  const reason = cliFailureReason(output);
  const base = `broadcast unproven (exit ${res.status}, tx id ${txId ? 'nalezen' : 'chybí'})`;
  return { sent: false, txId, error: reason ? `${reason} — ${base}` : base };
}

/** První smysluplná chybová řádka z výstupu CLI (bez `Caused by` hlavičky). */
export function cliFailureReason(output: string): string | null {
  for (const raw of output.split(/\r?\n/)) {
    const line = raw.trim();
    if (!line) continue;
    if (/^caused by:/i.test(line)) continue;
    if (/^error:\s*/i.test(line)) return line.replace(/^error:\s*/i, '').trim();
    if (/insufficient|fragmented|no spendable|failed to/i.test(line)) return line;
  }
  return null;
}

/*
 * Poznámka (2026-11-18): dřív tu byl `walletBalance()` helper volající
 * `zion wallet balance -w <file>`. Reálné CLI vyžaduje `--chain <chain>
 * --address <addr>` a `-w`/`--rpc` vůbec nezná (ověřeno `--help` na binárce
 * 3.3), takže helper nemohl nikdy fungovat — a main proces ho nepoužíval
 * (zůstatek jde přes `balanceViaRpc` v `main/ipc.ts`). Smazán, aby test
 * neověřoval neexistující kontrakt.
 */

/* ── Dočasný soubor peněženky pro CLI ─────────────────────────────── */

/**
 * Materializuje `{address, public_key, secret_key}` do dočasného souboru
 * (mode 600), spustí callback a **vždy** soubor smaže (i při chybě).
 * Tajemství z keychainu se tak dostane k CLI bez uložení na disku navždy.
 */
export async function withTempWalletFile<T>(
  address: string,
  publicKey: string,
  secretKeyHex: string,
  fn: (walletFile: string) => Promise<T> | T,
  baseDir?: string,
): Promise<T> {
  const { mkdtemp, writeFile, rm } = await import('node:fs/promises');
  const { tmpdir } = await import('node:os');
  const { join } = await import('node:path');
  // `userData/tmp` (0700) přednostně — `os.tmpdir()` je sdílený a na Linuxu
  // world-readable; tajemství peněženky tam nepatří déle než na dobu běhu CLI.
  const root = baseDir ?? tmpdir();
  const dir = await mkdtemp(join(root, 'zion-wallet-'));
  const file = join(dir, 'wallet.json');
  try {
    await writeFile(
      file,
      JSON.stringify({ address, public_key: publicKey, secret_key: secretKeyHex.replace(/^0x/, '') }),
      { mode: 0o600 },
    );
    return await fn(file);
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
}

export interface ConsolidateParams {
  cliPath: string;
  walletFile: string;
  rounds?: number;
  targetUtxos?: number;
  rpc?: string;
  confirmed: boolean;
}

/** Konsolidace UTXO setu přes CLI (`zion wallet consolidate`) — jen s potvrzením. */
export async function walletConsolidate(runner: CliRunner, p: ConsolidateParams): Promise<SendResult> {
  if (!p.confirmed) return { sent: false, txId: null, error: 'not confirmed by user' };
  const args = ['wallet', 'consolidate', '--wallet', p.walletFile];
  if (p.rounds !== undefined) args.push('--rounds', String(p.rounds));
  if (p.targetUtxos !== undefined) args.push('--target-utxos', String(p.targetUtxos));
  if (p.rpc) args.push('--rpc', p.rpc);
  const res = await runner(args);
  const output = `${res.stdout}\n${res.stderr}`;
  const txId = parseTxId(output);
  if (res.ok && res.status === 0 && txId) return { sent: true, txId };
  return { sent: false, txId, error: `consolidation unproven (exit ${res.status})` };
}

/* ── Reálný runner (Node) ─────────────────────────────────────────── */

/** Synchronní runner nad `node:child_process` — použitý v main procesu. */
export function nodeCliRunner(cliPath: string, timeoutMs = 120_000): CliRunner {
  // Injektujeme zde, aby testy mohly používat fake runner (bez child_process).
  // eslint-disable-next-line @typescript-eslint/no-require-imports
  const { spawnSync } = require('node:child_process') as typeof import('node:child_process');
  return (args) => {
    const res = spawnSync(cliPath, args, { encoding: 'utf8', timeout: timeoutMs, windowsHide: true });
    return { ok: !res.error, status: res.status, stdout: res.stdout ?? '', stderr: res.stderr ?? '' };
  };
}

/**
 * Asynchronní runner (main proces) — `spawnSync` blokoval UI až na 120 s
 * (send/consolidate). `execFile` nechá event loop běžet a vrací stejný tvar.
 */
/** Runner, který umí poslat data na STDIN (mnemonic nikdy v argv). */
export type StdinCliRunner = (args: readonly string[], input: string) => Promise<CliRunnerResult>;

export function nodeStdinCliRunner(cliPath: string, timeoutMs = 60_000): StdinCliRunner {
  // eslint-disable-next-line @typescript-eslint/no-require-imports
  const { execFile } = require('node:child_process') as typeof import('node:child_process');
  return (args, input) =>
    new Promise((resolve) => {
      const child = execFile(
        cliPath,
        args as string[],
        { encoding: 'utf8', timeout: timeoutMs, windowsHide: true, maxBuffer: 8 * 1024 * 1024 },
        (err, stdout, stderr) => {
          const errno = err as (NodeJS.ErrnoException & { code?: number | string }) | null;
          const exitCode = errno && typeof errno.code === 'number' ? errno.code : null;
          // Úspěch = exit 0. `null` (žádná chyba) se dřív hlásil jako „není 0"
          // a send/derive se pak tvářil jako selhání i po úspěšném běhu.
          resolve({ ok: !err, status: err ? exitCode : 0, stdout: stdout ?? '', stderr: stderr ?? '' });
        },
      );
      // Zavřít stdin vždy — jinak proces čeká na EOF a spadne do timeoutu.
      child.stdin?.on('error', () => undefined);
      child.stdin?.end(input.endsWith('\n') ? input : `${input}\n`);
    });
}

export function nodeCliRunnerAsync(cliPath: string, timeoutMs = 120_000): CliRunner {
  // eslint-disable-next-line @typescript-eslint/no-require-imports
  const { execFile } = require('node:child_process') as typeof import('node:child_process');
  return (args) =>
    new Promise<CliRunnerResult>((resolve) => {
      execFile(
        cliPath,
        args as string[],
        { encoding: 'utf8', timeout: timeoutMs, windowsHide: true, maxBuffer: 8 * 1024 * 1024 },
        (err, stdout, stderr) => {
          const errno = err as (NodeJS.ErrnoException & { code?: number | string }) | null;
          const exitCode = errno && typeof errno.code === 'number' ? errno.code : null;
          resolve({
            // `ok` = proces vůbec vznikl; non-zero exit je výsledek, ne pád runneru.
            ok: err === null || exitCode !== null,
            status: exitCode,
            stdout: stdout ?? '',
            stderr: stderr ?? '',
          });
        },
      );
    });
}
