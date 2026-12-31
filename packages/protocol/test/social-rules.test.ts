import assert from 'node:assert/strict';
import { test } from 'node:test';
import {
  DM_POLICIES,
  PRESENCE_VISIBILITIES,
  SHARE_KINDS,
  SOCIAL_EDGE_KINDS,
  SOCIAL_TEXT_MAX_LEN,
  SOCIAL_VISIBILITIES,
  canFollow,
  canSeePresence,
  canSendDm,
  canViewProfile,
  hasFriendEdge,
  isBlockPrecedent,
  isBlockedBetween,
  isShareLinkValid,
  normalizeShareTarget,
  sanitizeSocialText,
  type SocialEdge,
  type SocialProfilePolicy,
} from '../src/social-rules.ts';
import * as protocol from '../src/index.ts';

const ALICE = 'user-alice';
const BOB = 'user-bob';
const CAROL = 'user-carol';

const ALL_PUBLIC: SocialProfilePolicy = {
  visibility: 'public',
  presenceVisibility: 'public',
  allowDmFrom: 'everyone',
};
const ALL_FRIENDS: SocialProfilePolicy = {
  visibility: 'friends',
  presenceVisibility: 'friends',
  allowDmFrom: 'friends',
};
const ALL_PRIVATE: SocialProfilePolicy = {
  visibility: 'private',
  presenceVisibility: 'private',
  allowDmFrom: 'none',
};

const edge = (fromUserId: string, toUserId: string, kind: SocialEdge['kind'], state?: SocialEdge['state']): SocialEdge =>
  state ? { fromUserId, toUserId, kind, state } : { fromUserId, toUserId, kind };

test('konstanty a aditivní re-export z index.ts', () => {
  assert.deepEqual([...SOCIAL_EDGE_KINDS], ['FRIEND_REQUEST', 'FRIEND', 'FOLLOW', 'BLOCK']);
  assert.deepEqual([...SOCIAL_VISIBILITIES], ['public', 'friends', 'private']);
  assert.deepEqual([...DM_POLICIES], ['everyone', 'friends', 'none']);
  assert.deepEqual([...PRESENCE_VISIBILITIES], ['public', 'friends', 'private']);
  assert.deepEqual([...SHARE_KINDS], ['world', 'room', 'invite', 'profile']);
  assert.equal(SOCIAL_TEXT_MAX_LEN, 2000);
  assert.equal(protocol.PROTO_VERSION, 3);
  assert.equal(protocol.canSendDm, canSendDm);
  assert.equal(protocol.normalizeShareTarget, normalizeShareTarget);
  assert.equal(protocol.sanitizeSocialText, sanitizeSocialText);
});

test('canSendDm: politika everyone / friends / none, žádost o přátelství není přátelství', () => {
  const friends = [edge(ALICE, BOB, 'FRIEND')];
  assert.equal(canSendDm(ALICE, BOB, [], ALL_PUBLIC), true);
  assert.equal(canSendDm(ALICE, BOB, friends, ALL_FRIENDS), true);
  assert.equal(canSendDm(ALICE, BOB, [edge(BOB, ALICE, 'FRIEND')], ALL_FRIENDS), true);
  assert.equal(canSendDm(ALICE, BOB, [], ALL_FRIENDS), false);
  assert.equal(canSendDm(ALICE, BOB, [edge(ALICE, BOB, 'FRIEND_REQUEST')], ALL_FRIENDS), false);
  assert.equal(canSendDm(ALICE, BOB, [edge(ALICE, BOB, 'FOLLOW')], ALL_FRIENDS), false);
  assert.equal(canSendDm(ALICE, BOB, [edge(ALICE, BOB, 'FRIEND', 'pending')], ALL_FRIENDS), false);
  assert.equal(canSendDm(ALICE, BOB, [edge(ALICE, BOB, 'FRIEND', 'declined')], ALL_FRIENDS), false);
  assert.equal(canSendDm(ALICE, BOB, [edge(ALICE, BOB, 'FRIEND', 'accepted')], ALL_FRIENDS), true);
  assert.equal(canSendDm(ALICE, BOB, friends, ALL_PRIVATE), false);
  assert.equal(canSendDm(ALICE, BOB, [], ALL_PRIVATE), false);
});

test('canSendDm: blok vždy vyhrává v obou směrech, self = false', () => {
  const friendAndBlock = [edge(ALICE, BOB, 'FRIEND'), edge(ALICE, BOB, 'BLOCK')];
  assert.equal(canSendDm(ALICE, BOB, friendAndBlock, ALL_PUBLIC), false);
  assert.equal(canSendDm(ALICE, BOB, [edge(BOB, ALICE, 'BLOCK'), edge(ALICE, BOB, 'FRIEND')], ALL_PUBLIC), false);
  assert.equal(canSendDm(BOB, ALICE, [edge(ALICE, BOB, 'BLOCK')], ALL_PUBLIC), false);
  assert.equal(canSendDm(BOB, ALICE, [edge(BOB, ALICE, 'BLOCK')], ALL_PUBLIC), false);
  assert.equal(canSendDm(ALICE, ALICE, [], ALL_PUBLIC), false);
  assert.equal(canSendDm(ALICE, ALICE, [], ALL_FRIENDS), false);
});

