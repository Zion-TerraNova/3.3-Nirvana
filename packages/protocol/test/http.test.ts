import assert from 'node:assert/strict';
import { test } from 'node:test';
import { clientIpFromHeaders, rateMapHasCapacity, slidingWindowAllow, type HeadersLike } from '../src/http.ts';

function headers(init: Record<string, string | undefined>): HeadersLike {
  return { get: (name) => init[name.toLowerCase()] ?? null };
}

test('clientIpFromHeaders prefers nginx-overwritten X-Real-IP over spoofed XFF', () => {
  assert.equal(
    clientIpFromHeaders(headers({ 'x-real-ip': '203.0.113.9', 'x-forwarded-for': '1.2.3.4, 198.51.100.1' })),
    '203.0.113.9',
  );
});

test('clientIpFromHeaders uses rightmost nginx-appended XFF entry, not attacker-controlled leftmost', () => {
  assert.equal(
    clientIpFromHeaders(headers({ 'x-forwarded-for': '1.2.3.4, 198.51.100.7, 203.0.113.42' })),
    '203.0.113.42',
  );
  assert.equal(clientIpFromHeaders(headers({ 'x-forwarded-for': ' 203.0.113.42 , ' })), '203.0.113.42');
  assert.equal(clientIpFromHeaders(headers({})), 'unknown');
});

test('clientIpFromHeaders caps key length to protect in-memory map keys', () => {
  assert.equal(clientIpFromHeaders(headers({ 'x-real-ip': 'x'.repeat(500) })).length, 128);
});

test('rateMapHasCapacity allows existing keys and rejects new keys at cap', () => {
  const map = new Map<string, number>([['a', 1]]);
  assert.equal(rateMapHasCapacity(map, 'a', 1), true);
  assert.equal(rateMapHasCapacity(map, 'b', 1), false);
  assert.equal(rateMapHasCapacity(map, 'b', 2), true);
});

test('slidingWindowAllow enforces window limit and bounds total keys', () => {
  const map = new Map<string, number[]>();
  assert.equal(slidingWindowAllow(map, 'a', 1000, 2, 2, 100), true);
  assert.equal(slidingWindowAllow(map, 'a', 1000, 2, 2, 200), true);
  assert.equal(slidingWindowAllow(map, 'a', 1000, 2, 2, 300), false);
  assert.equal(slidingWindowAllow(map, 'b', 1000, 2, 2, 300), true);
  assert.equal(slidingWindowAllow(map, 'c', 1000, 2, 2, 300), false, 'key cap refuses new keys');
  // Window expiry frees capacity for new keys.
  assert.equal(slidingWindowAllow(map, 'c', 1000, 2, 2, 2000), true);
});
