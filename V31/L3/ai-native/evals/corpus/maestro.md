# Hiran v2.4 Maestro — orchestrace

Maestro je orchestrátor L3 vrstvy: intent → plan → DAG → layer agents.
Běží jako součást zion-ai-native API na /v2/* endpointech
(/v2/orchestrate, /v2/plan, /v2/classify, /v2/health-matrix, /v2/info).

Bezpečnostní model: mutující kroky (approval-flagged) jsou ve výchozím
stavu zakázány — vyžadují HIRAN_MAESTRO_MUTATIONS=1 a při nastaveném
MAESTRO_APPROVAL_TOKEN i hlavičku X-Maestro-Approve. Každé rozhodnutí se
appenduje do audit JSONL ($ZION_L3_AUDIT_DIR/maestro-YYYYMMDD.jsonl).

Maestro je read-only orchestrátor pro diagnostiku a plánování; nemění
konsensus, peníze ani konfiguraci služeb bez explicitního approval toku.
