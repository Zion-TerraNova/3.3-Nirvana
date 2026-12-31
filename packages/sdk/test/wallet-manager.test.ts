/**
 * `WalletManager` — CRUD, šifrování, kompatibilita profilů a send cesty.
 *
 * Síť je nahrazená fake `WalletRpcPort` — testy nikdy nesahají na node.
 * Důraz: tajemství se nikdy neobjeví v úložišti ani ve veřejném pohledu,
 * legacy profil z 3.2 jde otevřít a upgradeovat, a send nesmaže chybu
 * UTXO sady vydáváním se za „have 0“.
 *
 *   npm test -w @zion/sdk
 */

import assert from "node:assert/strict";
import { test } from "node:test";

import { WalletManager } from "../src/wallet-manager";
import type { WalletBalanceBreakdown, WalletRpcPort, WalletUtxo } from "../src/rpc-port";
import { MemoryStorage } from "../src/storage";
import { KeychainSecretBox } from "../src/secret-box";
import { encrypt, CURRENT_PBKDF2_ITERATIONS } from "../src/wallet-crypto";
import { walletFromMnemonic, walletFromSecretKey } from "../src/wallet";

const PASSWORD = "manager-password";
const SECRET_A = "11".repeat(32);
const SECRET_B = "22".repeat(32);
const WALLET_A = walletFromSecretKey(SECRET_A);
const WALLET_B = walletFromSecretKey(SECRET_B);
const MNEMONIC =
  "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

interface FakeRpc extends WalletRpcPort {
  calls: string[];
  broadcasts: Array<{ kind: "utxo" | "account"; payload: unknown }>;
}

interface StorageFault {
  operation: "set" | "remove";
  key: string;
  error: Error;
}

class FaultStorage extends MemoryStorage {
  fault: StorageFault | null = null;

  async setItem(key: string, value: string): Promise<void> {
    if (this.fault?.operation === "set" && this.fault.key === key) {
      const { error } = this.fault;
      this.fault = null;
      throw error;
    }
    return super.setItem(key, value);
  }

  async removeItem(key: string): Promise<void> {
    if (this.fault?.operation === "remove" && this.fault.key === key) {
      const { error } = this.fault;
      this.fault = null;
      throw error;
    }
    return super.removeItem(key);
  }
}

class SerializedStorage extends MemoryStorage {
  activeWrites = 0;
  maxActiveWrites = 0;

  async setItem(key: string, value: string): Promise<void> {
    this.activeWrites += 1;
    this.maxActiveWrites = Math.max(this.maxActiveWrites, this.activeWrites);
    try {
      await new Promise<void>((resolve) => setImmediate(resolve));
      await super.setItem(key, value);
    } finally {
      this.activeWrites -= 1;
    }
  }
}

function fastSecretBox(): KeychainSecretBox {
  return new KeychainSecretBox({
    encrypt: (plaintext) => Buffer.from(`test:${plaintext}`, "utf8"),
    decrypt: (payload) => {
      const text = Buffer.from(payload).toString("utf8");
      if (!text.startsWith("test:")) throw new Error("bad_test_ciphertext");
      return text.slice(5);
    },
  });
}

function freshFaultManager() {
  const storage = new FaultStorage();
  const manager = new WalletManager({ storage, secretBox: fastSecretBox() });
  return { storage, manager };
}

