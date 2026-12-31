/**
 * Testy nových panelů 3.3.x — share log parser, pool/native/AI API wrapper,
 * QTC send helper a dočasný wallet soubor. Bez Electronu, fetch se mockuje.
 *
 *   npx tsx --test test/panels.test.ts
 */

import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdtemp, writeFile, rm, readFile, stat } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createServer } from 'node:net';

import { parseShareLine, ShareEventLog } from '../src/mining/share-events';
import { parseMinerApi } from '../src/mining/stats';
import { fetchPoolInfo, fetchMinerPoolInfo } from '../src/pool/api';
import { fetchQtcDetail, fetchPrlDetail, qtcSend } from '../src/coins/native';
import { aiChat, aiChatAvailable } from '../src/ai/chat';
import { withTempWalletFile } from '../src/wallet/cli';
import { LocalNode } from '../src/node/local-node';

/* ── share event parser ──────────────────────────────────────────────── */

test('share parser: SHARE_ACCEPTED (ZION main stream)', () => {
  const ev = parseShareLine(
    'SHARE_ACCEPTED job=42 height=90412 nonce=98765 algo=kawpow latency_ms=312',
    111,
  );
  assert.ok(ev);
  assert.equal(ev.kind, 'accepted');
  assert.equal(ev.coin, 'ZION');
  assert.equal(ev.algo, 'kawpow');
  assert.equal(ev.height, 90412);
  assert.equal(ev.latencyMs, 312);
  assert.equal(ev.ts, 111);
});

test('share parser: SHARE_REJECTED s reason', () => {
  const ev = parseShareLine(
    'SHARE_REJECTED job=7 height=90410 nonce=1 algo=kawpow reason="stale share"',
  );
  assert.ok(ev);
  assert.equal(ev.kind, 'rejected');
  assert.equal(ev.reason, 'stale share');
});

test('share parser: boost streamy + trinity + block', () => {
  assert.equal(parseShareLine('external_share_accepted coin=qtU status=ok')?.coin, 'QTU');
  assert.equal(
    parseShareLine('external_share_rejected coin=vrsc status=low_diff')?.kind,
    'rejected',
  );
  const trinity = parseShareLine('V3 Trinity: QTU share accepted job=3 nonce=9 height=500');
  assert.equal(trinity?.coin, 'QTU');
  assert.equal(trinity?.height, 500);
  const block = parseShareLine('BLOCK FOUND ZION height=90420 reward=2.5');
  assert.equal(block?.kind, 'block');
  assert.equal(block?.coin, 'ZION');
  assert.equal(block?.height, 90420);
});

test('share parser: ANSI + ne-události vrací null', () => {
  assert.equal(parseShareLine(''), null);
  assert.equal(parseShareLine('miner started, waiting for jobs…'), null);
  const ansi = parseShareLine('\x1b[32mSHARE_ACCEPTED job=1 height=5 nonce=2 algo=x latency_ms=9\x1b[0m');
  assert.equal(ansi?.kind, 'accepted');
});

test('ShareEventLog: ring buffer + tail', () => {
  const log = new ShareEventLog(3);
  for (const line of [
    'SHARE_ACCEPTED job=1 height=1 nonce=1 algo=a latency_ms=1',
    'external_share_accepted coin=QTU status=ok',
    'BLOCK FOUND height=9',
    'SHARE_REJECTED job=2 height=2 nonce=2 algo=a reason="x"',
    'miner heartbeat',
  ]) {
    log.push(line);
  }
  const tail = log.tail(10);
  assert.equal(tail.length, 3); // limit=3, heartbeat není událost
  assert.equal(tail[0].kind, 'accepted'); // QTU (druhý push) — první byl vytlačen
  assert.equal(tail[2].kind, 'rejected');
});

/* ── stats: per-GPU hashrate ─────────────────────────────────────────── */

test('stats parser: gpuHashrate/cpuHashrate z per-stream map', () => {
  const snap = parseMinerApi(
    JSON.stringify({
      algorithms: [
        {
          id: 0,
          name: 'kawpow',
          coin: 'ZION',
          hashrate: { '1min': 100, gpu: { gpu0: 70, gpu1: 30, total: 100 }, cpu: { total: 5 } },
          shares: { accepted: 1, rejected: 0 },
        },
        {
          id: 1,
          name: 'qpow',
          coin: 'QTU',
          hashrate: { '1min': 50, gpu: { gpu0: 50 }, cpu: { total: 0 } },
          shares: { accepted: 1, rejected: 0 },
        },
      ],
    }),
  );
  assert.ok(snap);
  // Per-stream gpu mapy se sčítají (žádný globální hashrate.gpu).
  assert.equal(snap.gpuHashrate.gpu0, 120);
  assert.equal(snap.gpuHashrate.gpu1, 30);
  assert.equal(snap.cpuHashrate, 5);
});

