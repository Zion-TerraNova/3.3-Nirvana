/**
 * Testy `WalletVault` — `WalletManager` (SDK) nad OS keychainem, bez Electronu.
 *
 * Ověřuje tři věci, na kterých to stojí:
 *   1. tajemství se v souboru nikdy neobjeví v plaintextu,
 *   2. starý profil (v1, `wallets.enc.json`) se **beze ztráty** migruje
 *      a původní soubor zůstane jako záloha,
 *   3. poškozený profil se přeskočí s důvodem — nikdy tiše nezmizí.
 *
 *   npx tsx --test test/wallet-vault.test.ts
 */

import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import {
  generateWallet,
  isQzionAddress,
  walletFromSecretAuto,
  walletFromSecretKey,
  type KeychainCrypto,
} from '@zion/sdk';

import { WalletVault, secretKind, vaultFiles } from '../src/wallet/vault';

/** Deterministická náhrada `safeStorage` (v1 i v2 používají stejný tvar). */
function fakeKeychain(): KeychainCrypto {
  return {
    encrypt: (plaintext: string) => new Uint8Array(Buffer.from(`kc:${plaintext}`, 'utf8')),
    decrypt: (payload: Uint8Array) => {
      const raw = Buffer.from(payload).toString('utf8');
      if (!raw.startsWith('kc:')) throw new Error('bad_ciphertext');
      return raw.slice(3);
    },
  };
}

/** v1 soubor tak, jak ho psal `KeychainWalletStore` (base64 safeStorage blob). */
function writeV1(
  dir: string,
  wallets: Array<{ id: string; label: string; address: string; createdAt: string; secret?: string }>,
): void {
  const keychain = fakeKeychain();
  const doc = {
    version: 1,
    wallets: wallets.map((w) => ({
      id: w.id,
      label: w.label,
      address: w.address,
      createdAt: w.createdAt,
      ...(w.secret === undefined
        ? {}
        : { secretEnc: Buffer.from(keychain.encrypt(w.secret) as Uint8Array).toString('base64') }),
    })),
  };
  writeFileSync(join(dir, 'wallets.enc.json'), JSON.stringify(doc, null, 2), { mode: 0o600 });
}

function withDir<T>(fn: (dir: string) => Promise<T>): Promise<T> {
  const dir = mkdtempSync(join(tmpdir(), 'zion-vault-'));
  return fn(dir).finally(() => rmSync(dir, { recursive: true, force: true }));
}

function vault(dir: string): WalletVault {
  return new WalletVault({ dir, keychain: fakeKeychain() });
}

test('create: nová peněženka je QZION (zpq1m65), soubor 0600 a bez plaintextu tajemství', () =>
  withDir(async (dir) => {
    const v = vault(dir);
    const wallet = await v.create('Moje');

    assert.equal(wallet.label, 'Moje');
    assert.match(wallet.address, /^zpq1m65[0-9a-z]{59}$/);
    assert.equal(isQzionAddress(wallet.address), true);
    assert.deepEqual(v.list().map((w) => w.address), [wallet.address]);

    const file = vaultFiles(dir).current;
    const raw = readFileSync(file, 'utf8');
    const mode = statSync(file).mode & 0o777;
    // Windows NTFS používá ACL; Node chmod tam neumí nastavit 0600 (stat vrací 0666).
    assert.equal(mode, process.platform === 'win32' ? 0o666 : 0o600);
    assert.match(raw, /kc1:[0-9a-f]+/, 'tajemství je zapečetěné keychainem');
    const mnemonic = await v.revealSeed(wallet.id);
    assert.equal(raw.includes(mnemonic), false, 'žádný plaintext mnemonicu v souboru');
  }));