function fakeRpc(options: {
  utxos?: WalletUtxo[];
  breakdown?: Partial<WalletBalanceBreakdown>;
} = {}): FakeRpc {
  const calls: string[] = [];
  const broadcasts: Array<{ kind: "utxo" | "account"; payload: unknown }> = [];
  const breakdown: WalletBalanceBreakdown = {
    totalZion: 0,
    accountZion: 0,
    utxoZion: 0,
    accountFlowers: "0",
    utxoFlowers: "0",
    utxoCount: 0,
    ...options.breakdown,
  };

  return {
    calls,
    broadcasts,
    async getBalance() {
      calls.push("getBalance");
      return breakdown.totalZion;
    },
    async getBalanceBreakdown() {
      calls.push("getBalanceBreakdown");
      return breakdown;
    },
    async fetchUtxosForAmount(_address, _amount, _inputCap) {
      calls.push("fetchUtxosForAmount");
      return options.utxos ?? [];
    },
    async broadcastTransaction(tx) {
      calls.push("broadcastTransaction");
      broadcasts.push({ kind: "utxo", payload: tx });
      return "utxo-tx-id";
    },
    async broadcastAccountTransaction(tx) {
      calls.push("broadcastAccountTransaction");
      broadcasts.push({ kind: "account", payload: tx });
      return "account-tx-id";
    },
  };
}

function freshManager(rpc?: WalletRpcPort) {
  const storage = new MemoryStorage();
  const manager = new WalletManager({ storage, rpc });
  return { storage, manager };
}

function storedJson(storage: MemoryStorage, key: string): string {
  const items = storage as unknown as { items: Map<string, string> };
  const value = items.items.get(key);
  assert.ok(value !== undefined, `missing storage key ${key}`);
  return value;
}

test("createWallet (default): fresh 24-word QZION wallet, veřejný pohled bez tajemství, úložiště jen šifrovaně", async () => {
  const { storage, manager } = freshManager();
  await manager.initialize();
  const view = await manager.createWallet({ name: "Hlavní", password: PASSWORD });

  assert.match(view.address, /^zpq1m65[0-9a-z]{59}$/);
  assert.equal(view.keyType, ["ml-dsa-65", "hybrid"].join("-"));
  assert.equal(view.name, "Hlavní");
  assert.equal(JSON.stringify(view).includes("privateKey"), false);
  assert.equal(JSON.stringify(view).includes("mnemonic"), false);

  const index = storedJson(storage, "zion_wallet_index");
  assert.deepEqual(JSON.parse(index), [view.id]);
  assert.equal(storedJson(storage, "zion_wallet_active"), view.id);

  const record = storedJson(storage, `zion_wallet_${view.id}`);
  const secretKey = await manager.exportPrivateKey(view.id, PASSWORD);
  const mnemonic = await manager.exportMnemonic(view.id, PASSWORD);
  assert.equal(mnemonic.split(" ").length, 24);
  assert.equal(JSON.parse(secretKey).scheme, 65);
  assert.equal(record.includes(secretKey), false, "žádný plaintext klíče");
  assert.equal(record.includes(mnemonic), false, "žádný plaintext mnemonicu");
  const parsed = JSON.parse(record) as { privateKey: string; mnemonic: string | null };
  assert.ok(JSON.parse(parsed.privateKey).iterations >= CURRENT_PBKDF2_ITERATIONS);
  assert.ok(parsed.mnemonic, "mnemonic uložen šifrovaně");
});

test("createWallet({scheme:'legacy'}): historická 12-word legacy peněženka", async () => {
  const { manager } = freshManager();
  await manager.initialize();
  const view = await manager.createWallet({ name: "Legacy", password: PASSWORD, scheme: "legacy" });

  assert.match(view.address, /^zion1[0-9a-z]{39}$/);
  assert.equal(view.keyType, "ed25519");
  const mnemonic = await manager.exportMnemonic(view.id, PASSWORD);
  assert.equal(mnemonic.split(" ").length, 12);
  assert.equal((await manager.exportPrivateKey(view.id, PASSWORD)).length, 64);
  await assert.rejects(
    () => manager.createWallet({ password: PASSWORD, scheme: "legacy", strength: 256 }),
    /legacy_wallet_requires_12_words/,
  );
});

test("persistence: nový manager nad stejným úložištěm vidí wallet i aktivní id", async () => {
  const { storage, manager } = freshManager();
  await manager.initialize();
  const created = await manager.createWallet({ password: PASSWORD, strength: 128 });

  const reopened = new WalletManager({ storage });
  await reopened.initialize();
  assert.equal(reopened.listWallets().length, 1);
  assert.equal(reopened.activeId, created.id);
  assert.equal(reopened.getActiveWallet()?.address, created.address);
  assert.deepEqual(reopened.loadErrors, []);
});

