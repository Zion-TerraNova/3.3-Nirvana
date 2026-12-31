## Build balíčků — vždy přes `npm run dist*`

`npm run dist` / `npm run dist:public` nejdřív zavolá bundler s danou edicí
a teprve pak `electron-builder`. **Nikdy nevolej `electron-builder` přímo** —
obalí aktuální `dist/` a když v něm zůstala druhá edice, vznikne „Public"
balíček s VIP UI (stalo se 2026-11-18 u 3.3.4).

Pojistka: bundler zapisuje `dist/edition.txt` a `scripts/dist.mjs` porovná
hodnotu s požadovanou edicí; při neshodě build skončí chybou.