/* ── fetch mock ──────────────────────────────────────────────────────── */

type FetchHandler = (url: string, init?: RequestInit) => { status?: number; body: unknown } | null;

function mockFetch(handler: FetchHandler): () => void {
  const real = globalThis.fetch;
  globalThis.fetch = (async (input: unknown, init?: RequestInit) => {
    const url = typeof input === 'string' ? input : (input as { url: string }).url;
    const r = handler(url, init);
    if (!r) return new Response('not found', { status: 404 });
    return new Response(JSON.stringify(r.body), {
      status: r.status ?? 200,
      headers: { 'content-type': 'application/json' },
    });
  }) as typeof fetch;
  return () => {
    globalThis.fetch = real;
  };
}

/* ── pool API ────────────────────────────────────────────────────────── */

test('pool info: statistiky + PPLNS fee split', async () => {
  const restore = mockFetch((url) => {
    if (url.includes('/coins/zion/stats')) {
      return {
        body: {
          ok: true,
          hashrate: { live: 1_500_000, '1h': 1_200_000 },
          active_miners: 42,
          miners_online: 40,
          shares: { accepted: 900, rejected: 10 },
          blocks: { found: 7, confirmed: 6, pending: 1, orphaned: 0, luck_100: 98.5 },
        },
      };
    }
    if (url.includes('/pplns')) {
      return {
        body: {
          ok: true,
          fee_split_pct: { miner: 89, pool: 1, humanitarian: 5, issobella: 5 },
          miners_in_window: 40,
        },
      };
    }
    return null;
  });
  try {
    const info = await fetchPoolInfo();
    assert.equal(info.ok, true);
    assert.equal(info.stats?.hashrateLive, 1_500_000);
    assert.equal(info.stats?.blocksFound, 7);
    assert.equal(info.stats?.luck100, 98.5);
    assert.deepEqual(info.pplns?.feeSplit, { miner: 89, pool: 1, humanitarian: 5, issobella: 5 });
  } finally {
    restore();
  }
});

