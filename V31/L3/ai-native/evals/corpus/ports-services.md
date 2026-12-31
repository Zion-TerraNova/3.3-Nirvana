# Porty a služby L3 ekosystému

Klíčové porty produkčního ekosystému ZION:

- 8001 — Hiranyagarbha AI Native API (L3 chat, RAG, Maestro /v2,
  NCL router pod /ncl).
- 8080 — pool API (statistiky, minery, payouty).
- 8443 — node RPC (historicky uváděný ve starší dokumentaci).
- 9445–9447 — JSON-RPC sondy node1/node2/node3 (ZION_NODE*_RPC).
- 8453 — WARP API (bridge+swap sloučené do warpd).
- 8454 — DEX API.
- 8456 — DAO API.
- 8094 — OASIS API, 8095 — FreeWorld API.
- 8096 — ZIS identity, 8097 — Isobella API.
- 9090 — Prometheus, 9100 — node exporter.

Všechny hodnoty lze přepsat env proměnnými ZION_* bez rebuildu.
