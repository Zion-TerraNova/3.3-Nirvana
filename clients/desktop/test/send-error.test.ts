/** Roztříštěná peněženka těžaře nesmí hlásit „nedostatek prostředků“. */
import test from 'node:test';
import assert from 'node:assert/strict';
import { buildAndSignHybrid, generateMnemonic, maxHybridTxInputs, walletFromSecretAuto } from '@zion/sdk';
import { describeSendError } from '../src/wallet/send-error';

function trySend(payouts: number, zion: number): string {
  const wallet = walletFromSecretAuto(generateMnemonic(256));
  const utxos = Array.from({ length: payouts }, (_, i) => ({
    tx_hash: (i + 1).toString(16).padStart(64, '0'),
    output_index: 0,
    amount: '10000000',
  }));
  try {
    if (wallet.scheme !== 'qzion') throw new Error('expected qzion wallet');
    buildAndSignHybrid({
      wallet,
      utxos,
      to: wallet.address,
      amount: BigInt(zion) * 1_000_000n,
      changeAddress: wallet.address,
    });
    return 'ok';
  } catch (error) {
    return describeSendError(error, utxos, maxHybridTxInputs(2, 0));
  } finally {
    wallet.wipe();
  }
}

test('100 výplat po 10 ZION: 39 ZION projde, 500 ZION poradí konsolidaci', () => {
  assert.equal(trySend(100, 39), 'ok');
  assert.match(trySend(100, 500), /zůstatek stačí.*100 malých plateb.*Konsolidovat/);
});

test('skutečně prázdná peněženka hlásí nedostatek prostředků', () => {
  assert.match(trySend(2, 500), /nedostatek prostředků/);
});

test('ostatní chyby zůstávají beze změny', () => {
  assert.equal(describeSendError(new Error('x'), [], 4), 'send failed: Error: x');
});
