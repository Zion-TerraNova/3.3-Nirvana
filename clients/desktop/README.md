# `clients/desktop`

> **Produkt:** ZION Desktop Agent — edice **VIP** a **Public**
> **Fáze:** F9 (jde po penězích)
> **Specifikace:** [`docs/architecture/CLIENTS.md`](../../docs/architecture/CLIENTS.md)

---

## Co to je

Electron klient pro těžbu, peněženku a lokální node. Jedna binárka, dvě edice:

| Edice | Balíček | Pro koho |
|---|---|---|
| **VIP** | `zion-desktop-agent` | platící — plná sada coinů, profit router, licence |
| **Public** | `zion-public-miner` | zdarma — ZION + BOOST, bez výběru coinu |

**Zdroj v archivu:** `archive3.2/apps/desktop-agent` (14 MB, Electron 39.2.7), `archive3.2/apps/public-miner` (14 MB) → sloučeno do jedné codebase s `--edition vip|public`.

**Nepřebírá se:** `Kingdom/apps/desktop` (třetí fork stejné věci) ani staré binárky z `resources/` (buildí se z `V31/`).

---

## Co klient umí

- Start/Stop/Pause/Restart mineru bez konzole.
- Multi-GPU: per-GPU hashrate, teplota, VRAM, quarantine; GPU pin proti inferenci.
- Streamy: ZION + GPU BOOST (+ druhý GPU / CPU stream v VIP).
- VRAM preflight před startem + reaper cizích miner procesů.
- Peněženka: 12/24 slov, seed v OS keychainu, non-custodial.
- Volitelné ZIS přihlášení (odměny nodu) přes systémový prohlížeč.
- Update: VIP licence-gated (O-006), Public GitHub feed.

---

## Stav ve F9

- [x] `src/main`, `src/preload`, `src/renderer` skelet (`tsc` zelený)
- [x] IPC kontrakt jako jediný zdroj (`src/shared/contract.ts` — edice + kanály)
- [x] `--edition vip|public` (`ZION_DESKTOP_EDITION`, `EDITIONS` tabulka)
- [x] self-contained build skript: `V31/` → `resources/` (`scripts/ops/prepare-desktop-resources.mjs`)
- [x] peněženka keychain skelet (`safeStorage`, seed nikdy plaintext)
- [x] licence/update skelet (D-019: VIP licence-gated, grace 30 dní)
- [x] mining orchestrace **moduly** (F9c): `orchestrator.ts` (hot-swap, coalescing,
      GPU strike/quarantine, backoff restart, VRAM preflight per-stream) +
      `gpu-probe.ts` (banner enumerace, last-good cache) — **testy 12/12**, `tsc` 0
- [x] mining orchestrace **naostro** (streamy, per-edice sestava, stats z HTTP API,
      VRAM preflight, cross-platform reaper) — **F9c** (4 streamy E2E na referenčním stroji
      zbývá jako akceptace s reálným GPU)
- [x] **bundler** (`scripts/bundle.mjs`) — SDK inlined, `dist/main/index.cjs`; `tsc` už
      neurčuje entry (dřív `dist/main/index.js` nevznikalo)
- [x] **smoke gate** (`npm run smoke` → `electron . --smoke`) — kontrakt 34/34 + binárky
- [x] **provenance** (`scripts/ops/prepare-desktop-resources.mjs`) — features matice,
      `ZION_GIT_SHA` před buildem, `--version` == `BUILD-INFO`, `SHA256SUMS`
- [x] **licence store** (keychain + `validatedAt` na disku, grace 30 dní přežije restart)
- [x] peněženka **CLI modul** (F9d): `wallet/cli.ts` — send jen přes `zion` CLI
      (žádný raw TX builder, dle CLIENTS.md §5), **důkaz broadcastu** (exit 0 + tx id,
      jinak failure), explicitní `confirmed` gate, balance parse — **testy 21/21**
- [x] peněženka napojení na IPC + UI — **F9d** (list/generate/import/balance/send/
      consolidate; temp wallet file pro CLI, vždy smazán; potvrzení vynuceno dvakrát;
      renderer panel s potvrzovacím dialogem)
- [x] ZIS login přes systémový prohlížeč (koordinátor + keychain token) — **F9d**
- [x] update/licence flow (`decideUpdate`, grace 30 dní, licence header) — **F9e**
- [x] **balíčky mac arm64+x64** (Public i VIP, unsigned) z čistého gitu `970dc32d0`; `SHA256SUMS`
- [ ] Windows + Linux balíčky (runbooky [`BUILD-WINDOWS.md`](../../docs/ops/BUILD-WINDOWS.md), [`BUILD-LINUX.md`](../../docs/ops/BUILD-LINUX.md))
- [ ] podpis/notarizace (👤) — **F9f**
- [x] device limit (`max_activations`) + licence-gated `stable` (live `updates.`)
- [x] market: produkt VIP (490 Kč) + vydání licence na `paid` (kód; env = money-path sign-off)

**Akceptace:** viz `CLIENTS.md` §9. Skeleton = struktura + kontrakt, ne funkční klient.

**Vyřešeno (17. 11. 2026):** `@zion/sdk` je ESM balíček s TS exporty, takže se
**inlinuje bundlerem** (`scripts/bundle.mjs`, `alias` na `packages/sdk/src/index.ts`).
Zároveň to řeší `rootDir`/entry problému `tsc` — výstup je `dist/main/index.cjs`.

---

## Self-contained release build

Release workflow `.github/workflows/desktop-release.yml` nestaví nic z `apps/desktop-agent`
ani nepředpokládá ručně naplněný `resources/`. Na každém host targetu nejdřív zavolá
z kořene repozitáře:

```bash
node scripts/ops/prepare-desktop-resources.mjs --edition public
```

Skript postaví z `V31/` binárky `zion-miner`, `zion-node`, `zion` a `derive_addr`,
zkopíruje je do `clients/desktop/resources/` a vytvoří `BUILD-INFO.txt` + `SHA256SUMS`.
Linux a Windows používají `auxpow,native-all,gpu-opencl,public_build`; macOS používá
`auxpow,native-all,gpu-metal,gpu-opencl,public_build`. Build je host-only (žádný cross-build).

Lokálně je nutné zadat commit; workflow používá automatický `GITHUB_SHA`:

```bash
ZION_GIT_SHA=<commit-sha> node scripts/ops/prepare-desktop-resources.mjs --edition public --dry-run
ZION_GIT_SHA=<commit-sha> node scripts/ops/prepare-desktop-resources.mjs --edition public
npm --prefix clients/desktop run verify
ZION_RELEASE_DIR=release-local npm --prefix clients/desktop run dist:public:linux
```

Při práci na upraveném `V31/` se k `ZION_GIT_SHA` přidá `-dirty`. `zion-miner`, `zion-node`
a `zion` musí po buildu hlásit přesně `build <build_id>`. `derive_addr` `--version`
neimplementuje; toto je známé omezení a skript ho výslovně zapíše do `BUILD-INFO.txt`.
Integrita všech čtyř binárek je krytá `SHA256SUMS`.

---

## Rollback

Starý `desktop-agent` 3.2.0 se nevypíná. Nový klient se vydává jako samostatná aplikace, dokud se neověří update flow; při problému se dál distribuuje starý release.