test("importFromMnemonic accepts 24-word QZION and sends hybrid transaction", async () => {
  const { generateQzionWallet } = await import("../src/wallet-secret");
  const rpc = fakeRpc({
    utxos: [{ tx_hash: "ab".repeat(32), output_index: 0, amount: "10000000" }],
  });
  const { manager } = freshManager(rpc);
  await manager.initialize();
  const source = generateQzionWallet();
  const view = await manager.importFromMnemonic({
    mnemonic: source.mnemonic!,
    name: "QZION",
    password: PASSWORD,
  });
  assert.equal(view.address, source.address);
  assert.match(view.address, /^zpq1m65[0-9a-z]{59}$/);
  assert.equal(view.keyType.includes("ml-dsa-65"), true);
  assert.equal(await manager.exportMnemonic(view.id, PASSWORD), source.mnemonic);
  const rawSecret = await manager.exportPrivateKey(view.id, PASSWORD);
  assert.equal(JSON.parse(rawSecret).scheme, 65);

  const txId = await manager.send({
    walletId: view.id,
    toAddress: WALLET_B.address,
    amountZion: 1,
    password: PASSWORD,
    memo: "hybrid-send-test",
  });
  assert.equal(txId, "utxo-tx-id");
  assert.equal(rpc.broadcasts.length, 1);
  assert.equal(rpc.broadcasts[0].kind, "utxo");
  const payload = rpc.broadcasts[0].payload as {
    inputs: Array<{ script: number[]; witness?: number[] }>;
    outputs: Array<{ script: number[] }>;
  };
  assert.equal(payload.inputs[0].script.length, 0);
  assert.equal(payload.inputs[0].witness?.length, 5363);
  assert.equal(payload.outputs[0].script.length, 0); // legacy recipient
  assert.equal(payload.outputs[1].script.length, 33); // QZION change output
  source.wipe();
});

test("importFromMnemonic / importFromPrivateKey: stejná adresa jako derivace", async () => {
  const { manager } = freshManager();
  await manager.initialize();

  const fromMnemonic = await manager.importFromMnemonic({ mnemonic: MNEMONIC, password: PASSWORD });
  assert.equal(fromMnemonic.address, walletFromMnemonic(MNEMONIC).address);

  const fromKey = await manager.importFromPrivateKey({ privateKeyHex: SECRET_B, password: PASSWORD });
  assert.equal(fromKey.address, WALLET_B.address);

  await assert.rejects(() => manager.importFromMnemonic({ mnemonic: "not a mnemonic", password: PASSWORD }), /invalid_mnemonic/);
  await assert.rejects(() => manager.importFromPrivateKey({ privateKeyHex: "zz", password: PASSWORD }), /invalid_private_key/);
  await assert.rejects(() => manager.createWallet({ password: "" }), /password_required/);
});

test("export tajemství: správné heslo projde, špatné selže", async () => {
  const { manager } = freshManager();
  await manager.initialize();
  const view = await manager.importFromMnemonic({ mnemonic: MNEMONIC, password: PASSWORD });

  assert.equal(await manager.exportMnemonic(view.id, PASSWORD), MNEMONIC);
  assert.equal(await manager.exportPrivateKey(view.id, PASSWORD), walletFromMnemonic(MNEMONIC).secretKey);
  await assert.rejects(() => manager.exportMnemonic(view.id, "nope"));
  await assert.rejects(() => manager.exportPrivateKey(view.id, "nope"));
});

