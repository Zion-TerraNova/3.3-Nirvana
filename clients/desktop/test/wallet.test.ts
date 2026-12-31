/**
 * Testy peněženky přes zion CLI (F9d) — injektovaný runner, bez Electronu.
 *
 *   npx tsx --test test/wallet.test.ts
 */

import test from 'node:test';
import assert from 'node:assert/strict';
import {
  isZionAddress,
  parseTxId,
  walletSend,
  walletSendArgs,
  cliFailureReason,
  type SendParams,
  type CliRunnerResult,
} from '../src/wallet/cli';

const params = (overrides: Partial<SendParams> = {}): SendParams => ({
  cliPath: '/resources/zion',
  walletFile: '/tmp/wallet.json',
  to: 'zion1target',
  amount: 5,
  confirmed: true,
  ...overrides,
});

const ok = (stdout: string): CliRunnerResult => ({ ok: true, status: 0, stdout, stderr: '' });

test('walletSendArgs: tvar příkazu (wallet send -w -t -a -f)', () => {
  const args = walletSendArgs(params({ memo: 'TEST', rpc: 'http://127.0.0.1:9445' }));
  assert.deepEqual(args, [
    'wallet', 'send',
    '-w', '/tmp/wallet.json',
    '-t', 'zion1target',
    '-a', '5',
    '-f', 'auto',
    '-m', 'TEST',
    '--rpc', 'http://127.0.0.1:9445',
  ]);
});

test('bez potvrzení se nic neodešle (invariant)', async () => {
  let called = false;
  const res = await walletSend(() => {
    called = true;
    return ok('tx_id: abc');
  }, params({ confirmed: false }));
  assert.equal(called, false);
  assert.equal(res.sent, false);
  assert.match(res.error ?? '', /not confirmed/);
});

test('cíl musí být zion1 / zpq1m65 adresa', async () => {
  let called = false;
  const res = await walletSend(() => {
    called = true;
    return ok('');
  }, params({ to: '0xdead' }));
  assert.equal(called, false);
  assert.match(res.error ?? '', /zion1/);
});

test('exit 0 + tx id = sent (JSON i plaintext tvar)', async () => {
  const idAb = 'ab'.repeat(32);
  const idCd = 'cd'.repeat(32);
  const json = await walletSend(() => ok(`{"accepted":true,"tx_id":"${idAb}"}`), params());
  assert.equal(json.sent, true);
  assert.equal(json.txId, idAb);

  const plain = await walletSend(() => ok(`broadcast OK\n tx_id = ${idCd}`), params());
  assert.equal(plain.sent, true);
  assert.equal(plain.txId, idCd);
});

test('exit 0 BEZ tx id = failure (žádný phantom sent)', async () => {
  const res = await walletSend(() => ok('done'), params());
  assert.equal(res.sent, false);
  assert.match(res.error ?? '', /broadcast unproven/);
});

test('non-zero exit = failure i s tx id ve výstupu', async () => {
  const res = await walletSend(
    () => ({ ok: false, status: 1, stdout: 'tx_id: ' + 'ef'.repeat(32), stderr: 'insufficient funds' }),
    params(),
  );
  assert.equal(res.sent, false);
});

test('parseTxId: 64-hex z různých tvarů', () => {
  const id = '01'.repeat(32);
  assert.equal(parseTxId(`tx_id: ${id}`), id);
  assert.equal(parseTxId(`{"txId":"${id}"}`), id);
  assert.equal(parseTxId(`tx id = ${id}\n`), id);
  assert.equal(parseTxId('nothing here'), null);
});

test('isZionAddress: legacy i QZION tvar, žádné jiné sítě', () => {
  assert.equal(isZionAddress('zion1abc123'), true);
  assert.equal(isZionAddress('zpq1m65abc123'), true);
  assert.equal(isZionAddress('zpq1m87abc123'), false);
  assert.equal(isZionAddress('ZION1abc'), false);
  assert.equal(isZionAddress('zion1'), false);
  assert.equal(isZionAddress('0x1234'), false);
});

test('cliFailureReason: vytáhne důvod z CLI výstupu', () => {
  assert.equal(
    cliFailureReason('Sending 1 ZION\nError: no spendable UTXOs found for address zion1x\n'),
    'no spendable UTXOs found for address zion1x',
  );
  assert.equal(cliFailureReason('Error: UTXO set too fragmented: x'), 'UTXO set too fragmented: x');
  assert.equal(cliFailureReason('Caused by:\n  Operation timed out'), null);
  assert.equal(cliFailureReason(''), null);
});
