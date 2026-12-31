# ZION Boost Miner / ZION Desktop 3.3.6

Dvě edice jednoho klienta. **Boost je zdarma** a těží ZION; **VIP** přidává plné
GPU streamy, výběr coinů a profit router. Kód je jeden — edice se liší jen
konfigurací buildu.

> **Nepodepsáno (unsigned).** Balíčky v tomto vydání nemají Apple Developer ID
> ani Windows Authenticode. macOS při prvním spuštění zobrazí Gatekeeper
> varování („Otevřít i přesto" / pravý klik → Otevřít). Ověřujte prosím
> `SHA256SUMS.txt` u každého vydání.

## Co je nového proti 3.3.4

- **SRBMiner sidecar pro QTU** — externí QTU stream může běžet přes SRBMiner
  (vyšší hashrate na AMD), s automatickou migrací staré konfigurace a úklidem
  procesů (`srb-sidecar`, `srb-config`, `srb-cleanup`).
- **Pool payouty v peněžence** — transakční ID výplat z poolu a jasné oddělení
  nevyplaceného zůstatku; opraven nulový zůstatek minera (chybějící coin
  v pool API cestě).
- **GPU telemetrie obou výrobců** — NVIDIA i AMD vedle sebe, čerstvá data hned
  po startu, clock a MH/W.
- **Konfigurovatelný ZION GPU work size** pro CUDA.
- **Engine B homepage** — XMRig-style přehled, Mining Hardware panel s on/off
  kartami, dlaždice ekosystému.
- **Opravy UI** — overflow stream tabulky, ticker ZIONu i bez `coin` pole z API.

## Edice

| | **Boost (zdarma)** | **VIP (placený)** |
|---|---|---|
| Balíček | `zion-boost-miner` | `zion-desktop` |
| Stream 1 | ZION (GPU, jinak CPU) | ZION (GPU, volba backendu) |
| Boost streamy | pevně QTU (GPU) + VRSC (CPU) | volitelné coiny |
| Druhý GPU stream | nikdy | ano, s VRAM preflightem |
| Profit router | vypnutý | zapnutý |
| Update feed | GitHub Releases | `updates.zionterranova.com` (licence) |
| Licence | není | `ZION-VIP-…`, device limit 2, grace 30 dní |

Boost streamy jsou vždy zapnuté a vydělávají pro rozvoj ZIONu — nejsou to vaše
coiny a nemusíte se o ně starat. Nic se neskrývá: Boost edice nezobrazuje názvy
externích coinů ani pool URL.

## Instalace

**macOS** — otevřete `.dmg`, přetáhněte aplikaci do Applications. Při prvním
spuštění: pravý klik → Otevřít (kvůli nepodepsanému buildu).

**Windows** — spusťte `.exe` (NSIS). SmartScreen může vyžadovat
„More info → Run anyway".

**Linux** — `AppImage` (`chmod +x`, spustit) nebo `.deb`
(`sudo dpkg -i …`).

Po instalaci projde klient 5krokovým wizardem: hardware → backend → peněženka →
plán → start. Bez terminálu a bez env proměnných.

## Systémové požadavky

- macOS 12+ (Apple Silicon i Intel — balíček musí odpovídat archu)
- Windows 10+ x64
- Linux glibc 2.31+ x64 (AppImage/deb)
- GPU: Metal (macOS), OpenCL nebo CUDA (Windows/Linux); CPU fallback funguje
  všude, ale je řádově pomalejší

## Ověření

```bash
# macOS / Linux
shasum -a 256 -c SHA256SUMS.txt
# Windows
Get-FileHash .\zion-boost-miner-*.exe -Algorithm SHA256
```

Porovnejte s `SHA256SUMS.txt` v příslušném vydání. Binárky mineru uvnitř
balíčku hlásí build id, které odpovídá `BUILD-INFO.txt`.

## Známá omezení

- Balíčky jsou **nepodepsané** (certy v procesu) — viz varování výše.
- macOS balíček je vázaný na arch: arm64 build neběží na Intelu a naopak.
- VIP edice se distribuuje licence-gated feedem, ne z GitHubu.
- Telemetrie: klient neposílá žádná data bez souhlasu; server-side se počítají
  jen aktivace licencí.

## 3.3.8 — ZionEngine jako hlavní UI klienta (D-103, 29. 12. 2026)
- Hlavní okno klienta je nyní nativně vložený **ZionEngine na apexu** se zúženým mostem `window.zionMiner` (`sandbox: true`): reálný start/stop mineru, lokální ZION hashrate a GPU přehled přímo v Hubu „Těžba“ a okamžitý boost reaktoru Endurance / Araratu bez čekání na pool.
- Plný původní panel zůstává vedlejším oknem („Hardware a pokročilé nastavení“, peněženka, licence, node, logy) a jako offline fallback při výpadku sítě.
- Bezpečnost: web nemá přístup k seedům/`window.zion`; Public zůstává zero-config vázaný na peněženku z trezoru; změna payout adresy v VIP vyžaduje nativní potvrzení.