test("deleteWallet: smaže záznam, posune aktivní a aktualizuje index", async () => {
  const { storage, manager } = freshManager();
  await manager.initialize();
  const first = await manager.createWallet({ password: PASSWORD, strength: 128 });
  const second = await manager.createWallet({ password: PASSWORD, strength: 128 });

  assert.equal(manager.activeId, first.id, "aktivní zůstává první");
  await manager.setActiveWallet(second.id);
  assert.equal(manager.activeId, second.id);

  await manager.deleteWallet(second.id);
  assert.equal(manager.activeId, first.id);
  assert.deepEqual(JSON.parse(storedJson(storage, "zion_wallet_index")), [first.id]);
  assert.equal(await storage.getItem(`zion_wallet_${second.id}`), null);

  await manager.deleteWallet(first.id);
  assert.equal(manager.activeId, null);
  assert.equal(await storage.getItem("zion_wallet_active"), null);

  await assert.rejects(() => manager.deleteWallet("w_missing"), /wallet_not_found/);
  await assert.rejects(() => manager.setActiveWallet("w_missing"), /wallet_not_found/);
});

test("renameWallet: přejmenuje a odmítne prázdné jméno", async () => {
  const { manager } = freshManager();
  await manager.initialize();
  const view = await manager.createWallet({ name: "A", password: PASSWORD, strength: 128 });

  const renamed = await manager.renameWallet(view.id, "  Peněženka  ");
  assert.equal(renamed.name, "Peněženka");
  await assert.rejects(() => manager.renameWallet(view.id, "   "), /wallet_name_required/);
  await assert.rejects(() => manager.renameWallet("w_missing", "X"), /wallet_not_found/);
});

test("createWallet: selhání storage neruší paměť ani nezanechá částečný záznam", async () => {
  for (const failedKey of ["zion_wallet_index", "zion_wallet_active"]) {
    const { storage, manager } = freshFaultManager();
    await manager.initialize();
    const failure = new Error(`storage_failed:${failedKey}`);
    storage.fault = { operation: "set", key: failedKey, error: failure };

    await assert.rejects(
      () => manager.createWallet({ name: "Nepodařená", strength: 128 }),
      (error: unknown) => error === failure,
    );
    assert.deepEqual(manager.listWallets(), []);
    assert.equal(manager.activeId, null);
    assert.deepEqual(storage.keys(), []);
  }
});

test("rename/setActive/delete: storage chyba se vrací o krok zpět", async () => {
  const { storage, manager } = freshFaultManager();
  await manager.initialize();
  const first = await manager.createWallet({ name: "První", strength: 128 });
  const second = await manager.createWallet({ name: "Druhá", strength: 128 });

  const renameFailure = new Error("rename_storage_failed");
  storage.fault = { operation: "set", key: `zion_wallet_${first.id}`, error: renameFailure };
  await assert.rejects(() => manager.renameWallet(first.id, "Změněné"), (error: unknown) => error === renameFailure);
  assert.equal(manager.getWallet(first.id)?.name, "První");
  assert.equal(JSON.parse(storedJson(storage, `zion_wallet_${first.id}`)).name, "První");

  const activeFailure = new Error("active_storage_failed");
  storage.fault = { operation: "set", key: "zion_wallet_active", error: activeFailure };
  await assert.rejects(() => manager.setActiveWallet(second.id), (error: unknown) => error === activeFailure);
  assert.equal(manager.activeId, first.id);
  assert.equal(await storage.getItem("zion_wallet_active"), first.id);

  await manager.setActiveWallet(second.id);
  const deleteFailure = new Error("delete_storage_failed");
  storage.fault = { operation: "set", key: "zion_wallet_active", error: deleteFailure };
  await assert.rejects(() => manager.deleteWallet(second.id), (error: unknown) => error === deleteFailure);
  assert.deepEqual(manager.listWallets().map((wallet) => wallet.id).sort(), [first.id, second.id].sort());
  assert.equal(manager.activeId, second.id);
  assert.equal(await storage.getItem("zion_wallet_active"), second.id);
  assert.ok(await storage.getItem(`zion_wallet_${second.id}`));
  assert.deepEqual(JSON.parse(storedJson(storage, "zion_wallet_index")).sort(), [first.id, second.id].sort());
});