test('pool miner: nevyplacené + payouty', async () => {
  const calls: string[] = [];
  const restore = mockFetch((url) => {
    calls.push(url);
    if (url.endsWith('/payouts?limit=20')) {
      return {
        body: {
          coin: 'zion',
          ok: true,
          payouts: [
            { height: 90000, amount_flowers: '2500000', tx_id: 'abc123', ts: 1730000000, status: 'queued' },
            { height: 89900, amount_flowers: '1500000', txid: 'def456', status: 'queued' },
          ],
        },
      };
    }
    // Produkční tvar `/public/v1/miner/zion/<wallet>` (2026-11-24).
    if (url.includes('/public/v1/miner/')) {
      return {
        body: {
          ok: true,
          coin: 'zion',
          wallet: 'zion1test',
          active: true,
          unpaid: '500000',
          unpaid_unit: 'flowers',
          shares: { accepted: 100, rejected: 2 },
          worker_count: 3,
          workers: [{}, {}, {}],
        },
      };
    }
    return null;
  });
  try {
    const info = await fetchMinerPoolInfo('zion1test');
    assert.equal(info.ok, true);
    assert.equal(info.unpaidFlowers, '500000');
    assert.equal(info.unpaidZion, 0.5);
    assert.equal(info.sharesAccepted, 100);
    assert.equal(info.sharesRejected, 2);
    assert.equal(info.workers, 3);
    assert.equal(info.payouts.length, 2);
    assert.equal(info.payouts[0].height, 90000);
    assert.equal(info.payouts[0].txid, 'abc123');
    // Regrese 2026-11-24: bez segmentu coinu vrací pool „echo“ s nulou.
    for (const url of calls) {
      assert.match(url, /\/public\/v1\/miner\/zion\//, `URL bez coinu: ${url}`);
    }
  } finally {
    restore();
  }
});

test('pool miner: pauza klienta (coin=adresa) se neprojeví jako nula', async () => {
  // Přesně to, co vracel špatný endpoint: `coin` = adresa, unpaid 0.
  const restore = mockFetch((url) => {
    if (url.endsWith('/payouts?limit=20')) return { body: { coin: 'zion', ok: true, payouts: [] } };
    if (url.includes('/public/v1/miner/')) {
      return {
        body: {
          ok: true,
          coin: 'zion1test',
          wallet: '',
          active: false,
          unpaid: '0',
          unpaid_unit: 'native',
          est_daily: 0,
          shares: { accepted: 0, rejected: 0 },
          worker_count: 0,
        },
      };
    }
    return null;
  });
  try {
    const info = await fetchMinerPoolInfo('zion1test');
    // `native` jednotka se nesmí dělit milionem (0 zůstane 0, ale 5 by bylo 5).
    assert.equal(info.unpaidZion, 0);
    assert.equal(info.unpaidFlowers, '0');
  } finally {
    restore();
  }
});

test('pool API: fetch failure → ok:false, ne throw', async () => {
  const restore = mockFetch(() => null);
  try {
    const info = await fetchPoolInfo();
    assert.equal(info.ok, false);
    assert.equal(info.stats, null);
    const miner = await fetchMinerPoolInfo('zion1x');
    assert.equal(miner.ok, false);
  } finally {
    restore();
  }
});

/* ── QTC / PRL API ───────────────────────────────────────────────────── */

test('QTC detail: balance + historie', async () => {
  const restore = mockFetch((url) => {
    if (url.includes('/api/qtc')) {
      return {
        body: {
          ok: true,
          wallet: {
            address: 'qzabc',
            valid: true,
            balance: { free_qtc: 1.5, nonce: 7 },
            history: [
              { direction: 'in', counterparty: 'qzsender', amount_qtc: '2.5', height: 100 },
              { direction: 'out', counterparty: 'qzdest', amount_qtc: 1, height: 101 },
            ],
          },
        },
      };
    }
    return null;
  });
  try {
    const qtc = await fetchQtcDetail('qzabc');
    assert.equal(qtc.ok, true);
    assert.equal(qtc.balanceQtc, 1.5);
    assert.equal(qtc.nonce, 7);
    assert.equal(qtc.history.length, 2);
    assert.equal(qtc.history[0].direction, 'in');
    assert.equal(qtc.history[0].amountQtc, 2.5);
  } finally {
    restore();
  }
});

test('PRL detail: balance + historie', async () => {
  const restore = mockFetch((url) => {
    if (url.includes('/api/prl')) {
      return {
        body: {
          ok: true,
          wallet: {
            balance: { confirmed_prl: 3.25, utxo_unspent: 2 },
            history: [{ txid: 'tx1', direction: 'in', amount_prl: 3.25, confirmations: 12 }],
          },
        },
      };
    }
    return null;
  });
  try {
    const prl = await fetchPrlDetail('prl1abc');
    assert.equal(prl.ok, true);
    assert.equal(prl.balancePrl, 3.25);
    assert.equal(prl.utxoUnspent, 2);
    assert.equal(prl.history[0].confirmations, 12);
  } finally {
    restore();
  }
});

/* ── AI chat ─────────────────────────────────────────────────────────── */

test('AI: probe + chat response + offline', async () => {
  let mode: 'ok' | 'offline' | 'error' = 'ok';
  const restore = mockFetch((url, init) => {
    if (init?.method === 'GET') return { body: { available: mode !== 'error' } };
    if (mode === 'ok') return { body: { response: 'Odpověď Hiran.', model: 'hiran-v2' } };
    if (mode === 'offline') return { body: { offline: true, error: 'model spí' } };
    return { status: 500, body: { error: 'boom' } };
  });
  try {
    assert.equal(await aiChatAvailable(), true);
    mode = 'error';
    assert.equal(await aiChatAvailable(), false);
    mode = 'ok';
    const res = await aiChat('Jak funguje fee split?');
    assert.equal(res.ok, true);
    assert.equal(res.answer, 'Odpověď Hiran.');
    assert.equal(res.model, 'hiran-v2');
    mode = 'offline';
    const off = await aiChat('test');
    assert.equal(off.ok, false);
    assert.equal(off.offline, true);
    // Prázdný / příliš dlouhý prompt se neodesílá.
    assert.equal((await aiChat('   ')).ok, false);
    assert.equal((await aiChat('x'.repeat(2001))).ok, false);
  } finally {
    restore();
  }
});

/* ── QTC send helper ─────────────────────────────────────────────────── */

test('qtcSend: neplatné vstupy → ok:false bez spawn', async () => {
  const res1 = await qtcSend('/nonexistent/derive_addr', 'word1 word2', 'qzdest', 1);
  assert.equal(res1.ok, false);
  assert.match(res1.error ?? '', /není v balíčku/);
  const res2 = await qtcSend('/bin/echo', 'mnemonic', 'qzdest', 0);
  assert.equal(res2.ok, false);
  const res3 = await qtcSend('/bin/echo', 'mnemonic', 'qzdest', -5);
  assert.equal(res3.ok, false);
});

// Windows CI nemá /bin/sh; fake helper skripty jsou záměrně POSIX-only
// (reálné Windows balíčky nesou nativní .exe).
const POSIX_SHELL_HELPER =
  process.platform === 'win32' ? { skip: 'fake helper requires POSIX /bin/sh' } : {};

test('qtcSend: fake derive_addr → txhash', POSIX_SHELL_HELPER, async () => {
  const dir = await mkdtemp(join(tmpdir(), 'qtc-send-'));
  const script = join(dir, 'derive_addr');
  try {
    // Fake helper: sežere stdin (mnemonic), vytiskne txhash.
    await writeFile(
      script,
      '#!/bin/sh\ncat > /dev/null\necho "sent ok txhash=0x1234567890abcdef"\n',
      { mode: 0o755 },
    );
    const res = await qtcSend(script, 'abandon abandon abandon', 'qzdest', 1.5);
    assert.equal(res.ok, true);
    assert.equal(res.txHash, '0x1234567890abcdef');

    // Chybový helper.
    await writeFile(script, '#!/bin/sh\necho "ERROR: insufficient funds" >&2\nexit 1\n', {
      mode: 0o755,
    });
    const bad = await qtcSend(script, 'mn', 'qzdest', 1);
    assert.equal(bad.ok, false);
    assert.match(bad.error ?? '', /insufficient/);
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

/* ── dočasný wallet soubor ───────────────────────────────────────────── */

test('withTempWalletFile: baseDir, mode 600, vždy uklidí', async () => {
  const root = await mkdtemp(join(tmpdir(), 'wallet-base-'));
  try {
    let seenPath = '';
    const result = await withTempWalletFile(
      'zion1abc',
      'pubkey',
      'deadbeef',
      async (file) => {
        seenPath = file;
        const content = await readFile(file, 'utf8');
        const parsed = JSON.parse(content) as { secret_key: string };
        assert.equal(parsed.secret_key, 'deadbeef');
        // Windows NTFS spravuje práva ACL; Node chmod tam mění jen read-only bit
        // a stat() vrací 0666, takže 0600 lze ověřovat jen na POSIX.
        const expectedMode = process.platform === 'win32' ? 0o666 : 0o600;
        assert.equal((await stat(file)).mode & 0o777, expectedMode);
        return 'ok';
      },
      root,
    );
    assert.equal(result, 'ok');
    assert.ok(seenPath.startsWith(root));
    // Po callbacku je celý zion-wallet-* adresář pryč.
    const { readdir } = await import('node:fs/promises');
    assert.deepEqual(await readdir(root), []);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

/* ── LocalNode.detail ────────────────────────────────────────────────── */

function freePort(): Promise<number> {
  return new Promise((resolve, reject) => {
    const srv = createServer();
    srv.once('error', reject);
    srv.listen(0, '127.0.0.1', () => {
      const addr = srv.address();
      const port = typeof addr === 'object' && addr ? addr.port : 0;
      srv.close(() => resolve(port));
    });
  });
}

test('LocalNode.detail: neběží → null pole', async () => {
  const node = new LocalNode({
    binaryPath: '/bin/false',
    dataDir: '/tmp',
    rpcAddr: '127.0.0.1:1',
    p2pAddr: '127.0.0.1:2',
    peers: [],
    nodeId: 'test',
  });
  const detail = await node.detail();
  assert.equal(detail.running, false);
  assert.equal(detail.height, null);
  assert.equal(detail.peers, null);
});

test('LocalNode.detail: fake node → height/peers/mempool', POSIX_SHELL_HELPER, async () => {
  const port = await freePort();
  const dir = await mkdtemp(join(tmpdir(), 'fake-node-'));
  const script = join(dir, 'fake-node.sh');
  const js = `require("http").createServer((q,s)=>{let b="";q.on("data",c=>b+=c);q.on("end",()=>{let m="";try{m=JSON.parse(b).method}catch(e){}const r=m==="getChainInfo"?{chain_height:77777}:m==="getPeerInfo"?{peers:[{address:"10.0.0.1:8335",height:77770},{address:"10.0.0.2:8335"}]}:{size:3,bytes:2048};s.setHeader("content-type","application/json");s.end(JSON.stringify({jsonrpc:"2.0",id:1,result:r}))})}).listen(${port},"127.0.0.1")`;
  try {
    await writeFile(script, `#!/bin/sh\nexec node -e '${js}'\n`, { mode: 0o755 });
    const node = new LocalNode({
      binaryPath: script,
      dataDir: dir,
      rpcAddr: `127.0.0.1:${port}`,
      p2pAddr: '127.0.0.1:8335',
      peers: [],
      nodeId: 'test',
    });
    const started = await node.start();
    assert.equal(started.success, true, started.error);
    // Počkej na HTTP server fake nodu.
    let detail = await node.detail();
    for (let i = 0; i < 20 && detail.height == null; i++) {
      await new Promise((r) => setTimeout(r, 150));
      detail = await node.detail();
    }
    assert.equal(detail.running, true);
    assert.equal(detail.height, 77777);
    assert.equal(detail.peers, 2);
    assert.equal(detail.peerList?.length, 2);
    assert.equal(detail.peerList?.[0].address, '10.0.0.1:8335');
    assert.equal(detail.mempoolSize, 3);
    assert.equal(detail.mempoolBytes, 2048);
    await node.stop();
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});
