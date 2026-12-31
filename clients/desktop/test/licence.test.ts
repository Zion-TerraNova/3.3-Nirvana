/**
 * Testy licence store (F9e) — bez Electronu (codec je injektovaný).
 */

import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import {
  FileLicenceStore,
  LICENCE_GRACE_MS,
  graceEndsAt,
  inLicenceGrace,
  looksLikeLicenceKey,
  maskLicenceKey,
  normalizeLicenceKey,
  type LicenceState,
} from '../src/update/licence-store';

// Base64 „šifra“ — testuje cestu, ne kryptografii (tu dělá safeStorage).
const identity = {
  encrypt: (s: string) => `enc:${Buffer.from(s, 'utf8').toString('base64')}`,
  decrypt: (s: string) => Buffer.from(s.replace(/^enc:/, ''), 'base64').toString('utf8'),
};

function withStore(fn: (store: FileLicenceStore, file: string) => void): void {
  const dir = mkdtempSync(join(tmpdir(), 'zion-licence-'));
  const file = join(dir, 'licence.json');
  try {
    fn(new FileLicenceStore(file, identity), file);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

test('looksLikeLicenceKey: tvar ZION-VIP-16', () => {
  assert.equal(looksLikeLicenceKey('ZION-VIP-ABCD-EFGH-JKMN-PQRS'), true);
  assert.equal(looksLikeLicenceKey('zion vip abcd efgh jkmn pqrs'), true);
  assert.equal(looksLikeLicenceKey('ZION-VIP-123'), false);
  assert.equal(looksLikeLicenceKey(''), false);
});

test('normalize/mask: pomlčky a mezery pryč, mask drží prefix i suffix', () => {
  const key = 'ZION-VIP-ABCD-EFGH-JKMN-PQRS';
  assert.equal(normalizeLicenceKey(key), 'ZIONVIPABCDEFGHJKMNPQRS');
  assert.equal(maskLicenceKey(key), 'ZION-VIP-****-****-****-PQRS');
  assert.equal(maskLicenceKey(null), '—');
});

test('FileLicenceStore: uloží klíč šifrovaně a přečte po restartu', () => {
  withStore((store, file) => {
    const state: LicenceState = { key: 'ZIONVIPABCDEFGHJKMNPQRS', validatedAt: 1000, valid: true };
    store.save(state);
    const raw = require('node:fs').readFileSync(file, 'utf8') as string;
    assert.equal(raw.includes('ZIONVIPABCDEFGHJKMNPQRS'), false, 'plaintext klíče nesmí být na disku');
    assert.deepEqual(store.load(), state);
  });
});

test('FileLicenceStore: bez codecu klíč neuloží (fail-closed)', () => {
  const dir = mkdtempSync(join(tmpdir(), 'zion-licence-'));
  try {
    const store = new FileLicenceStore(join(dir, 'licence.json'), null);
    store.save({ key: 'ZIONVIPABCDEFGHJKMNPQRS', validatedAt: 1, valid: true });
    const loaded = store.load();
    assert.equal(loaded.key, null);
    assert.equal(loaded.valid, false);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('grace: 30 dní od validace, pak konec', () => {
  const now = 1_000_000_000_000;
  const state: LicenceState = { key: 'k', validatedAt: now - LICENCE_GRACE_MS + 1000, valid: true };
  assert.equal(inLicenceGrace(state, now), true);
  assert.equal(graceEndsAt(state), state.validatedAt! + LICENCE_GRACE_MS);
  assert.equal(inLicenceGrace({ ...state, validatedAt: now - LICENCE_GRACE_MS - 1 }, now), false);
  assert.equal(inLicenceGrace({ ...state, valid: false }, now), false);
});