test("současné create mutace se serializují a index o žádnou wallet nepřijde", async () => {
  const storage = new SerializedStorage();
  const manager = new WalletManager({ storage, secretBox: fastSecretBox() });
  await manager.initialize();

  const [first, second] = await Promise.all([
    manager.createWallet({ name: "A", strength: 128 }),
    manager.createWallet({ name: "B", strength: 128 }),
  ]);

  assert.equal(storage.maxActiveWrites, 1);
  assert.deepEqual(manager.listWallets().map((wallet) => wallet.id).sort(), [first.id, second.id].sort());
  assert.deepEqual(JSON.parse(storedJson(storage, "zion_wallet_index")).sort(), [first.id, second.id].sort());
  assert.ok(manager.activeId === first.id || manager.activeId === second.id);
});

test("legacy profil 3.2 (100k, bez `iterations`) se načte, odemkne a upgraduje", async () => {
  const storage = new MemoryStorage();
  const legacyPayload = await encrypt(SECRET_A, PASSWORD, { iterations: 100_000 });
  const { iterations: _drop, ...legacyWithoutIterations } = legacyPayload;
  const timestamp = "2026-11-01T00:00:00.000Z";

  await storage.setItem("zion_wallet_index", JSON.stringify(["w_legacy"]));
  await storage.setItem(
    "zion_wallet_w_legacy",
    JSON.stringify({
      id: "w_legacy",
      name: "Starý profil",
      address: WALLET_A.address,
      publicKey: WALLET_A.publicKey,
      privateKey: JSON.stringify(legacyWithoutIterations),
      mnemonic: null,
      keyType: "ed25519",
      path: null,
      createdAt: timestamp,
      updatedAt: timestamp,
    }),
  );

  const manager = new WalletManager({ storage });
  await manager.initialize();
  assert.equal(manager.getWallet("w_legacy")?.address, WALLET_A.address);
  assert.equal(await manager.exportPrivateKey("w_legacy", PASSWORD), SECRET_A);

  const upgraded = await manager.upgradeWalletEncryption("w_legacy", PASSWORD);
  assert.equal(upgraded, true);
  assert.equal(await manager.exportPrivateKey("w_legacy", PASSWORD), SECRET_A);

  const record = JSON.parse(storedJson(storage, "zion_wallet_w_legacy")) as { privateKey: string };
  assert.equal(JSON.parse(record.privateKey).iterations, CURRENT_PBKDF2_ITERATIONS);

  assert.equal(await manager.upgradeWalletEncryption("w_legacy", PASSWORD), false, "už není co upgradovat");
  await assert.rejects(() => manager.exportPrivateKey("w_legacy", "wrong"));
});

test("initialize: poškozený index i záznam se hlásí v loadErrors, nic nespadne", async () => {
  const storage = new MemoryStorage();
  await storage.setItem("zion_wallet_index", "{not json");
  const manager = new WalletManager({ storage });
  await manager.initialize();
  assert.deepEqual(manager.listWallets(), []);
  assert.ok(manager.loadErrors.includes("index:corrupt"));

  const storage2 = new MemoryStorage();
  await storage2.setItem("zion_wallet_index", JSON.stringify(["w_ok", "w_missing", "w_bad"]));
  await storage2.setItem("zion_wallet_w_ok", JSON.stringify({ id: "w_ok", address: WALLET_A.address }));
  await storage2.setItem("zion_wallet_w_bad", "{{{");
  const manager2 = new WalletManager({ storage: storage2 });
  await manager2.initialize();
  assert.deepEqual(manager2.listWallets().map((w) => w.id), ["w_ok"]);
  assert.ok(manager2.loadErrors.includes("w_missing:missing"));
  assert.ok(manager2.loadErrors.includes("w_bad:corrupt"));
});

