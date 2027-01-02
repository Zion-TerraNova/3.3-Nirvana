# ZION TerraNova — Nirvana 3.3 (public source)

Open-source zdrojový strom L1 řetězce **V31** (core, pool, miner, CLI), doplňkových vrstev a **desktop těžebního klienta** (Electron, edice Public a VIP).

> **Stav: Mainnet Beta (3.3 Nirvana, směr ke Stable — ne „Stable 1.0“).** Desktop balíčky jsou distribuované jako **unsigned beta** — vždy ověřujte **SHA256** proti souboru `SHA256SUMS` publikovanému u daného GitHub Release.

## Rychlé odkazy (produkce)
- Web / peněženka / download: <https://app.zionterranova.com> · `/download` · `/wallet`
- Pool: <https://pool.zionterranova.com> — veřejné stratum **`stratum.zionterranova.com:8444`** (plain TCP) a **`:8445`** (TLS, SAN pro `stratum.` i `pool.`)
- Veřejné RPC: `https://rpc.zionterranova.com` (HTTPS port 443; historický TCP `:8443` je zavřený) · P2P peerování: TCP **8335**
- Licence-gated VIP update feed: `https://updates.zionterranova.com` (kanál `beta` vyžaduje licenční klíč)

## 1. Build terminálového mineru (`zion-miner`)

Vyžaduje **Rust** podle `V31/rust-toolchain.toml`.

```bash
cd V31
# macOS (Apple Silicon Metal + OpenCL):
cargo build --release --locked -p zion-miner --features "auxpow,native-all,gpu-metal,gpu-opencl"

# Linux (OpenCL; volitelně gpu-cuda):
# cargo build --release --locked -p zion-miner --features "auxpow,native-all,gpu-opencl"

# Spuštění na veřejném poolu (<ADRESA> = vaše QZION zpq1m65… nebo legacy zion1… adresa):
./target/release/zion-miner --pool stratum.zionterranova.com:8444 --wallet <ADRESA> --worker rig-1 --gpu auto
```

Poznámky k běhu:
- Pool režim: do `--pool` zadávejte **`host:port`** (`stratum.zionterranova.com:8444`), **bez** prefixu `stratum+ssl://` (nativní `zion-miner` nemá TLS klienta; TLS port `:8445` je pro externí TLS klienty). Port SOLO `:8446` není veřejně otevřený.
- Při zadaném `--pool` miner při výpadku stratum **reconnectuje s backoffem**, nepřepíná se tiše do SOLO.
- ZION PoW je **EkamDeeksha** (512 KiB scratchpad, Keccak/SHA3, AES-128 CTR). **Pool fee je 0,1 %** z minerské části, minimální výplata **10 ZION** (1 % v coinbase je **protokolový node reward** od bloku 182 000, ne pool poplatek). Coinbase split: **89 % těžaři / 5 % humanitární fond / 5 % Issobella / 1 % node reward**.
- Coinbase maturity je **100 bloků** — první výplata dorazí po dosažení minima a zralosti coinbase (+ potvrzení výplatní transakce).
- V klientovi jsou dvě edice: **Public = „ZION Boost Miner“** (zdarma; ZION na peněženku uživatele + boost streamy pro ZION revenue/likviditu — v klientovi popsané otevřeně) a **VIP = „ZION Desktop“** (placená licence; boost na vlastní boost peněženky `srb.wallet`).

## 2. Lokální node (`zion-node`)

```bash
cd V31
cargo build --release --locked -p zion-core --bin zion-node
./target/release/zion-node --help
```

Na hlavní síti stačí uzel spustit bez dalšího nastavení. Sám se připojí na veřejný seed `207.180.217.100:8335` a zná aktivační výšky mainnetu (soft fork 13 100, QZION 167 000, nové role adresy 167 185, node reward 182 000). Vlastní peer zadáš přes `--peer <host>:8335` nebo `ZION_SEED_PEERS`; hodnota `ZION_SEED_PEERS=none` výchozí peer vypne. Uzel potřebuje odchozí spojení na TCP `8335`. Bloky stahuje po dávkách 500 a každý ověřuje, první synchronizace proto trvá hodiny.

## 3. Desktop klient (Electron, Public + VIP)

Vyžaduje **Node >= 22.13.0** a Rust.

```bash
npm --prefix clients/desktop ci
npm ci --ignore-scripts -w @zion/sdk
npm run verify:desktop          # typecheck + unit testy + esbuild bundle

# Sestavení nativních binárek do resources/ (vyplní BUILD-INFO.txt se shodným build_id):
node scripts/ops/prepare-desktop-resources.mjs --edition public   # nebo --edition vip

cd clients/desktop
ZION_MAC_ARCH=arm64 npm run dist:public:mac   # macOS Apple Silicon Public DMG+ZIP
ZION_MAC_ARCH=arm64 npm run dist:mac          # macOS Apple Silicon VIP DMG+ZIP
# Windows (na Windows hostu): npm run dist:public:win / npm run dist:win
# Linux (na Linux hostu):     npm run dist:public:linux / npm run dist:linux
```

SRBMiner není součástí zdrojáků ani balíčků. Kdo ho chce použít, stáhne si ho od autora a přidá: `cd clients/desktop && npm run srb -- --src <rozbalený adresář>`.

Linux balíčky pro vydání stavíme na Ubuntu 22.04 (glibc 2.35). Postup je v `.github/workflows/desktop-release.yml`.

## 4. Licence a bezpečnost
- Vlastní kód je pod licencí **MIT** (viz `LICENSE`).
- Kód třetích stran má licenci uvedenou v hlavičkách souborů. Pod **GPL** jsou Verthash kernely `V31/L1/miner/csrc/opencl/verthash_kernel.cl` a `sha3_512_*.cl`, `V31/L1/miner/csrc/opencl/ghostrider_ref/cryptonight.cl` a `V31/L1/native-ffi/csrc/ghostrider/real/sph/sha2.c`.
- Nikdy necommitujte `.env` soubory, privátní klíče ani seed phrases. Testovací vektory v testech slouží jen k ověření determinismu.
