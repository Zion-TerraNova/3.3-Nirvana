/**
 * Testy úklidu po pádu klienta — osiřelé SRBMiner procesy a API port.
 *
 * Cíl: když klient spadne, jeho SRBMiner přežije a drží API port i kartu.
 * Nový klient ho musí ukončit a počkat, až se port uvolní — jinak nový SRB
 * skončí na „API daemon failed to start" a stream/telemetry zmizí.
 */

import assert from 'node:assert/strict';
import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';

import {
  findStaleSrbProcesses,
  isPortFree,
  killStaleSrbProcesses,
  waitForPortFree,
} from '../src/mining/srb-cleanup';

const BIN = '/home/u/clients/desktop/resources/srbminer/SRBMiner-MULTI';

/**
 * Vlastní `/proc` v dočasném adresáři. Testy nesmí číst skutečné procesy
 * hostitele — na macOS `/proc` neexistuje, na Linuxu by zase mohl najít
 * cizí SRBMiner a test by závisel na stavu stroje.
 */
function fakeProc(cmds: Record<string, string | null>): { root: string; cleanup: () => void } {
  const root = mkdtempSync(join(tmpdir(), 'srb-proc-'));
  for (const [pid, cmd] of Object.entries(cmds)) {
    const dir = join(root, pid);
    mkdirSync(dir);
    if (cmd !== null) writeFileSync(join(dir, 'cmdline'), cmd.split(' ').join('\0'));
  }
  return { root, cleanup: () => rmSync(root, { recursive: true, force: true }) };
}

test('najde cizí SRBMiner procesy podle binárky', () => {
  const proc = fakeProc({
    '100': `${BIN} --algorithm quantus`,
    '101': '/usr/bin/firefox',
    '102': `${BIN} --algorithm pearlhash`,
    '103': null, // adresář procesu bez čitelného cmdline
    'ne-pid': `${BIN} --algorithm quantus`,
  });
  try {
    const found = findStaleSrbProcesses(BIN, { pid: 999, procRoot: proc.root });
    assert.deepEqual(found, ['100', '102']);
  } finally {
    proc.cleanup();
  }
});

test('ignoruje vlastní proces', () => {
  const proc = fakeProc({ '100': `${BIN} --algorithm quantus` });
  try {
    const found = findStaleSrbProcesses(BIN, { pid: 100, procRoot: proc.root });
    assert.deepEqual(found, []);
  } finally {
    proc.cleanup();
  }
});

test('ukončí osiřelé procesy (SIGTERM)', () => {
  const proc = fakeProc({ '100': `${BIN} --algorithm quantus` });
  const killed: Array<[number, string]> = [];
  try {
    const stale = killStaleSrbProcesses(BIN, {
      pid: 999,
      procRoot: proc.root,
      kill: (pid, signal) => killed.push([pid, signal]),
    });
    assert.deepEqual(stale, ['100']);
    assert.deepEqual(killed, [[100, 'SIGTERM']]);
  } finally {
    proc.cleanup();
  }
});

test('bez binárky se nic neukončí', () => {
  assert.deepEqual(killStaleSrbProcesses(undefined), []);
});

test('port 0 (epolitní) je volný', async () => {
  assert.equal(await isPortFree(0), true);
});

test('waitForPortFree vrací true pro volný port', async () => {
  assert.equal(await waitForPortFree([0], 1000), true);
});