test('canFollow: blok vyhrává, self = false, private zakazuje, přátelství není třeba', () => {
  assert.equal(canFollow(ALICE, BOB, [], ALL_PUBLIC), true);
  assert.equal(canFollow(ALICE, BOB, [], ALL_FRIENDS), true);
  assert.equal(canFollow(ALICE, BOB, [edge(ALICE, BOB, 'FRIEND')], ALL_FRIENDS), true);
  assert.equal(canFollow(ALICE, BOB, [], ALL_PRIVATE), false);
  assert.equal(canFollow(ALICE, BOB, [edge(ALICE, BOB, 'FRIEND')], ALL_PRIVATE), false);
  assert.equal(canFollow(ALICE, BOB, [edge(BOB, ALICE, 'BLOCK')], ALL_PUBLIC), false);
  assert.equal(canFollow(ALICE, BOB, [edge(ALICE, BOB, 'BLOCK')], ALL_FRIENDS), false);
  assert.equal(canFollow(ALICE, ALICE, [], ALL_PUBLIC), false);
});

test('canSeePresence: self true, private jen self, friends přes FRIEND, blok vždy vyhrává', () => {
  for (const profile of [ALL_PUBLIC, ALL_FRIENDS, ALL_PRIVATE]) {
    assert.equal(canSeePresence(ALICE, ALICE, [edge(ALICE, ALICE, 'BLOCK')], profile), true);
  }
  assert.equal(canSeePresence(ALICE, BOB, [], ALL_PUBLIC), true);
  assert.equal(canSeePresence(ALICE, BOB, [], ALL_FRIENDS), false);
  assert.equal(canSeePresence(ALICE, BOB, [edge(ALICE, BOB, 'FRIEND_REQUEST')], ALL_FRIENDS), false);
  assert.equal(canSeePresence(ALICE, BOB, [edge(ALICE, BOB, 'FOLLOW')], ALL_FRIENDS), false);
  assert.equal(canSeePresence(ALICE, BOB, [edge(BOB, ALICE, 'FRIEND')], ALL_FRIENDS), true);
  assert.equal(canSeePresence(ALICE, BOB, [edge(ALICE, BOB, 'FRIEND')], ALL_PRIVATE), false);
  assert.equal(canSeePresence(ALICE, BOB, [edge(ALICE, BOB, 'FRIEND'), edge(BOB, ALICE, 'BLOCK')], ALL_PUBLIC), false);
  assert.equal(canSeePresence(ALICE, BOB, [edge(ALICE, BOB, 'BLOCK')], ALL_FRIENDS), false);
});

test('canViewProfile: konzistentní s viditelností a absolutním blokem', () => {
  for (const profile of [ALL_PUBLIC, ALL_FRIENDS, ALL_PRIVATE]) {
    assert.equal(canViewProfile(ALICE, ALICE, [], profile), true);
  }
  assert.equal(canViewProfile(ALICE, BOB, [], ALL_PUBLIC), true);
  assert.equal(canViewProfile(ALICE, BOB, [], ALL_FRIENDS), false);
  assert.equal(canViewProfile(ALICE, BOB, [edge(ALICE, BOB, 'FRIEND')], ALL_FRIENDS), true);
  assert.equal(canViewProfile(ALICE, BOB, [edge(BOB, ALICE, 'FRIEND')], ALL_FRIENDS), true);
  assert.equal(canViewProfile(ALICE, BOB, [edge(ALICE, BOB, 'FRIEND_REQUEST')], ALL_FRIENDS), false);
  assert.equal(canViewProfile(ALICE, BOB, [edge(ALICE, BOB, 'FOLLOW')], ALL_FRIENDS), false);
  assert.equal(canViewProfile(ALICE, BOB, [edge(ALICE, BOB, 'FRIEND')], ALL_PRIVATE), false);
  assert.equal(canViewProfile(ALICE, BOB, [edge(ALICE, BOB, 'FRIEND'), edge(ALICE, BOB, 'BLOCK')], ALL_PUBLIC), false);
  assert.equal(canViewProfile(ALICE, BOB, [edge(BOB, ALICE, 'BLOCK')], ALL_PUBLIC), false);
});

