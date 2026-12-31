/**
 * Nativní integrace ZionEngine v Electron klientu (D-100 / D-102).
 * Bez Electronu — kontroluje kontrakt rendereru, IPC allowlistu a sdílený motiv.
 *
 *   npx tsx --test test/engine-integration.test.ts
 */

import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';

const root = join(import.meta.dirname, '..');
const html = readFileSync(join(root, 'src/renderer/index.html'), 'utf8');
const app = readFileSync(join(root, 'src/renderer/app.ts'), 'utf8');
const ipc = readFileSync(join(root, 'src/main/ipc.ts'), 'utf8');

test('renderer: nativní vstup do ZionEngine a zón v horní liště', () => {
  assert.match(html, /data-app="https:\/\/oasis\.zionterranova\.com"[^>]*>[\s\S]*?ZionEngine/);
  assert.match(html, /id="btn-nirvana"[^>]*title="[^"]*ZionEngine/);
  assert.match(html, /data-app="https:\/\/oasis\.zionterranova\.com\/nirvana"/);
  assert.match(html, /data-app="https:\/\/oasis\.zionterranova\.com\/oasis"/);
  // D-108: apex zionterranova.com je onboard /intro, ZionEngine běží na oasis.zionterranova.com.
  assert.doesNotMatch(html, /data-app="https:\/\/nirvana\.zionterranova\.com"/);
  assert.doesNotMatch(html, /data-app="https:\/\/zionterranova\.com"/);
});

test('renderer: sdílený Dark/Parchment motiv se ZionEngine', () => {
  assert.match(html, /id="btn-theme"/);
  assert.match(html, /\[data-theme='parchment'\]/);
  assert.match(html, /--ze-bg:\s*#05070c/);
  assert.match(html, /--ze-bg:\s*#f0e1be/);
  assert.match(app, /localStorage\.setItem\('zion-theme', theme\)/);
  assert.match(app, /document\.documentElement\.dataset\.theme = theme/);
});

test('IPC: in-app okno povoluje oasis. a pojmenovává ZionEngine', () => {
  assert.match(ipc, /'oasis\.zionterranova\.com'/);
  assert.match(ipc, /ZionEngine · Endurance/);
  assert.match(ipc, /ZionEngine · Nirvana/);
  assert.match(ipc, /ZionEngine · OASIS/);
  // ZIS cookie se vkládá na sdílenou doménu, aby Pass gate na oasis. fungoval.
  assert.match(ipc, /domain: '\.zionterranova\.com'/);
  assert.match(app, /openInApp\('https:\/\/oasis\.zionterranova\.com\/nirvana'\)/);
});
