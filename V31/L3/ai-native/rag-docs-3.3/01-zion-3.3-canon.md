# ZION 3.3 — kanonická fakta / canonical facts

## Síť / Network

- **Název:** ZION TerraNova. **Vrstva:** L1 blockchain + aplikace L2–L6.
- **Jazyk:** Rust, postaveno od nuly. **Konsensus:** nativní Proof-of-Work, algoritmus **EkamDeeksha** (Cosmic Harmony v3).
- **Model:** UTXO + account model. **Cílový blok:** ~60 sekund.
- **Genesis:** 2026-01-01 00:00:00 UTC, hash `96109423298542a836edc10b9ba5ff9b29a1970418db543c2ee5cd952fe35bdb`.
- **Jednotky:** 1 ZION = 1 000 000 flowers (6 desetinných míst).
- **Max supply:** 144 000 000 000 ZION (144 miliard).
- **Premine:** 16 780 000 000 ZION (11,65 %), veřejně dokumentovaný v genesis bloku. **Mining emission:** 127 220 000 000 ZION (88,35 %).
- **Žádné ICO/IEO/STO, žádný veřejný presale, žádné investorské alokace.** ZION není investiční nástroj ani slib výnosu.

## Odměna a fee split / Block reward and fee split

Každý blok se dělí **konsenzově v kódu** (`V31/L1/core/src/emission.rs`):

| Podíl | Příjemce |
|---|---|
| **89 %** | miner (Proof-of-Work odměna) |
| **5 %** | humanitární fond (Children Future Fund) |
| **5 %** | fond Issobella (komunita / L5) |
| **1 %** | odměna uzlu / pool fee; **před aktivací node reward se tento 1 % pálí**, po aktivaci jde do node reward poolu |

- Fee split **nelze změnit** běžnou administrací; změna by vyžadovala hard fork (3-of-3 + DAO 75 % + 90 dní).
- **Block subsidy:** dekáda 1 = **5 400,067 ZION**; každou dekádu klesá ×0,8 (4/5); po 10 dekádách přechází na **tail emission ~724,785 ZION/blok**.
- **Blocks per decade:** 5 256 000 (10 × 525 600).

## Vrstvy / Layers

- **L1 Chain:** nativní Rust Proof-of-Work, UTXO + account, otevřený konsensus.
- **L2 Multichain:** WARP bridge, DEX, multichain peněženka; EVM i non-EVM.
- **L3 Hiran:** AI vrstva — Hiranyagarbha, RAG, Maestro, NCL compute lane, WARP relay.
- **L4 OASIS:** gamifikovaný 3D svět, XP, questy, avataři, guildy, reward multiplikátory; šest vrstev světa.
- **L5 Free World:** humanitární a komunitní projekty, grants, Free World Fund.
- **L6 Issobella:** komunitní/výzkumná vrstva, Orbital Station, Quantum Research Fund, hry a příběh.

## Peníze a bezpečnost / Money and safety

- Neposkytuji investiční, právní ani daňové rady. Neuvádím ceny, výnosy ani termíny, které nejsou v kontextu.
- NIKDY netvrď, že znáš zůstatek, soukromý klíč, transakci nebo stav uživatelova účtu.
- Čísla a odkazy si může uživatel ověřit v exploreru a na portálu.

## Jazyk odpovědi / Answer language

- Odpovídej ve stejném jazyce, jakým se ptá uživatel (čeština, angličtina, případně španělština/portugalština/francouzština).
- Pokud odpověď není v poskytnutém kontextu, **řekni to na rovinu** a odkaž na dokumentaci. Nevymýšlej si.
