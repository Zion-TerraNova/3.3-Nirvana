import test from 'node:test';
import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { join } from 'node:path';

import { MinerSupervisor } from '../src/mining/supervisor.ts';

/**
 * F9c — reálný binárk mineru (ne fake skript).
 *
 * `resources/zion-miner` se do repa **necommituje** (D-008) — test se proto
 * přeskočí, když binárka v repu není. Naplní ho
 * `npm run resources` (scripts/fill-resources.mjs z release buildu V31).
 *
 * Co ověřuje: supervisor opravdu spustí binárku z `resources/`, přečte její
 * stdout a ukončí ji — tedy cesta, kterou v 3.2 rozbíjelo „klient nenechá
 * viset proces mineru".
 */
const MINER = join(process.cwd(), 'resources', 'zion-miner');

test(
  'reálný zion-miner se spustí, vypíše help a ukončí se',
  { skip: existsSync(MINER) ? false : 'resources/zion-miner není v repu (D-008) — spusť npm run resources' },
  async () => {
    const lines: string[] = [];
    let exitCode: number | null = null;
    const supervisor = new MinerSupervisor(MINER, {
      onLine: (line) => lines.push(line),
      onExit: (code) => {
        exitCode = code;
      },
    });

    // `--help` vypíše použití a skončí — bez síťové komunikace a bez těžby.
    supervisor.spawn(['--help']);

    const deadline = Date.now() + 15000;
    while (exitCode === null && Date.now() < deadline) {
      await new Promise((r) => setTimeout(r, 100));
    }

    assert.notEqual(exitCode, null, 'miner musí skončit');
    assert.ok(
      lines.some((l) => l.includes('ZION triple-stream stratum miner')),
      `stdout: ${JSON.stringify(lines.slice(0, 5))}`,
    );
    assert.equal(supervisor.running, false);
  },
);
