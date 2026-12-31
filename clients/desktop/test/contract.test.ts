/**
 * Kontrakt klienta — jedna codebase, dvě edice (CLIENTS.md §2).
 *
 * Test hlídá to, co se v 3.2 rozjelo: edice se nesmí rozejít v kódu, ale
 * jen v configu, a IPC kanály musí být unikátní (duplicitní klíč v objektu
 * tiše přepíše handler a volání pak jde na špatnou větev).
 *
 *   npx tsx --test test/contract.test.ts
 */

import test from 'node:test';
import assert from 'node:assert/strict';

import { EDITIONS, IPC, type Edition } from '../src/shared/contract';

const CHANNELS = Object.entries(IPC) as Array<[string, string]>;

test('IPC: kanály jsou neprázdné, unikátní a bez whitespace', () => {
  assert.ok(CHANNELS.length >= 30, `čekám aspoň 30 kanálů, je ${CHANNELS.length}`);

  const seen = new Map<string, string>();
  for (const [name, channel] of CHANNELS) {
    assert.equal(typeof channel, 'string', name);
    assert.ok(channel.length > 0, `${name} je prázdný`);
    assert.equal(channel, channel.trim(), `${name} má okolní whitespace`);
    const previous = seen.get(channel);
    assert.equal(previous, undefined, `kanál ${channel} je použit dvakrát (${previous} i ${name})`);
    seen.set(channel, name);
  }
});

test('edice: VIP a Public se liší jen configem, ne chybějící položkou', () => {
  const editions: Edition[] = ['vip', 'public'];
  const shapes = editions.map((edition) => Object.keys(EDITIONS[edition]).sort());
  assert.deepEqual(shapes[0], shapes[1], 'obě edice musí mít stejné klíče');

  for (const edition of editions) {
    const config = EDITIONS[edition];
    assert.equal(config.edition, edition);
    assert.ok(config.productName.length > 0);
    assert.ok(config.appId.startsWith('com.zionterranova.'));
    assert.ok(config.boostCoins.length > 0);
    assert.match(config.defaultPool, /:\d+$/, 'pool musí mít port');
    assert.match(config.defaultRpc, /^https?:\/\//, 'RPC musí být URL');
    // `zion wallet send --rpc` bere URL i host:port (CLI schéma stripuje).
    assert.match(config.cliRpc, /^(https?:\/\/)?[^/]+(:\d+)?/, 'CLI RPC musí být URL nebo host:port');
  }

  // Rozdíl edic je v těchto dvou osách — ne v kódu.
  assert.equal(EDITIONS.vip.profitRouter, 'selectable');
  assert.equal(EDITIONS.public.profitRouter, 'fixed');
  assert.equal(EDITIONS.vip.simplifiedUi, false);
  assert.equal(EDITIONS.public.simplifiedUi, true);
  assert.equal(EDITIONS.vip.updateChannel, 'licence-gated');
  assert.equal(EDITIONS.public.updateChannel, 'github');
  assert.notEqual(EDITIONS.vip.appId, EDITIONS.public.appId);
});
