# `packages/sdk`

Peněženka, šifrování a podpisování. Bez frameworku, testovatelné v Node.

## Obsah

| Vrstva | Modul | Co umí |
|---|---|---|
| Klíče | `wallet.ts` | legacy BIP39 mnemonic → seed, Ed25519 klíče, `zion1…` adresy, podpis/verify |
| Klíče QZION | `wallet-secret.ts`, `pqc.ts` | 24-word BIP39 → hybrid Ed25519+ML-DSA-65 `zpq1m65…` (`generateQzionWallet`, `walletFromSecretAuto`), raw witness podpis, `isQzionAddress` |
| UTXO tx | `tx.ts` | `buildAndSign` (legacy včetně `zpq1m65` příjemce), `buildAndSignHybrid` (QZION witness, legacy/hybrid příjemce), `buildAndSignHybridConsolidation`, `signingHash`, `transactionToRpcPayload`, `maxTxInputs`/`maxHybridTxInputs` (100KB JSON budget), fee, `estimateTxSize` |
| Account tx | `account-tx.ts` | `generateAccountTxId`, `buildAccountTransaction` (premine wallety; bit-exact s L1) |
| UTXO paging | `utxo-paging.ts` | `UtxoCollector`, `amountToFlowers` |
| Šifrování | `wallet-crypto.ts` | AES-256-GCM + PBKDF2-SHA256 (600k, legacy 100k) — formát shodný s 3.2 |
| Úložiště | `storage.ts` | `StorageInterface`, `MemoryStorage`, `WebStorage` |
| Úložiště (Node) | `@zion/sdk/electron-storage` | `ElectronStorage` nad OS `safeStorage` (atomický zápis, 0600) |
| Správa peněženek | `wallet-manager.ts` | `WalletManager` — CRUD, import/export, upgrade šifrování, send |
| RPC port | `rpc-port.ts` | `WalletRpcPort` — úzké rozhraní, plní ho appka/klient |
| ZIS | `@zion/sdk/zis` | `ZisClient` (session, challenge/verify, linked addresses) |

## Peněženka (fáze B)

```ts
import { MemoryStorage, WalletManager } from "@zion/sdk";

const manager = new WalletManager({
  storage: new MemoryStorage(),   // v prohlížeči WebStorage, v Electronu @zion/sdk/electron-storage
  rpc: appRpcAdapter,             // optional — bez něj send/balance hlásí rpc_not_configured
});
await manager.initialize();

// Nová peněženka = 24-word QZION (zpq1m65…, hybrid ML-DSA-65).
// Historickou 12-word legacy peněženku vytvoříš explicitně: { scheme: "legacy" }.
const wallet = await manager.createWallet({ name: "Hlavní", password: "…" });
const txId = await manager.send({
  walletId: wallet.id,
  toAddress: "zpq1m65…", // nebo legacy "zion1…" — obě generace jsou podporované
  amountZion: 1.5,       // nebo přesně: amountFlowers: 1_500_000n
  password: "…",
  memo: "SHOPPAY:123",
});
```

- **Import:** `importFromMnemonic({ mnemonic })` auto-detekuje 12 slov (legacy `zion1…`)
  a 24 slov (QZION `zpq1m65…`); `walletFromSecretAuto()` pokrývá mnemonic, 64-hex
  legacy klíč i QZION secret JSON.
- **Send oběma směry:** 24-word QZION peněženka odesílá hybridní witness tx
  (`buildAndSignHybrid`); legacy 12-word umí platit na `zion1…` i `zpq1m65…`
  (`buildAndSign` přidá `0x02` commitment script + 39 flowers surcharge).

- **Kompatibilita s 3.2:** klíče v úložišti (`zion_wallet_index`, `zion_wallet_<id>`,
  `zion_wallet_active`), tvar `Wallet` i šifrovaný payload jsou shodné; profily bez
  `iterations` se odemykají legacy 100k cestou a `upgradeWalletEncryption()` je
  přešifruje na 600k. Ověřeno fixture vyrobenou implementací 3.2
  (`test/fixtures/wallet-crypto-32-compat.json`).
- **Tajemství** jsou vždy šifrovaná; `WalletPublicView` ani chybové zprávy klíč
  neobsahují. Hardware wallety (Trezor/Ledger/HID) patří do fáze C — manager je
  odmítne, nikdy nevytvoří poloviční profil.
- **`ElectronStorage`** odmítá zápis bez dostupného šifrování a na Linuxu odmítá
  backend `basic_text` (jinak by se „šifrované“ tajemství uložilo jako base64).

## Pravidla

- Žádný React, DOM ani `window`.
- Žádné síťové volání v základní vrstvě (RPC je injektované rozhraní, ne HTTP klient).
- Všechny operace deterministické a testované vektory.
- Klíče nikdy nelogovat, nevracet v chybové zprávě.
