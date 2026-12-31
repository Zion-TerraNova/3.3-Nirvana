import assert from 'node:assert/strict';
import { test } from 'node:test';
import {
  CHAT_MAX_LEN,
  DEFAULT_LANG,
  LANGS,
  LANG_COOKIE,
  MAX_FRAME_BYTES,
  PROTO_VERSION,
  ROOM_ID_RE,
  encodeMessage,
  isLang,
  langCookieDomain,
  langCookieString,
  parseClientMessage,
  pick,
  sanitizeChatText,
} from '../src/index.ts';

test('protokol verze a limity stabilní (332 importérů sdílí jediný kontrakt)', () => {
  assert.equal(PROTO_VERSION, 3);
  assert.equal(DEFAULT_LANG, 'cs');
  assert.equal(LANG_COOKIE, 'zion_lang');
  assert.deepEqual([...LANGS], ['cs', 'en', 'es', 'pt', 'fr']);
  assert.ok(MAX_FRAME_BYTES > 0);
  assert.ok(CHAT_MAX_LEN > 0);
});

test('isLang a pick: cs → en → žádný', () => {
  assert.equal(isLang('cs'), true);
  assert.equal(isLang('fr'), true);
  assert.equal(isLang('de'), false);
  assert.equal(isLang(null), false);
  const text = { cs: 'Ahoj', en: 'Hello', es: 'Hola' };
  assert.equal(pick('cs', text), 'Ahoj');
  assert.equal(pick('en', text), 'Hello');
  assert.equal(pick('es', text), 'Hola');
  assert.equal(pick('pt', text), 'Hello');
  assert.equal(pick('fr', { cs: 'Ahoj', en: 'Hello' }), 'Hello');
});

test('lang cookie: doména jen na .zionterranova.com, jinde host-only', () => {
  assert.equal(langCookieDomain('zionterranova.com'), '; domain=.zionterranova.com');
  assert.equal(langCookieDomain('app.zionterranova.com'), '; domain=.zionterranova.com');
  assert.equal(langCookieDomain('localhost'), '');
  assert.equal(langCookieDomain('127.0.0.1'), '');
  assert.equal(langCookieDomain('evilzionterranova.com'), '');
  assert.equal(
    langCookieString('en', 'pool.zionterranova.com'),
    'zion_lang=en; path=/; max-age=31536000; samesite=lax; domain=.zionterranova.com',
  );
  assert.equal(
    langCookieString('cs', 'localhost'),
    'zion_lang=cs; path=/; max-age=31536000; samesite=lax',
  );
});

test('ROOM_ID_RE: malé písmeno, číslice a pomlčka, max 24 znaků', () => {
  assert.equal(ROOM_ID_RE.test('arena-1'), true);
  assert.equal(ROOM_ID_RE.test('a'.repeat(24)), true);
  assert.equal(ROOM_ID_RE.test('a'.repeat(25)), false);
  assert.equal(ROOM_ID_RE.test('-arena'), false);
  assert.equal(ROOM_ID_RE.test('Arena'), false);
  assert.equal(ROOM_ID_RE.test(''), false);
});

test('sanitizeChatText: řídicí znaky, HTML značky, mezery a strop', () => {
  assert.equal(sanitizeChatText(null), '');
  assert.equal(sanitizeChatText(123), '');
  assert.equal(sanitizeChatText('  ahoj \n  světe  '), 'ahoj světe');
  assert.equal(sanitizeChatText('<b>hi</b>\u0000\u001f'), 'bhi/b');
  assert.equal(sanitizeChatText('x'.repeat(CHAT_MAX_LEN + 50)).length, CHAT_MAX_LEN);
});

test('parseClientMessage: join/leave/chat/ping/input', () => {
  assert.deepEqual(JSON.parse('{"type":"join","room":"arena-1","game":"chat"}'), {
    type: 'join',
    room: 'arena-1',
    game: 'chat',
  });
  assert.deepEqual(parseClientMessage('{"type":"join","room":"arena-1","game":"race"}'), {
    type: 'join',
    room: 'arena-1',
    game: 'race',
  });
  assert.deepEqual(parseClientMessage('{"type":"join","room":"arena-1"}'), {
    type: 'join',
    room: 'arena-1',
  });
  assert.deepEqual(parseClientMessage('{"type":"leave"}'), { type: 'leave' });
  assert.deepEqual(parseClientMessage('{"type":"chat","text":"  ahoj  "}'), {
    type: 'chat',
    text: 'ahoj',
  });
  assert.deepEqual(parseClientMessage('{"type":"ping","t":123}'), { type: 'ping', t: 123 });
  assert.deepEqual(parseClientMessage('{"type":"input","input":{"throttle":2,"steer":-3,"x":9}}'), {
    type: 'input',
    input: { throttle: 1, steer: -1 },
  });
});

test('parseClientMessage: nikdy nevyhazuje a odmítá neplatné rámce', () => {
  assert.equal(parseClientMessage(''), null);
  assert.equal(parseClientMessage('x'.repeat(MAX_FRAME_BYTES + 1)), null);
  assert.equal(parseClientMessage('{not json'), null);
  assert.equal(parseClientMessage('null'), null);
  assert.equal(parseClientMessage('[]'), null);
  assert.equal(parseClientMessage('{"type":"unknown"}'), null);
  assert.equal(parseClientMessage('{"type":"join","room":"BAD ROOM"}'), null);
  assert.equal(parseClientMessage('{"type":"chat","text":"   "}'), null);
  assert.equal(parseClientMessage('{"type":"ping","t":"nope"}'), null);
  assert.equal(parseClientMessage('{"type":"input","input":{}}'), null);
});

test('encodeMessage produkuje JSON serverové zprávy', () => {
  const frame = encodeMessage({ type: 'pong', t: 5, at: 1000 });
  assert.deepEqual(JSON.parse(frame), { type: 'pong', t: 5, at: 1000 });
});
