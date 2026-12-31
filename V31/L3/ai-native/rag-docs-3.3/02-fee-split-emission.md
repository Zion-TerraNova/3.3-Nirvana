# Fee split a emise ZION / ZION fee split and emission

## Fee split každého bloku

Odměna za blok se dělí takto:

- **89 % miner** — Proof-of-Work odměna.
- **5 % humanitární fond** — Children Future Fund, trvalý tithe.
- **5 % fond Issobella** — komunitní/L5 fond.
- **1 % odměna uzlu / pool fee** — před aktivací node reward se tento 1 % pálí (nemintuje se); po aktivaci se mintí do node reward poolu a rozděluje full uzlům.

Součet je vždy 100 %. Miner absorbuje rounding dust, takže čtyři části vždy sedí na subsidy. Hodnoty jsou v kódu `V31/L1/core/src/emission.rs`; není to marketingový slib.

## Emisní plán

- Dekáda 1: **5 400,067 ZION** za blok.
- Každá další dekáda: **×0,8** (4/5).
- Deset dekád = 5 256 000 bloků na dekádu, ~100 let.
- Po 10. dekádě: **tail emission ~724,785 ZION** za blok, trvale.
- Max supply 144 000 000 000 ZION; premine 16 780 000 000; mining emission 127 220 000 000.

## Bezpečnostní poznámka

Fee split ani emisi nelze měnit běžným adminem. Změna vyžaduje hard fork: 3-of-3 multisig + DAO 75 % + 90denní lhůta. Uživatel si může pravidla ověřit v otevřeném kódu a v exploreru.
