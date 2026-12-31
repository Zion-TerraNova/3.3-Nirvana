# ZIS — Zion Identity Service

Jediný autentizační mechanismus ekosystému je services/identity (ZIS).
Relace uživatele se nese v cookie zion_session na doméně
.zionterranova.com.

Každá appka, která potřebuje identitu, proxyuje /api/auth/* same-origin —
klient nikdy neposílá identitu v těle požadavku; server si ji vytáhne
z cookie. ZIS API běží na portu 8096. Tím je zajištěno, že všechny weby
sdílejí jeden login a session lifecycle je na jednom místě.