test("send: UTXO cesta — podepíše, odešle a vrátí tx id", async () => {
  const rpc = fakeRpc({
    utxos: [{ tx_hash: "aa".repeat(32), output_index: 0, amount: "5000000" }],
  });
  const { manager } = freshManager(rpc);
  await manager.initialize();
  const view = await manager.importFromPrivateKey({ privateKeyHex: SECRET_A, password: PASSWORD });

  const txId = await manager.send({
    walletId: view.id,
    toAddress: WALLET_B.address,
    amountZion: 1.5,
    password: PASSWORD,
    memo: "TEST",
  });
  assert.equal(txId, "utxo-tx-id");
  assert.deepEqual(rpc.calls, ["fetchUtxosForAmount", "broadcastTransaction"]);

  const broadcast = rpc.broadcasts[0];
  assert.equal(broadcast.kind, "utxo");
  const tx = broadcast.payload as { inputs: unknown[]; outputs: Array<{ amount: string; address: { encoded: string } }>; memo: number[] };
  assert.equal(tx.inputs.length, 1);
  assert.equal(tx.outputs.length, 2);
  assert.equal(tx.outputs[0].amount, "1500000");
  assert.equal(tx.outputs[0].address.encoded, WALLET_B.address);
  assert.equal(tx.outputs[1].address.encoded, WALLET_A.address, "change zpět na odesílatele");
  assert.ok(tx.memo.length > 0);
});

test("send: amountFlowers má přednost a amountZion se zaokrouhluje (ne ztrácí flower)", async () => {
  const rpc = fakeRpc({ utxos: [{ tx_hash: "bb".repeat(32), output_index: 1, amount: "100000000" }] });
  const { manager } = freshManager(rpc);
  await manager.initialize();
  const view = await manager.importFromPrivateKey({ privateKeyHex: SECRET_A, password: PASSWORD });

  await manager.send({ walletId: view.id, toAddress: WALLET_B.address, amountFlowers: 123n, password: PASSWORD });
  const floating = rpc.broadcasts[0].payload as { outputs: Array<{ amount: string }> };
  assert.equal(floating.outputs[0].amount, "123");

  await manager.send({ walletId: view.id, toAddress: WALLET_B.address, amountZion: 1.7, password: PASSWORD });
  const rounded = rpc.broadcasts[1].payload as { outputs: Array<{ amount: string }> };
  assert.equal(rounded.outputs[0].amount, "1700000");
});

test("send: bez UTXO a s account zůstatkem jde account-model cestou", async () => {
  const rpc = fakeRpc({ breakdown: { accountFlowers: "5000000", accountZion: 5 } });
  const { manager } = freshManager(rpc);
  await manager.initialize();
  const view = await manager.importFromPrivateKey({ privateKeyHex: SECRET_A, password: PASSWORD });

  const txId = await manager.send({ walletId: view.id, toAddress: WALLET_B.address, amountZion: 2, password: PASSWORD });
  assert.equal(txId, "account-tx-id");
  assert.deepEqual(rpc.calls, ["fetchUtxosForAmount", "getBalanceBreakdown", "broadcastAccountTransaction"]);

  const tx = rpc.broadcasts[0].payload as { amount_zion: string; to: string; public_key: string };
  assert.equal(tx.amount_zion, "2000000");
  assert.equal(tx.to, WALLET_B.address);
  assert.equal(tx.public_key, WALLET_A.publicKey);
});

test("send: nedostatečný account zůstatek = chyba, žádný broadcast", async () => {
  const rpc = fakeRpc({ breakdown: { accountFlowers: "10" } });
  const { manager } = freshManager(rpc);
  await manager.initialize();
  const view = await manager.importFromPrivateKey({ privateKeyHex: SECRET_A, password: PASSWORD });

  await assert.rejects(
    () => manager.send({ walletId: view.id, toAddress: WALLET_B.address, amountZion: 1, password: PASSWORD }),
    /insufficient_balance/,
  );
  assert.equal(rpc.broadcasts.length, 0);
});