test('revealSeed: 24-word mnemonic u nové QZION, hex klíč u papírové zálohy', () =>
  withDir(async (dir) => {
    const v = vault(dir);
    const created = await v.create('Nová');
    const mnemonic = await v.revealSeed(created.id);
    assert.equal(mnemonic.split(' ').length, 24);
    const derived = walletFromSecretAuto(mnemonic);
    try {
      assert.equal(derived.address, created.address);
    } finally {
      derived.wipe();
    }

    const imported = await v.importFromSecretKey('Papír', 'cd'.repeat(32));
    assert.equal(await v.revealSeed(imported.id), 'cd'.repeat(32));
    assert.equal(imported.address, walletFromSecretKey('cd'.repeat(32)).address);
  }));

test('importFromMnemonic: stejná slova → stejná adresa; neplatná fráze selže', () =>
  withDir(async (dir) => {
    const v = vault(dir);
    const source = generateWallet(128);
    const imported = await v.importFromMnemonic('Import', source.mnemonic);
    assert.equal(imported.address, source.address);
    await assert.rejects(() => v.importFromMnemonic('X', 'nejsou to slova'), /invalid_mnemonic/);
  }));

test('importFromMnemonic: 24-word QZION seed → zpq1m65 wallet (receive/backup works, CLI keypair refuses safely)', () =>
  withDir(async (dir) => {
    const { generateQzionWallet } = await import('@zion/sdk');
    const v = vault(dir);
    const source = generateQzionWallet();
    const imported = await v.importFromMnemonic('QZION', source.mnemonic!);
    assert.match(imported.address, /^zpq1m65[0-9a-z]{59}$/);
    assert.equal(await v.revealSeed(imported.id), source.mnemonic);
    await assert.rejects(() => v.keypair(imported.id), /hybrid_wallet_send_not_supported/);
    source.wipe();
  }));

test('keypair: legacy adresa odpovídá peněžence (podklad pro CLI wallet file)', () =>
  withDir(async (dir) => {
    const v = vault(dir);
    const wallet = await v.create('CLI', 'legacy');
    assert.match(wallet.address, /^zion1[0-9a-z]{39}$/);
    const pair = await v.keypair(wallet.id);
    assert.equal(pair.address, wallet.address);
    assert.equal(pair.secretKey.length, 64);
    assert.equal(derive(pair.secretKey), wallet.address);
    await assert.rejects(() => v.keypair('w_missing'), /not found/);
  }));

test('persistence: nový vault nad stejným adresářem vidí peněženky', () =>
  withDir(async (dir) => {
    const first = vault(dir);
    const wallet = await first.create('Trvalá');
    const mnemonic = await first.revealSeed(wallet.id);

    const second = vault(dir);
    await second.ensure();
    assert.deepEqual(second.list().map((w) => w.id), [wallet.id]);
    assert.equal(await second.revealSeed(wallet.id), mnemonic);
  }));

test('rename/remove: mění seznam a maže záznam', () =>
  withDir(async (dir) => {
    const v = vault(dir);
    const wallet = await v.create('Staré');
    const renamed = await v.rename(wallet.id, '  Nové  ');
    assert.equal(renamed.label, 'Nové');

    await v.remove(wallet.id);
    assert.deepEqual(v.list(), []);
    await assert.rejects(() => v.revealSeed(wallet.id), /wallet_not_found/);
  }));

