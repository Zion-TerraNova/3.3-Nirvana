import test from 'node:test';
import assert from 'node:assert/strict';

import {
  ZisLoginCoordinator,
  buildZisLoginUrl,
  createLoginState,
  parseCallback,
} from '../src/wallet/zis-login.ts';

test('state je dostatečně dlouhý a unikátní', () => {
  const a = createLoginState();
  const b = createLoginState();
  assert.equal(a.length, 32);
  assert.notEqual(a, b);
  assert.match(a, /^[0-9a-f]{32}$/);
});

test('login URL nese redirect, state a response_type', () => {
  const url = new URL(
    buildZisLoginUrl({ zisUrl: 'https://auth.zionterranova.com/', state: 'abc', redirectUri: 'http://127.0.0.1:5555/callback' }),
  );
  assert.equal(url.searchParams.get('redirect'), 'http://127.0.0.1:5555/callback');
  assert.equal(url.searchParams.get('state'), 'abc');
  assert.equal(url.searchParams.get('response_type'), 'token');
  assert.equal(url.searchParams.get('client'), 'zion-desktop');
});

test('callback bez správného state se odmítne (CSRF)', () => {
  const ok = parseCallback('http://127.0.0.1:1/callback?state=abc&token=' + 'x'.repeat(40), 'abc');
  assert.equal(ok.ok, true);
  const bad = parseCallback('http://127.0.0.1:1/callback?state=other&token=' + 'x'.repeat(40), 'abc');
  assert.equal(bad.ok, false);
  assert.equal(bad.ok === false && bad.error, 'state-mismatch');
});

test('callback bez tokenu se odmítne', () => {
  const res = parseCallback('http://127.0.0.1:1/callback?state=abc', 'abc');
  assert.equal(res.ok, false);
  assert.equal(res.ok === false && res.error, 'missing-token');
});

test('callback bere i token v query pod jiným názvem', () => {
  const token = 'y'.repeat(64);
  const res = parseCallback(`http://127.0.0.1:1/callback?state=abc&session=${token}`, 'abc');
  assert.equal(res.ok, true);
  assert.equal(res.ok && res.token, token);
});

test('koordinátor přijme callback na 127.0.0.1 a vrátí token', async () => {
  const coordinator = new ZisLoginCoordinator({ zisUrl: 'https://auth.zionterranova.com' });
  const url = await coordinator.start();
  const redirect = new URL(url).searchParams.get('redirect')!;
  const state = new URL(url).searchParams.get('state')!;
  const waiting = coordinator.waitForToken();

  const res = await fetch(`${redirect}?state=${state}&token=${'z'.repeat(64)}`);
  assert.equal(res.status, 200);
  const html = await res.text();
  assert.ok(html.includes('Přihlášeno'));
  assert.ok(!html.includes('z'.repeat(64)), 'token nesmí být v HTML odpovědi');

  const result = await waiting;
  assert.equal(result.ok, true);
  assert.equal(result.ok && result.token, 'z'.repeat(64));
});

test('koordinátor po chybném state selže a zavře listener', async () => {
  const coordinator = new ZisLoginCoordinator({ zisUrl: 'https://auth.zionterranova.com' });
  const url = await coordinator.start();
  const redirect = new URL(url).searchParams.get('redirect')!;
  const waiting = coordinator.waitForToken();
  const res = await fetch(`${redirect}?state=wrong&token=${'q'.repeat(64)}`);
  assert.equal(res.status, 400);
  const result = await waiting;
  assert.equal(result.ok, false);
  assert.equal(result.ok === false && result.error, 'state-mismatch');
});

test('jiná cesta než /callback je 404', async () => {
  const coordinator = new ZisLoginCoordinator({ zisUrl: 'https://auth.zionterranova.com' });
  const url = await coordinator.start();
  const origin = new URL(url).searchParams.get('redirect')!.replace('/callback', '');
  const res = await fetch(`${origin}/cokoliv`);
  assert.equal(res.status, 404);
  coordinator.cancel();
});
