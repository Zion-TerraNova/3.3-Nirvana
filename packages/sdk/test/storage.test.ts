/**
 * Úložiště peněženky — Memory / Web / Electron.
 *
 * Electron storage se testuje v Node s **injektovaným** `safeStorage` a
 * dočasným adresářem: ověřuje se cesta `<key>.enc` (kompatibilní s 3.2),
 * práva 0600, atomicita zápisu a odmítnutí nešifrovaného backendu.
 *
 *   npm test -w @zion/sdk
 */

import assert from "node:assert/strict";
import fs, { mkdtempSync, readFileSync, readdirSync, rmSync, statSync } from "node:fs";
import { syncBuiltinESMExports } from "node:module";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";

import { ElectronStorage, type SafeStorageLike } from "../src/storage-electron";
import { MemoryStorage, WebStorage } from "../src/storage";

function tempDir(): string {
  return mkdtempSync(join(tmpdir(), "zion-sdk-storage-"));
}

/** Deterministická náhrada Electron `safeStorage` — jen pro test. */
function fakeSafeStorage(options: { available?: boolean; backend?: string } = {}): SafeStorageLike {
  return {
    isEncryptionAvailable: () => options.available ?? true,
    getSelectedStorageBackend: () => options.backend ?? "kwallet6",
    encryptString: (text: string) => new Uint8Array(Buffer.from(`enc:${text}`, "utf8")),
    decryptString: (buffer: Uint8Array) => {
      const raw = Buffer.from(buffer).toString("utf8");
      if (!raw.startsWith("enc:")) throw new Error("bad_ciphertext");
      return raw.slice(4);
    },
  };
}

test("MemoryStorage: set/get/remove a výpis klíčů", async () => {
  const storage = new MemoryStorage();
  assert.equal(await storage.getItem("k"), null);
  await storage.setItem("k", "v");
  assert.equal(await storage.getItem("k"), "v");
  assert.deepEqual(storage.keys(), ["k"]);
  await storage.removeItem("k");
  assert.equal(await storage.getItem("k"), null);
});

test("WebStorage mimo prohlížeč: čte null, zápis odmítne", async () => {
  const storage = new WebStorage();
  assert.equal(await storage.getItem("zion_wallet_index"), null);
  await assert.rejects(() => storage.setItem("zion_wallet_index", "[]"), /localstorage_unavailable/);
  await assert.rejects(() => storage.removeItem("zion_wallet_index"), /localstorage_unavailable/);
});

test("ElectronStorage: roundtrip do <key>.enc s právy 0600", async () => {
  const dir = tempDir();
  try {
    const storage = new ElectronStorage({ safeStorage: fakeSafeStorage(), dir });
    assert.equal(await storage.getItem("zion_wallet_index"), null);

    await storage.setItem("zion_wallet_index", '["w_1"]');
    assert.equal(await storage.getItem("zion_wallet_index"), '["w_1"]');

    const files = readdirSync(dir);
    assert.deepEqual(files, ["zion_wallet_index.enc"]);
    const mode = statSync(join(dir, "zion_wallet_index.enc")).mode & 0o777;
    assert.equal(mode, 0o600);

    await storage.removeItem("zion_wallet_index");
    assert.equal(await storage.getItem("zion_wallet_index"), null);
    assert.deepEqual(readdirSync(dir), []);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("ElectronStorage: obsah souboru je šifrovaný blob, ne plaintext", async () => {
  const dir = tempDir();
  try {
    const storage = new ElectronStorage({ safeStorage: fakeSafeStorage(), dir });
    await storage.setItem("zion_wallet_w_1", '{"address":"zion1secret"}');
    const raw = readFileSync(join(dir, "zion_wallet_w_1.enc"), "utf8");
    assert.ok(raw.startsWith("enc:"), "testovací backend prefix");
    assert.ok(!readdirSync(dir).some((name) => name.endsWith(".tmp")), "žádný zbytek tmp souboru");
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("ElectronStorage: krátký writeSync čistí tmp a nemění původní soubor", async (t) => {
  const dir = tempDir();
  try {
    const storage = new ElectronStorage({ safeStorage: fakeSafeStorage(), dir });
    await storage.setItem("k", "old");
    const file = join(dir, "k.enc");
    const original = readFileSync(file);
    const originalWriteSync = fs.writeSync;
    const shortWrite = ((fd: number, data: Uint8Array) => {
      const length = Math.max(0, data.length - 1);
      return originalWriteSync(fd, data.subarray(0, length));
    }) as typeof fs.writeSync;

    t.mock.method(fs, "writeSync", shortWrite);
    syncBuiltinESMExports();
    try {
      await assert.rejects(() => storage.setItem("k", "new"), /short_write/);
    } finally {
      t.mock.restoreAll();
      syncBuiltinESMExports();
    }

    assert.deepEqual(readFileSync(file), original);
    assert.deepEqual(readdirSync(dir), ["k.enc"], "neúplný tmp musí být smazaný");
    assert.equal(await storage.getItem("k"), "old");
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("ElectronStorage: bez dostupného šifrování odmítne zápis", async () => {
  const dir = tempDir();
  try {
    const storage = new ElectronStorage({ safeStorage: fakeSafeStorage({ available: false }), dir });
    await assert.rejects(() => storage.setItem("k", "v"), /safe_storage_unavailable/);
    assert.deepEqual(readdirSync(dir), []);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("ElectronStorage: Linux backend basic_text odmítne (žádné reálné šifrování)", async () => {
  const dir = tempDir();
  try {
    const storage = new ElectronStorage({ safeStorage: fakeSafeStorage({ backend: "basic_text" }), dir });
    await assert.rejects(() => storage.setItem("k", "v"), /basic_text/);
    assert.deepEqual(readdirSync(dir), []);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("ElectronStorage: klíč s cestou/oddělovačem je odmítnutý", async () => {
  const dir = tempDir();
  try {
    const storage = new ElectronStorage({ safeStorage: fakeSafeStorage(), dir });
    await assert.rejects(() => storage.setItem("../escape", "v"), /invalid_storage_key/);
    await assert.rejects(() => storage.setItem("a/b", "v"), /invalid_storage_key/);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("ElectronStorage: chybějící safeStorage je chyba konstruktoru", () => {
  assert.throws(
    () => new ElectronStorage({ safeStorage: undefined as unknown as SafeStorageLike }),
    /safe_storage_required/,
  );
});