test('fail-closed: neznámé politiky, prázdná ID a neplatné hrany', () => {
  const broken = { visibility: 'secret', presenceVisibility: 'public', allowDmFrom: 'everyone' } as unknown as SocialProfilePolicy;
  assert.equal(canSendDm(ALICE, BOB, [], broken), false);
  assert.equal(canFollow(ALICE, BOB, [], broken), false);
  assert.equal(canSeePresence(ALICE, BOB, [], broken), false);
  assert.equal(canViewProfile(ALICE, BOB, [], broken), false);
  assert.equal(canSendDm('', BOB, [], ALL_PUBLIC), false);
  assert.equal(canFollow(ALICE, '<script>', [], ALL_PUBLIC), false);
  assert.equal(canViewProfile(ALICE, BOB, null as unknown as SocialEdge[], ALL_PUBLIC), false);
  assert.equal(canSeePresence(ALICE, BOB, null as unknown as SocialEdge[], ALL_PUBLIC), false);
});

test('isBlockedBetween / hasFriendEdge / isBlockPrecedent dokazují přednost bloku', () => {
  const edges: SocialEdge[] = [
    edge(ALICE, BOB, 'FRIEND'),
    edge(ALICE, BOB, 'FOLLOW'),
    edge(BOB, ALICE, 'BLOCK'),
    edge(CAROL, ALICE, 'FRIEND_REQUEST'),
  ];
  assert.equal(isBlockedBetween(ALICE, BOB, edges), true);
  assert.equal(isBlockedBetween(BOB, ALICE, edges), true);
  assert.equal(isBlockedBetween(ALICE, CAROL, edges), false);
  assert.equal(hasFriendEdge(ALICE, BOB, edges), true);
  assert.equal(hasFriendEdge(ALICE, CAROL, edges), false);
  assert.equal(isBlockPrecedent(edges), true);
  assert.equal(isBlockPrecedent([edge(ALICE, BOB, 'FRIEND'), edge(ALICE, BOB, 'FOLLOW')]), false);
  assert.equal(isBlockPrecedent([edge(ALICE, BOB, 'BLOCK')]), false);
  assert.equal(isBlockPrecedent([edge(ALICE, BOB, 'BLOCK'), edge(CAROL, ALICE, 'FOLLOW')]), false);
  // Blok převáží i přátelství v obou směrech napříč všemi čtyřmi funkcemi.
  assert.equal(canSendDm(ALICE, BOB, edges, ALL_PUBLIC), false);
  assert.equal(canFollow(ALICE, BOB, edges, ALL_PUBLIC), false);
  assert.equal(canSeePresence(ALICE, BOB, edges, ALL_PUBLIC), false);
  assert.equal(canViewProfile(ALICE, BOB, edges, ALL_PUBLIC), false);
});

test('normalizeShareTarget: bílá listina všech čtyř kind', () => {
  assert.deepEqual(normalizeShareTarget({ kind: 'world', worldId: 'oasis-1' }), { kind: 'world', worldId: 'oasis-1' });
  assert.deepEqual(normalizeShareTarget({ kind: 'world', worldId: 'oasis-1', at: '12.5,-3,7' }), {
    kind: 'world', worldId: 'oasis-1', at: '12.5,-3,7',
  });
  assert.deepEqual(normalizeShareTarget({ kind: 'room', roomId: 'arena-1' }), { kind: 'room', roomId: 'arena-1' });
  assert.deepEqual(normalizeShareTarget({ kind: 'invite', roomId: 'arena-1', toUserId: 'user-bob' }), {
    kind: 'invite', roomId: 'arena-1', toUserId: 'user-bob',
  });
  assert.deepEqual(normalizeShareTarget({ kind: 'profile', userId: 'user-alice' }), { kind: 'profile', userId: 'user-alice' });
  assert.deepEqual(normalizeShareTarget({ kind: 'profile', userId: ' user-alice ' }), { kind: 'profile', userId: 'user-alice' });
  assert.equal(normalizeShareTarget({ kind: ' profile ', userId: 'user-alice' }), null);
});

