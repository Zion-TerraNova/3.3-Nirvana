# ZION Boost Miner / ZION Desktop 3.3.11

Dvě edice jednoho klienta. **Boost je zdarma** a těží ZION; **VIP** přidává plné
GPU streamy, výběr coinů a profit router. Kód je jeden, edice se liší jen
konfigurací buildu.

> **Nepodepsáno (unsigned beta).** Balíčky nemají Apple Developer ID ani Windows
> Authenticode, systém proto při prvním spuštění zobrazí varování. Ověřte si
> `SHA256SUMS.txt` u vydání.

## Opravy v 3.3.11

- **macOS: aplikace už nehlásí „je poškozená“.** Balíčky nesly neplatný podpis.
- **Windows: miner se spustí i bez ovladače grafiky** a těží na procesoru.
- Miner neposílá po zadrhnutí sítě podíly nad limit poolu a po ukončení skončí
  do pěti vteřin.

## Co přinesla verze 3.3.10


- **VRSC na procesoru zase funguje.** Verus 4. 12. 2026 přešel na VerusHash 2.3
  a starší miner od té doby dostával samé odmítnuté podíly.
- **ZION: miner odevzdá všechny nalezené podíly.** Dřív z jednoho spuštění karty
  vrátil jen jeden. Na RX 5600 XT + GTX 1070 Ti je to o třetinu víc podílů.
- **Víc karet najednou.** Každá karta má vlastní frontu, rychlejší nečeká na
  pomalejší. Karta bez volné paměti se vypne a ostatní těží dál.
- **QTC na AMD RX 5600/5700** je vlastním kernelem o pětinu rychlejší.
- **Pravdivá rychlost.** ZION se počítá v kH/s. Starší verze ukazovaly
  mnohonásobně víc, vaše karta tedy nezpomalila.
- **Automatické aktualizace edice Boost** fungují. Verze 3.3.7 až 3.3.9 novou
  verzi samy nenašly.
- **Spustí se na čistém počítači.** Windows nepotřebují Visual C++
  Redistributable, Linux má přibalený `libOpenCL` a stačí mu glibc 2.35, build
  s CUDA nespadne na PC bez karty NVIDIA.
- **Roztříštěná peněženka.** Když platba potřebuje víc vstupů, než se vejde do
  jedné transakce, klient to řekne a poradí místo „insufficient funds“.
- **Terminálový miner** je součástí vydání jako `zion-miner-3.3.11-…`.

### In English

- **3.3.11, macOS:** the app no longer opens with "is damaged"; its signature was
  broken. Allow it once in System Settings, Privacy & Security.
- **3.3.11, Windows:** the miner also starts without a graphics driver.

- **VRSC on the CPU works again** (VerusHash 2.3, required since 4 Dec 2026).
- **ZION: every share found is submitted**, and several cards mine independently.
- **QTC on AMD RX 5600/5700** is about 20 % faster with our own kernel.
- **Honest speed:** ZION is measured in kH/s. Older versions showed far too much.
- **Automatic updates** of the free edition work again on Windows and Linux.
- **Starts on a clean PC:** no Visual C++ runtime, `libOpenCL` included on Linux
  (glibc 2.35 or newer).
- **Terminal miner** included as `zion-miner-3.3.11-…`.
- Packages are unsigned beta. Verify them against `SHA256SUMS.txt`.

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

**macOS** — otevřete `.dmg`, přetáhněte aplikaci do Applications a spusťte ji.
Systém napoprvé odmítne neověřeného vývojáře. Otevřete Nastavení systému →
Soukromí a zabezpečení a dole zvolte „Přesto otevřít“.

**Windows** — spusťte `.exe` (NSIS). SmartScreen může vyžadovat
„More info → Run anyway".

**Linux** — `AppImage` (`chmod +x`, spustit) nebo `.deb`
(`sudo dpkg -i …`).

Po instalaci projde klient 5krokovým wizardem: hardware → backend → peněženka →
plán → start. Bez terminálu a bez env proměnných.

## Systémové požadavky

- macOS 12+ (Apple Silicon i Intel — balíček musí odpovídat archu)
- Windows 10+ x64
- Linux x64 s glibc 2.35+ (Ubuntu 22.04, Debian 12 a novější)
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
- Nepodepsaný klient na macOS se sám neaktualizuje, novou verzi stáhněte ručně.
- macOS balíček je vázaný na arch: arm64 build neběží na Intelu a naopak.
- VIP edice se distribuuje licence-gated feedem, ne z GitHubu.
- Telemetrie: klient neposílá žádná data bez souhlasu; server-side se počítají
  jen aktivace licencí.

## 3.3.8 — ZionEngine jako hlavní UI klienta (D-103, 29. 12. 2026)
- Hlavní okno klienta je nyní nativně vložený **ZionEngine na apexu** se zúženým mostem `window.zionMiner` (`sandbox: true`): reálný start/stop mineru, lokální ZION hashrate a GPU přehled přímo v Hubu „Těžba“ a okamžitý boost reaktoru Endurance / Araratu bez čekání na pool.
- Plný původní panel zůstává vedlejším oknem („Hardware a pokročilé nastavení“, peněženka, licence, node, logy) a jako offline fallback při výpadku sítě.
- Bezpečnost: web nemá přístup k seedům/`window.zion`; Public zůstává zero-config vázaný na peněženku z trezoru; změna payout adresy v VIP vyžaduje nativní potvrzení.
