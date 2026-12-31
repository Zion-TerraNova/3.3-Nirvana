import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdtemp, writeFile, chmod } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import { MinerSupervisor } from '../src/mining/supervisor.ts';

/**
 * E2E supervisora nad **skutečným procesem** (fake miner).
 *
 * Ověřuje invarianty z CLIENTS.md §4, které nejde vidět z unit testu:
 * - proces se opravdu spawnne a běží,
 * - `stop()` ho ukončí (SIGTERM → SIGKILL fallback),
 * - klient nikdy nenechá viset proces mineru,
 * - druhý miner se nespustí, dokud ten první běží.
 */
async function fakeMiner(): Promise<string> {
  const dir = await mkdtemp(join(tmpdir(), 'zion-fake-miner-'));
  const file = join(dir, 'zion-miner');
  // Tiskne jednu řádku po startu a pak spí — aby šel ověřit stdout i zabití.
  await writeFile(file, '#!/bin/sh\necho "MINER_READY"\nwhile true; do sleep 1; done\n');
  await chmod(file, 0o755);
  return file;
}

// Fake miner je POSIX /bin/sh skript; na Windows se appliances/testují
// s nativní .exe binárkou, nikoli přes SHEBANG.
const POSIX_SHELL_HELPER =
  process.platform === 'win32' ? { skip: 'fake miner requires POSIX /bin/sh' } : {};

test('supervisor spawnne proces, čte stdout a ukončí ho', POSIX_SHELL_HELPER, async () => {
  const minerPath = await fakeMiner();
  const lines: string[] = [];
  let exited: { code: number | null } | null = null;
  const supervisor = new MinerSupervisor(minerPath, {
    onLine: (line) => lines.push(line),
    onExit: (code) => {
      exited = { code };
    },
  });

  supervisor.spawn(['--pool', 'pool.zionterranova.com:8444']);
  assert.equal(supervisor.running, true);

  // Počkat na první řádek z procesu.
  const deadline = Date.now() + 5000;
  while (lines.length === 0 && Date.now() < deadline) {
    await new Promise((r) => setTimeout(r, 50));
  }
  assert.ok(lines.some((l) => l.includes('MINER_READY')), `stdout: ${JSON.stringify(lines)}`);

  await supervisor.stop(2000);
  assert.equal(supervisor.running, false);
  assert.ok(exited !== null, 'exit event musí přijít');
});

test('druhý miner se nespustí, dokud běží první', POSIX_SHELL_HELPER, async () => {
  const minerPath = await fakeMiner();
  const supervisor = new MinerSupervisor(minerPath);
  supervisor.spawn([]);
  assert.throws(() => supervisor.spawn([]), /one miner per machine|already running/i);
  await supervisor.stop(2000);
});

test('stop() na neexistujícím procesu je no-op', async () => {
  const supervisor = new MinerSupervisor('/does/not/exist');
  await supervisor.stop(100);
  assert.equal(supervisor.running, false);
});