test('normalizeShareTarget: odmítá neznámé klíče, URL, HTML, skripty a limits', () => {
  const reject: unknown[] = [
    null, undefined, 'world', 42, [], {},
    { kind: 'unknown', worldId: 'oasis-1' },
    { kind: 'world', worldId: 'oasis-1', href: 'https://evil.example' },
    { kind: 'world', worldId: 'oasis-1', html: '<img src=x onerror=alert(1)>' },
    JSON.parse('{"kind":"profile","userId":"user-alice","__proto__":{"polluted":true}}'),
    { kind: 'profile', userId: 'user-alice', constructor: 'evil' },
    { kind: 'world', worldId: 'https://evil.example' },
    { kind: 'world', worldId: '<script>alert(1)</script>' },
    { kind: 'world', worldId: 'javascript:alert(1)' },
    { kind: 'world', worldId: 'a'.repeat(65) },
    { kind: 'world', worldId: '' },
    { kind: 'world', worldId: 'oasis-1', at: '1,2,<script>' },
    { kind: 'world', worldId: 'oasis-1', at: 'a,b,c' },
    { kind: 'room', roomId: 'BAD ROOM' },
    { kind: 'room', roomId: 'a'.repeat(25) },
    { kind: 'invite', roomId: 'arena-1', toUserId: '<svg>' },
    { kind: 'invite', roomId: 'arena-1', toUserId: 'a'.repeat(65) },
    { kind: 'profile', userId: '../etc/passwd' },
  ];
  for (const value of reject) {
    assert.equal(normalizeShareTarget(value), null, `měl odmítnout: ${JSON.stringify(value)}`);
  }
});

test('isShareLinkValid: token, cíl, expirace a odvolání', () => {
  const now = 1_800_000_000_000;
  const link = {
    token: 'share-token-123',
    target: { kind: 'world', worldId: 'oasis-1' },
    expiresAt: now + 60_000,
  };
  assert.equal(isShareLinkValid(link, now), true);
  // Hranice expirace je strikní: expiresAt > now.
  assert.equal(isShareLinkValid(link, now + 60_000), false);
  assert.equal(isShareLinkValid(link, now + 60_001), false);
  assert.equal(isShareLinkValid({ ...link, revokedAt: now + 999_999 }, now), false);
  assert.equal(isShareLinkValid({ ...link, revokedAt: 0 }, now), false);
  assert.equal(isShareLinkValid({ ...link, revokedAt: 'yes' }, now), false);
  assert.equal(isShareLinkValid({ ...link, token: '' }, now), false);
  assert.equal(isShareLinkValid({ ...link, token: 'bad token/../../' }, now), false);
  assert.equal(isShareLinkValid({ ...link, target: null }, now), false);
  assert.equal(isShareLinkValid({ ...link, target: { kind: 'room', roomId: '../evil' } }, now), false);
  assert.equal(isShareLinkValid({ ...link, expiresAt: Number.NaN }, now), false);
  assert.equal(isShareLinkValid(link, Number.POSITIVE_INFINITY), false);
});

test('sanitizeSocialText: trim, řídicí znaky, HTML, nové řádky a strop', () => {
  assert.equal(sanitizeSocialText(null), '');
  assert.equal(sanitizeSocialText(123), '');
  assert.equal(sanitizeSocialText('   ahoj \n světe   '), 'ahoj \n světe');
  assert.equal(sanitizeSocialText('a\r\n\r\nb'), 'a\n\nb');
  assert.equal(sanitizeSocialText('a\n\n\n\n\nb'), 'a\n\nb');
  assert.equal(sanitizeSocialText('a\u0000\u0007\u001f\u007fb'), 'ab');
  assert.equal(sanitizeSocialText('<b>ahoj</b> <script>x</script>'), 'bahoj/b scriptx/script');
  assert.equal(sanitizeSocialText('a\t\t  b'), 'a b');
  assert.equal(sanitizeSocialText('x'.repeat(SOCIAL_TEXT_MAX_LEN + 250)).length, SOCIAL_TEXT_MAX_LEN);
  assert.equal(sanitizeSocialText('  '), '');
});

test('čistota a determinismus: vstupy se nemění, výsledky jsou stabilní', () => {
  const edges: SocialEdge[] = Object.freeze([
    Object.freeze(edge(ALICE, BOB, 'FRIEND')),
    Object.freeze(edge(ALICE, BOB, 'BLOCK')),
  ]) as unknown as SocialEdge[];
  const profile: SocialProfilePolicy = Object.freeze({ ...ALL_FRIENDS });
  const target = Object.freeze({ kind: 'profile', userId: 'user-alice' });
  const link = Object.freeze({ token: 'tok-1', target, expiresAt: 2000 });

  const snapshot = JSON.stringify({ edges, profile, target, link });
  for (let i = 0; i < 3; i++) {
    assert.equal(canSendDm(ALICE, BOB, edges, profile), false);
    assert.equal(canFollow(ALICE, BOB, edges, profile), false);
    assert.equal(canSeePresence(ALICE, BOB, edges, profile), false);
    assert.equal(canViewProfile(ALICE, BOB, edges, profile), false);
    assert.equal(isBlockPrecedent(edges), true);
    assert.equal(isShareLinkValid(link, 1000), true);
    assert.deepEqual(normalizeShareTarget(target), { kind: 'profile', userId: 'user-alice' });
    assert.equal(sanitizeSocialText('  čistý \n\n\n text  '), 'čistý \n\n text');
  }
  assert.equal(JSON.stringify({ edges, profile, target, link }), snapshot);
});