test('migrace v1: mnemonic i hex klíč se přenesou, v1 soubor zůstane', () =>
  withDir(async (dir) => {
    const fromMnemonic = generateWallet(128);
    const keyHex = 'ef'.repeat(32);
    const keyAddress = walletFromSecretKey(keyHex).address;
    writeV1(dir, [
      { id: 'w_a', label: 'Ze seedu', address: fromMnemonic.address, createdAt: '2026-01-01T00:00:00.000Z', secret: fromMnemonic.mnemonic },
      { id: 'w_b', label: 'Papír', address: keyAddress, createdAt: '2026-01-02T00:00:00.000Z', secret: keyHex },
    ]);

    const v = vault(dir);
    await v.ensure();

    assert.deepEqual(v.migration, { wallets: 2, skipped: 0 });
    assert.deepEqual(v.list().map((w) => w.label).sort(), ['Papír', 'Ze seedu']);
    assert.deepEqual(v.list().map((w) => w.address).sort(), [fromMnemonic.address, keyAddress].sort());

    // Tajemství zůstává použitelné a v1 soubor je pořád na disku jako záloha.
    const seedWallet = v.list().find((w) => w.address === fromMnemonic.address);
    assert.ok(seedWallet);
    assert.equal(await v.revealSeed(seedWallet.id), fromMnemonic.mnemonic.trim());
    assert.ok(readFileSync(vaultFiles(dir).legacy, 'utf8').includes('secretEnc'));

    // Opakované `ensure` nic nezdvojí.
    const again = vault(dir);
    await again.ensure();
    assert.equal(again.list().length, 2);
    assert.deepEqual(again.migration, { wallets: 0, skipped: 0 });
  }));

test('migrace v1: poškozený a nedešifrovatelný profil se přeskočí s důvodem', () =>
  withDir(async (dir) => {
    const good = generateWallet(128);
    writeV1(dir, [
      { id: 'w_bad', label: 'Rozbitá', address: good.address, createdAt: '2026-01-01T00:00:00.000Z', secret: 'nonsense' },
      { id: 'w_ok', label: 'Dobrá', address: good.address, createdAt: '2026-01-01T00:00:00.000Z', secret: good.mnemonic },
    ]);
    // `nonsense` projde keychainem, ale není mnemonic ani 32B hex → secret_shape.
    const v = vault(dir);
    await v.ensure();

    assert.deepEqual(v.migration, { wallets: 1, skipped: 1 });
    assert.ok(v.problems.some((p) => p.includes('secret_shape')), JSON.stringify(v.problems));
    assert.equal(v.list().length, 1);
  }));

test('migrace v1: neshoda adresy se přeskočí (radši nic než špatná peněženka)', () =>
  withDir(async (dir) => {
    const real = generateWallet(128);
    writeV1(dir, [
      {
        id: 'w_mismatch',
        label: 'Adresa nesedí',
        address: 'zion1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq',
        createdAt: '2026-01-01T00:00:00.000Z',
        secret: real.mnemonic,
      },
    ]);
    const v = vault(dir);
    await v.ensure();
    assert.deepEqual(v.migration, { wallets: 0, skipped: 1 });
    assert.ok(v.problems.some((p) => p.includes('address_mismatch')));
    assert.deepEqual(v.list(), []);
  }));

test('migrace: existující v2 soubor se nikdy nepřepisuje z v1', () =>
  withDir(async (dir) => {
    const v = vault(dir);
    const created = await v.create('Současná');

    const legacy = generateWallet(128);
    writeV1(dir, [
      { id: 'w_old', label: 'Stará', address: legacy.address, createdAt: '2026-01-01T00:00:00.000Z', secret: legacy.mnemonic },
    ]);

    const reopened = vault(dir);
    await reopened.ensure();
    assert.deepEqual(reopened.migration, { wallets: 0, skipped: 0 });
    assert.deepEqual(reopened.list().map((w) => w.id), [created.id]);
  }));

test('secretKind: mnemonic, hex klíč a nesmysl', () => {
  const wallet = generateWallet(128);
  assert.equal(secretKind(wallet.mnemonic), 'mnemonic');
  assert.equal(secretKind(`  ${wallet.mnemonic}  `), 'mnemonic');
  assert.equal(secretKind('ab'.repeat(32)), 'secretKey');
  assert.equal(secretKind('ab'.repeat(31)), 'unknown');
  assert.equal(secretKind('nejsou to slova'), 'unknown');
  assert.equal(secretKind(''), 'unknown');
});

function derive(secretKeyHex: string): string {
  return walletFromSecretKey(secretKeyHex).address;
}