test("send: výpadek account RPC se propaguje, ne maskuje jako insufficient_balance", async () => {
  const rpc = fakeRpc();
  const outage = new Error("rpc_outage");
  rpc.getBalanceBreakdown = async () => {
    rpc.calls.push("getBalanceBreakdown");
    throw outage;
  };
  const { manager } = freshManager(rpc);
  await manager.initialize();
  const view = await manager.importFromPrivateKey({ privateKeyHex: SECRET_A, password: PASSWORD });

  await assert.rejects(
    () => manager.send({ walletId: view.id, toAddress: WALLET_B.address, amountZion: 1, password: PASSWORD }),
    (error: unknown) => error === outage,
  );
  assert.deepEqual(rpc.calls, ["fetchUtxosForAmount", "getBalanceBreakdown"]);
  assert.equal(rpc.broadcasts.length, 0);
});

test("send: chyby vstupů — adresa, částka, hardware wallet, neznámý wallet", async () => {
  const rpc = fakeRpc();
  const { storage, manager } = freshManager(rpc);
  await manager.initialize();
  const view = await manager.importFromPrivateKey({ privateKeyHex: SECRET_A, password: PASSWORD });

  await assert.rejects(
    () => manager.send({ walletId: view.id, toAddress: "zion1nope", amountZion: 1, password: PASSWORD }),
    /invalid_recipient_address/,
  );
  await assert.rejects(
    () => manager.send({ walletId: view.id, toAddress: WALLET_B.address, amountZion: 0, password: PASSWORD }),
    /amount_must_be_positive/,
  );
  await assert.rejects(
    () => manager.send({ walletId: view.id, toAddress: WALLET_B.address, password: PASSWORD }),
    /amount_required/,
  );
  await assert.rejects(
    () => manager.send({ walletId: "w_missing", toAddress: WALLET_B.address, amountZion: 1, password: PASSWORD }),
    /wallet_not_found/,
  );

  // Hardware wallet: klíč nikdy neopustí zařízení.
  const hw = await manager.createWallet({ password: PASSWORD, strength: 128 });
  const record = JSON.parse(storedJson(storage, `zion_wallet_${hw.id}`)) as Record<string, unknown>;
  await storage.setItem(`zion_wallet_${hw.id}`, JSON.stringify({ ...record, keyType: "trezor", privateKey: "" }));
  const hwManager = new WalletManager({ storage, rpc });
  await hwManager.initialize();
  await assert.rejects(
    () => hwManager.send({ walletId: hw.id, toAddress: WALLET_B.address, amountZion: 1, password: PASSWORD }),
    /hardware_wallet_signing_not_supported/,
  );
  await assert.rejects(() => hwManager.exportPrivateKey(hw.id, PASSWORD), /hardware_wallet_private_key_never_leaves_device/);
});

test("bez RPC portu: čtení i send hlásí rpc_not_configured (žádné tiché nuly)", async () => {
  const { manager } = freshManager();
  await manager.initialize();
  const view = await manager.importFromPrivateKey({ privateKeyHex: SECRET_A, password: PASSWORD });

  await assert.rejects(() => manager.getBalance(view.address), /rpc_not_configured/);
  await assert.rejects(() => manager.getBalanceBreakdown(view.address), /rpc_not_configured/);
  await assert.rejects(
    () => manager.send({ walletId: view.id, toAddress: WALLET_B.address, amountZion: 1, password: PASSWORD }),
    /rpc_not_configured/,
  );
  await assert.rejects(() => manager.getTransactionHistory(view.address), /rpc_not_configured/);
});

test("RPC UTXO s vadným tvarem je chyba, ne podepsaná prázdná tx", async () => {
  const rpc = fakeRpc({ utxos: [{ tx_hash: "not-hex", output_index: 0, amount: "1000000" }] });
  const { manager } = freshManager(rpc);
  await manager.initialize();
  const view = await manager.importFromPrivateKey({ privateKeyHex: SECRET_A, password: PASSWORD });

  await assert.rejects(
    () => manager.send({ walletId: view.id, toAddress: WALLET_B.address, amountZion: 1, password: PASSWORD }),
    /rpc_utxo_missing_tx_hash/,
  );
  assert.equal(rpc.broadcasts.length, 0);
});
