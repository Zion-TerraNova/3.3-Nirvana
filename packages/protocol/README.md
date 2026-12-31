# `packages/protocol`

Sdílené typy a kontrakty. Importuje klient i server.

## Obsah

- WS zprávy a `PROTO_VERSION`
- Portal manifest (`PortalManifest` — id, title, icon, reads, writes, auth)
- API DTO pro BFF (pool, chain, status, archive)
- Validace (zod nebo ruční) — jediná pravda pro tvary

## Pravidla

- Žádný React, DOM ani fetch.
- `PROTO_VERSION` se mění jen s rozhodnutím a společným deployem.
- Veřejné API tvary (`/api/supply/*`, `/api/listing/*`) jsou zmrazené.
