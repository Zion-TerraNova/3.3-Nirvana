import test from 'node:test';
import assert from 'node:assert/strict';

import {
  compareVersions,
  decideUpdate,
  updaterChannel,
  feedHeaders,
  feedUrl,
  graceEndsAt,
  inLicenceGrace,
} from '../src/update/flow.ts';
import { EDITIONS } from '../src/shared/contract.ts';
import { LICENCE_GRACE_MS } from '../src/update/licence.ts';

const now = Date.UTC(2026, 10, 12);
const validLicence = { key: 'LIC-1', validatedAt: now - 1000, valid: true };
const expiredLicence = { key: 'LIC-1', validatedAt: now - LICENCE_GRACE_MS - 1, valid: true };
const noLicence = { key: null, validatedAt: null, valid: false };

test('compareVersions pozná 1.10.0 > 1.9.9', () => {
  assert.equal(compareVersions('1.10.0', '1.9.9'), 1);
  assert.equal(compareVersions('1.9.9', '1.10.0'), -1);
  assert.equal(compareVersions('3.3.0', '3.3.0'), 0);
  assert.equal(compareVersions('v3.3.1', '3.3.0'), 1);
  assert.equal(compareVersions('3.3.0-beta.1', '3.3.0'), 0);
});

test('grace: 30 dní od posledního ověření', () => {
  assert.equal(inLicenceGrace(validLicence, now), true);
  assert.equal(inLicenceGrace(expiredLicence, now), false);
  assert.equal(inLicenceGrace(noLicence, now), false);
  assert.equal(graceEndsAt(validLicence), validLicence.validatedAt + LICENCE_GRACE_MS);
  assert.equal(graceEndsAt(noLicence), null);
});

test('Public edice dostane aktualizaci bez licence', () => {
  const decision = decideUpdate({
    edition: EDITIONS.public,
    licence: noLicence,
    currentVersion: '3.3.0',
    candidate: { version: '3.3.1', channel: 'stable' },
    channel: 'stable',
    now,
  });
  assert.equal(decision.action, 'update');
});

test('VIP bez licence je blokovaný, ale v grace ne', () => {
  const blocked = decideUpdate({
    edition: EDITIONS.vip,
    licence: noLicence,
    currentVersion: '3.3.0',
    candidate: { version: '3.3.1', channel: 'stable' },
    channel: 'stable',
    now,
  });
  assert.equal(blocked.action, 'blocked-licence');

  const grace = decideUpdate({
    edition: EDITIONS.vip,
    licence: expiredLicence,
    currentVersion: '3.3.0',
    candidate: { version: '3.3.1', channel: 'stable' },
    channel: 'stable',
    now,
  });
  assert.equal(grace.action, 'blocked-licence');

  const ok = decideUpdate({
    edition: EDITIONS.vip,
    licence: validLicence,
    currentVersion: '3.3.0',
    candidate: { version: '3.3.1', channel: 'stable' },
    channel: 'stable',
    now,
  });
  assert.equal(ok.action, 'update');
});

test('starší nebo stejná verze se neinstaluje', () => {
  const decision = decideUpdate({
    edition: EDITIONS.public,
    licence: noLicence,
    currentVersion: '3.3.0',
    candidate: { version: '3.2.9', channel: 'stable' },
    channel: 'stable',
    now,
  });
  assert.equal(decision.action, 'none');
});

test('beta kanál se nenabízí na stable klientovi', () => {
  const decision = decideUpdate({
    edition: EDITIONS.public,
    licence: noLicence,
    currentVersion: '3.3.0',
    candidate: { version: '3.4.0-beta.1', channel: 'beta' },
    channel: 'stable',
    now,
  });
  assert.equal(decision.action, 'none');
});

test('feed: VIP licence-gated, Public GitHub; hlavičky s licenci jen pro VIP', () => {
  assert.ok(feedUrl(EDITIONS.public, 'stable').includes('github.com'));
  assert.ok(feedUrl(EDITIONS.vip, 'stable').includes('updates.zionterranova.com'));
  assert.ok(feedUrl(EDITIONS.vip, 'beta').includes('channel=beta'));
  assert.equal(feedHeaders(EDITIONS.vip, validLicence)['X-License-Key'], 'LIC-1');
  assert.equal(feedHeaders(EDITIONS.public, validLicence)['X-License-Key'], undefined);
});

test('kanál updateru odpovídá souborům, které feed opravdu nese', () => {
  // GitHub release: latest.yml / latest-mac.yml / latest-linux.yml
  assert.equal(updaterChannel(EDITIONS.public, 'stable'), 'latest');
  assert.equal(updaterChannel(EDITIONS.public, 'beta'), 'beta');
  // update-server: stable*.yml / beta*.yml
  assert.equal(updaterChannel(EDITIONS.vip, 'stable'), 'stable');
  assert.equal(updaterChannel(EDITIONS.vip, 'beta'), 'beta');
});
