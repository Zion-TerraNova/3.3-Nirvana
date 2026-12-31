use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;
use zion_ai_native::autotuner::{AutotuneReport, DharmaAutotuner};
use zion_ai_native::consciousness_engine::ConsciousnessEngine;
use zion_ai_native::knowledge_base::KnowledgeConfig;
use zion_ai_native::lexical::Bm25Index;
use zion_ai_native::llm_backend::RemoteHttpBackend;
use zion_ai_native::maestro::Maestro;
use zion_ai_native::ncl_jobs::{self, NclConfig, NclJobRequest, NclReceipt};
use zion_ai_native::orchestrator::Orchestrator;
use zion_ai_native::rag::EmbeddingInputType;
use zion_ai_native::retrieval::{retrieve, RetrievalGate, RetrievalOutcome, RetrievalVerdict};
use zion_ai_native::task::{AiTask, AiTaskType, TaskQueue};
use zion_ai_native::tool_registry::Intent;
use zion_ai_native::types::{Agent, AgentCapability};
use zion_ai_native::{
    chunk_document_text, collect_markdown_chunks_from_relative_roots,
    BUDDHISM_CLASSICAL_CORPUS_ROOTS, BUDDHISM_RAG_CORPUS_ROOTS, BUDDHISM_TIBETAN_CORPUS_ROOTS,
};
use zion_ai_native::{
    EchoBackend, EmbeddingBackend, LlmBackend, LlmRequest, MemoryEntry, MemoryEventKind,
    MmlModality, MockEmbeddingBackend, RagDocument, VectorStore,
};
use zion_ncl::{
    create_router as ncl_router, JobScheduler, NclAppState, PricingEngine, ReputationRegistry,
};

struct RagIndexState {
    store: VectorStore,
    bm25: Bm25Index,
    /// doc id → chunk metadata (source / path_repo_relative / origin_path),
    /// populated by `seed_rag`; used to render readable citations.
    doc_meta: HashMap<String, HashMap<String, String>>,
    last_indexed_at: Option<String>,
}

/// Rolling record of routing decisions, surfaced by `GET /v2/maestro/status`.
///
/// The ops panel needs to answer "what did the model actually say?" — so the
/// raw label is kept next to the resolved intent (the resolver can repair it).
#[derive(Default)]
struct MaestroTelemetry {
    recent: VecDeque<Value>,
    keyword: u64,
    model: u64,
    rule: u64,
    /// How often the model label had to be repaired by the resolver.
    repairs: u64,
    /// Sum/count of measured generation speed (tok/s) for model decisions.
    tok_s_sum: f64,
    tok_s_n: u64,
    /// Decisions per canonical intent (bounded by the intent enum size).
    by_intent: HashMap<String, u64>,
}

impl MaestroTelemetry {
    const MAX_RECENT: usize = 25;

    fn record(
        &mut self,
        input: &str,
        intent: &str,
        source: &str,
        label: Option<&str>,
        ms: u128,
        tok_s: Option<f64>,
    ) {
        match source {
            "keyword" => self.keyword += 1,
            "model" => self.model += 1,
            _ => self.rule += 1,
        }
        *self.by_intent.entry(intent.to_string()).or_insert(0) += 1;
        if let Some(raw) = label {
            if raw != intent {
                self.repairs += 1;
            }
        }
        if let Some(v) = tok_s.filter(|v| *v > 0.0) {
            self.tok_s_sum += v;
            self.tok_s_n += 1;
        }
        let mut short: String = input.chars().take(140).collect();
        if input.chars().count() > 140 {
            short.push('…');
        }
        self.recent.push_front(json!({
            "at": Utc::now().to_rfc3339(),
            "input": short,
            "intent": intent,
            "source": source,
            "label": label,
            "ms": ms,
            "tok_s": tok_s,
        }));
        while self.recent.len() > Self::MAX_RECENT {
            self.recent.pop_back();
        }
    }

    fn intents_json(&self) -> Value {
        let mut rows: Vec<(&String, &u64)> = self.by_intent.iter().collect();
        rows.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        Value::Array(
            rows.iter()
                .take(10)
                .map(|(k, v)| json!({"intent": k, "count": v}))
                .collect(),
        )
    }
}

/// One routing decision: canonical intent + which layer decided + raw label.
struct RouteDecision {
    intent: Intent,
    source: &'static str,
    label: Option<String>,
    /// Measured generation speed when the model decided (llama `timings`).
    tok_s: Option<f64>,
}

/// keyword veto → model → rule-based classifier.
///
/// This is the single place that decides *how* an intent is chosen; the
/// orchestrate and classify handlers both use it so the panel never shows a
/// different answer than the planner used.
async fn route_intent(state: &AppState, input: &str) -> RouteDecision {
    if let Some(intent) = zion_ai_native::maestro_router::keyword_intent(input) {
        return RouteDecision {
            intent,
            source: "keyword",
            label: None,
            tok_s: None,
        };
    }
    if let Some(router) = state.maestro_router.as_ref() {
        if let Some(answer) = router.classify_detailed(input).await {
            return RouteDecision {
                intent: answer.intent,
                source: "model",
                label: Some(answer.label),
                tok_s: Some(answer.tok_per_second).filter(|v| *v > 0.0),
            };
        }
    }
    RouteDecision {
        intent: zion_ai_native::intent::classify_rule_based(input),
        source: "rule",
        label: None,
        tok_s: None,
    }
}

fn record_route(state: &AppState, input: &str, routed: &RouteDecision, ms: u128) {
    if let Ok(mut t) = state.maestro_telemetry.lock() {
        t.record(
            input,
            &format!("{:?}", routed.intent),
            routed.source,
            routed.label.as_deref(),
            ms,
            routed.tok_s,
        );
    }
}

struct AppState {
    started_at: Instant,
    started_at_rfc3339: String,
    remote_backend: Option<RemoteHttpBackend>,
    /// Secondary LLM endpoints tried in order when the primary fails
    /// (`LLM_FALLBACK_URL` + `LLM_FALLBACK_URLS` — např. EDGE2 CPU, pak Vast).
    /// Keeps the chat service alive instead of degrading to the RAG echo.
    fallback_backends: Vec<RemoteHttpBackend>,
    remote_base_url: Option<String>,
    model: String,
    backend_mode: String,
    echo_backend: EchoBackend,
    autotune_enabled: bool,
    consciousness_engine: Mutex<ConsciousnessEngine>,
    rag: Mutex<RagIndexState>,
    autotuner: Mutex<DharmaAutotuner>,
    request_count: AtomicU64,
    session_count: AtomicU64,
    node_rpc_addr: String,
    pool_api_url: String,
    orchestrator: Mutex<Orchestrator>,
    task_queue: Mutex<TaskQueue>,
    /// Retrieval confidence gate for /chat citations (N3-1 / 5.B1).
    retrieval_gate: RetrievalGate,
    /// Hiran v2.4 Maestro — intent → plan → DAG → layer agents.
    /// `None` when `HIRAN_MAESTRO_ENABLED=0`.
    maestro: Option<Maestro>,
    /// Optional model-backed intent router (`HIRAN_MAESTRO_ROUTER=model`).
    /// Failures fall back to the rule classifier inside the handler.
    maestro_router: Option<zion_ai_native::maestro_router::MaestroModelRouter>,
    /// Last routing decisions + per-source counters for the ops panel.
    maestro_telemetry: Mutex<MaestroTelemetry>,
    /// Autonomous NCL bridge (caps from env, see `ncl_jobs`).
    ncl_cfg: NclConfig,
    /// Last NCL submissions (newest first) for the ops panel.
    ncl_recent: Mutex<VecDeque<Value>>,
    /// Submission timestamps for the hourly rate limit.
    ncl_rate: Mutex<Vec<Instant>>,
    /// Append-only NCL submission history (survives restarts).
    ncl_history_file: String,
    /// Scheduled care jobs (D-071) — status for the ops panel.
    care_sched_status: Mutex<Value>,
    /// Dharma policy manifest — authoritative action classification (N3-3).
    policy: zion_ai_native::dharma_policy::PolicyManifest,
    /// Per-request human-approval queue for mutating plans (N3-3).
    approvals: Mutex<zion_ai_native::dharma_policy::ApprovalStore>,
    ncl_state: NclAppState,
    ncl_pricing: PricingEngine,
}

// ─── Scheduled care jobs (D-071) ─────────────────────────────────────────────
//
// Once per care epoch (300 s) submit one deterministic care job, rotating over
// the 11 care tasks. Caps stay fail-closed: the same hourly limiter as manual
// submits is checked first (`ncl_rate_check`), plus a dedicated scheduler
// budget (`HIRAN_CARE_SCHED_MAX_PER_HOUR`) so operators keep headroom.
// Dedupe is by `(task, epoch)` against the persistent history, so a restart
// never re-submits work that already exists.

const CARE_TASK_SLUGS: [&str; 11] = [
    "constitutional-audit",
    "npu-inference-quality",
    "l1-anomaly-detection",
    "liquidity-health",
    "dao-proposal-audit",
    "warp-bridge-audit",
    "hiran-inference",
    "smart-contract-verify",
    "community-health",
    "long-horizon-monitoring",
    "myth-code-consistency",
];

#[derive(Debug, Clone)]
struct CareSchedConfig {
    enabled: bool,
    interval: Duration,
    max_per_hour: u32,
}

impl CareSchedConfig {
    fn from_env() -> Self {
        let env_u64 = |key: &str, default: u64| {
            std::env::var(key)
                .ok()
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(default)
        };
        Self {
            // Opt-in: the systemd drop-in enables it in production.
            enabled: std::env::var("HIRAN_CARE_SCHED_ENABLED")
                .map(|v| v != "0")
                .unwrap_or(false),
            interval: Duration::from_secs(
                env_u64("HIRAN_CARE_SCHED_INTERVAL_SECS", 300).clamp(1, 86_400),
            ),
            max_per_hour: env_u64("HIRAN_CARE_SCHED_MAX_PER_HOUR", 12).clamp(1, 60) as u32,
        }
    }
}

/// `true` when the history already contains `poc:v1:<task>:e<epoch>`.
fn history_has_care_job(text: &str, task: &str, epoch: u64) -> bool {
    let needle = format!("poc:v1:{task}:e{epoch}");
    text.lines().rev().take(500).any(|line| {
        serde_json::from_str::<Value>(line)
            .ok()
            .and_then(|v| {
                v.get("model_id")
                    .and_then(Value::as_str)
                    .map(|m| m == needle)
            })
            .unwrap_or(false)
    })
}

fn care_job_submitted(state: &AppState, task: &str, epoch: u64) -> bool {
    let Ok(text) = std::fs::read_to_string(&state.ncl_history_file) else {
        return false;
    };
    history_has_care_job(&text, task, epoch)
}

async fn care_scheduler_loop(state: Arc<AppState>, cfg: CareSchedConfig) {
    let mut task_idx = 0usize;
    let mut sched_rate: Vec<Instant> = Vec::new();
    // Let the workers and NCL settle after a restart before the first submit.
    tokio::time::sleep(Duration::from_secs(10)).await;
    loop {
        let epoch = ncl_jobs::current_care_epoch();
        let mut status = json!({
            "enabled": true,
            "interval_secs": cfg.interval.as_secs(),
            "max_per_hour": cfg.max_per_hour,
            "epoch": epoch,
            "last_task": Value::Null,
            "last_job_id": Value::Null,
            "last_error": Value::Null,
            "last_at": Value::Null,
        });
        if !state.ncl_cfg.autonomous {
            status["last_error"] = json!("HIRAN_NCL_AUTONOMOUS=0");
        } else if emergency_stopped(&state) {
            status["last_error"] = json!("emergency_stopped");
        } else {
            let now = Instant::now();
            sched_rate.retain(|t| now.duration_since(*t) < Duration::from_secs(3600));
            if sched_rate.len() as u32 >= cfg.max_per_hour {
                status["last_error"] = json!("scheduler budget exhausted");
            } else {
                let chosen = (0..CARE_TASK_SLUGS.len())
                    .map(|offset| (task_idx + offset) % CARE_TASK_SLUGS.len())
                    .find(|idx| !care_job_submitted(&state, CARE_TASK_SLUGS[*idx], epoch));
                match chosen {
                    None => status["last_error"] = json!("all care tasks covered for this epoch"),
                    Some(idx) => {
                        let task = CARE_TASK_SLUGS[idx];
                        if let Err(e) = ncl_rate_check(&state) {
                            status["last_error"] = json!(e);
                        } else {
                            let req = NclJobRequest {
                                care_task: Some(task.to_string()),
                                ..Default::default()
                            };
                            match ncl_jobs::submit(&state.ncl_cfg, &req).await {
                                Ok(receipt) => {
                                    ncl_record(&state, &receipt, "scheduler");
                                    v2_audit(
                                        "ncl_submit",
                                        json!({
                                            "source": "scheduler",
                                            "task": task,
                                            "epoch": epoch,
                                            "job_id": receipt.job_id,
                                            "reward_flowers": receipt.reward_flowers,
                                        }),
                                    );
                                    sched_rate.push(Instant::now());
                                    task_idx = (idx + 1) % CARE_TASK_SLUGS.len();
                                    status["last_task"] = json!(task);
                                    status["last_job_id"] = json!(receipt.job_id);
                                    status["last_at"] = json!(Utc::now().to_rfc3339());
                                }
                                Err(e) => {
                                    v2_audit(
                                        "ncl_submit_failed",
                                        json!({
                                            "source": "scheduler",
                                            "task": task,
                                            "epoch": epoch,
                                            "error": e,
                                        }),
                                    );
                                    status["last_error"] = json!(e);
                                }
                            }
                        }
                    }
                }
            }
        }
        if let Ok(mut s) = state.care_sched_status.lock() {
            *s = status;
        }
        tokio::time::sleep(cfg.interval).await;
    }
}

#[derive(Deserialize)]
struct ChatRequest {
    message: String,
}

#[derive(Deserialize)]
struct RagQueryRequest {
    query: String,
}

// ─── Orchestrator request types ───────────────────────────────────────────────

#[derive(Deserialize)]
struct RegisterAgentRequest {
    name: String,
    owner: String,
    wallet_address: String,
    #[serde(default)]
    staked_zion: u64,
}

#[derive(Deserialize)]
struct GrantCapabilityRequest {
    capability: String,
}

#[derive(Deserialize)]
struct ElevateConsciousnessRequest {
    level: u8,
}

#[derive(Deserialize)]
struct DispatchTaskRequest {
    task_type: String,
    model_id: String,
    submitter: String,
    input: Value,
    #[serde(default = "default_reward")]
    reward_flowers: u64,
    #[serde(default = "default_priority")]
    priority: u8,
    #[serde(default = "default_consciousness")]
    required_consciousness: u8,
}

fn default_reward() -> u64 {
    1_000
}
fn default_priority() -> u8 {
    5
}
fn default_consciousness() -> u8 {
    1
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    // AppState construction must happen BEFORE the tokio runtime exists:
    // `RemoteHttpBackend` builds a `reqwest::blocking::Client`, which
    // panics when created inside an async runtime context.
    let state = Arc::new(AppState::from_env());

    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(run(state))
}

async fn run(state: Arc<AppState>) -> anyhow::Result<()> {
    let bind = std::env::var("HIRANYAGARBHA_BIND")
        .unwrap_or_else(|_| "127.0.0.1:8001".to_string())
        .parse::<SocketAddr>()?;

    // Auto-seed RAG on startup
    if let Err(e) = seed_rag(&state) {
        tracing::error!(error = %e, "failed_to_auto_seed_rag");
    }

    // Scheduled care jobs (D-071) — opt-in via systemd drop-in.
    let care_sched_cfg = CareSchedConfig::from_env();
    if care_sched_cfg.enabled {
        tracing::info!(
            interval_secs = care_sched_cfg.interval.as_secs(),
            max_per_hour = care_sched_cfg.max_per_hour,
            "care scheduler enabled"
        );
        let sched_state = state.clone();
        tokio::spawn(care_scheduler_loop(sched_state, care_sched_cfg));
    }

    // Spawn Autotune in background — opt-in only (HIRANYAGARBHA_AUTOTUNE).
    // The blocking remote LLM call runs on the blocking thread pool so the
    // async workers stay responsive.
    if state.autotune_enabled {
        let autotune_state = state.clone();
        tokio::spawn(async move {
            tokio::time::sleep(tokio::time::Duration::from_secs(5)).await;
            let _ = tokio::task::spawn_blocking(move || run_autotune(&autotune_state)).await;
        });
    }

    // Mount full NCL router at /ncl/* (scheduler, jobs, workers, leaderboard)
    let ncl_app = ncl_router(state.ncl_state.clone());

    let app = Router::new()
        .route("/health", get(health))
        .route("/status", get(status))
        .route("/config", get(config))
        .route("/chat", post(chat))
        .route("/memory", get(memory_list))
        .route("/memory/flush", post(memory_flush))
        .route("/rag/index", post(rag_index))
        .route("/rag/query", post(rag_query))
        .route("/rag/autotune", post(rag_autotune))
        .route("/tasks", get(tasks))
        .route("/tasks/dispatch", post(tasks_dispatch))
        .route("/warp/status", get(warp_status))
        .route("/ncl/status", get(ncl_status))
        .route("/ncl/price", get(ncl_price))
        .route("/oasis/status", get(oasis_status))
        // ── Orchestrator: agent management ────────────────────────────────
        .route("/agents", get(agents_list).post(agents_register))
        .route("/agents/:id", get(agents_get).delete(agents_terminate))
        .route("/agents/:id/capabilities", post(agents_grant_capability))
        .route(
            "/agents/:id/consciousness",
            get(agents_get_consciousness).post(agents_elevate_consciousness),
        )
        .route("/agents/:id/messages", get(agents_get_messages))
        // ── Orchestrator: status ──────────────────────────────────────────
        .route("/orchestrator/status", get(orchestrator_status))
        // ── Hiran v2.4 Maestro (orchestration) ─────────────────────────────
        .route("/v2/orchestrate", post(v2_orchestrate))
        .route("/v2/classify", post(v2_classify))
        .route("/v2/maestro/status", get(v2_maestro_status))
        // ── NCL: autonomous job submission (capped, audited) ───────────────
        .route("/v2/ncl/jobs", post(v2_ncl_submit))
        .route("/v2/ncl/jobs/:id", get(v2_ncl_job))
        .route("/v2/ncl/status", get(v2_ncl_status))
        .route("/v2/ncl/history", get(v2_ncl_history))
        .route("/v2/poc/proofs", get(v2_poc_proofs))
        .route("/v2/poc/verify", get(v2_poc_verify))
        .route("/v2/poc/verify-job", post(v2_poc_verify_job))
        .route("/v2/maestro/plan", get(v2_maestro_plan))
        .route("/v2/plan", post(v2_plan))
        .route("/v2/health-matrix", get(v2_health_matrix))
        .route("/v2/info", get(v2_info))
        .route("/v2/policy", get(v2_policy))
        .route(
            "/v2/approvals",
            get(v2_approvals_list).post(v2_approvals_create),
        )
        .route("/v2/approvals/:id/approve", post(v2_approval_approve))
        .route("/v2/approvals/:id/deny", post(v2_approval_deny))
        .route("/v2/approvals/:id/execute", post(v2_approval_execute))
        .route("/v2/emergency", get(v2_emergency_status))
        .route("/v2/emergency-stop", post(v2_emergency_stop))
        .route("/v2/emergency-resume", post(v2_emergency_resume))
        // ── Telemetry + Optimizer (agent-cli L3 integration) ─────────────────
        .route("/telemetry", get(telemetry_handler))
        .route("/optimizer/run", post(optimizer_run_handler))
        .with_state(state)
        // ── NCL: Neural Compute Layer (full API at /ncl/*) ────────────────
        .nest("/ncl", ncl_app);

    let listener = tokio::net::TcpListener::bind(bind).await?;
    tracing::info!(%bind, "hiranyagarbha_api_ready");
    axum::serve(listener, app).await?;
    Ok(())
}

impl AppState {
    fn from_env() -> Self {
        let model = std::env::var("LLM_MODEL").unwrap_or_else(|_| "zion-expert".to_string());
        let base_url = std::env::var("LLM_BASE_URL")
            .ok()
            .filter(|v| !v.trim().is_empty());
        let api_key = std::env::var("NVIDIA_API_KEY")
            .ok()
            .filter(|v| !v.trim().is_empty());
        let backend_pref =
            std::env::var("HIRANYAGARBHA_BACKEND").unwrap_or_else(|_| "auto".to_string());

        // Request timeouts. The primary host is normally a GPU box reached
        // through an SSH tunnel; if that tunnel dies the TCP connect succeeds
        // but no answer ever comes, so the primary needs a bounded timeout for
        // the fallback chain to kick in.
        let llm_timeout_secs = std::env::var("LLM_TIMEOUT_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(90);
        let llm_fallback_timeout_secs = std::env::var("LLM_FALLBACK_TIMEOUT_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(180);

        let remote_backend = if backend_pref.eq_ignore_ascii_case("echo") {
            None
        } else {
            base_url.as_ref().and_then(|url| {
                RemoteHttpBackend::new_with_timeout(
                    url.clone(),
                    model.clone(),
                    api_key.clone(),
                    llm_timeout_secs,
                )
                .ok()
            })
        };

        // Secondary endpoints — tried in order when the primary fails.
        // `LLM_FALLBACK_URL` (legacy, always first) + `LLM_FALLBACK_URLS`
        // (comma-separated chain, e.g. EDGE2 CPU → Vast GPU leg).
        let fallback_urls = parse_fallback_urls(
            std::env::var("LLM_FALLBACK_URL").ok(),
            std::env::var("LLM_FALLBACK_URLS").ok(),
        );
        let fallback_backends: Vec<RemoteHttpBackend> = fallback_urls
            .into_iter()
            .filter_map(|url| {
                RemoteHttpBackend::new_with_timeout(
                    url.clone(),
                    model.clone(),
                    api_key.clone(),
                    llm_fallback_timeout_secs,
                )
                .ok()
            })
            .collect();
        if !fallback_backends.is_empty() {
            tracing::info!(
                fallbacks = fallback_backends.len(),
                "fallback_backends_ready"
            );
        }

        let backend_mode = backend_pref.clone();

        let max_agents = std::env::var("HIRANYAGARBHA_MAX_AGENTS")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(100);

        Self {
            started_at: Instant::now(),
            started_at_rfc3339: Utc::now().to_rfc3339(),
            remote_backend,
            fallback_backends,
            remote_base_url: base_url,
            model,
            backend_mode,
            echo_backend: EchoBackend::new("hiranyagarbha-echo-fallback"),
            autotune_enabled: autotune_enabled(),
            consciousness_engine: Mutex::new(ConsciousnessEngine::new("hiranyagarbha-v2")),
            rag: Mutex::new(RagIndexState {
                store: VectorStore::new(),
                bm25: Bm25Index::build(Vec::new()),
                doc_meta: HashMap::new(),
                last_indexed_at: None,
            }),
            autotuner: Mutex::new(DharmaAutotuner::new()),
            request_count: AtomicU64::new(0),
            session_count: AtomicU64::new(0),
            node_rpc_addr: std::env::var("ZION_NODE_RPC_ADDR")
                .unwrap_or_else(|_| "127.0.0.1:9445".to_string()),
            pool_api_url: std::env::var("ZION_POOL_API_URL")
                .unwrap_or_else(|_| "http://127.0.0.1:8080".to_string()),
            orchestrator: Mutex::new(Orchestrator::new(max_agents)),
            task_queue: Mutex::new(TaskQueue::new()),
            retrieval_gate: RetrievalGate::from_env(),
            maestro: if std::env::var("HIRAN_MAESTRO_ENABLED").ok().as_deref() == Some("0") {
                None
            } else {
                Some(Maestro::new())
            },
            maestro_router: zion_ai_native::maestro_router::MaestroModelRouter::from_env(),
            maestro_telemetry: Mutex::new(MaestroTelemetry::default()),
            ncl_cfg: NclConfig::from_env(),
            ncl_recent: Mutex::new(VecDeque::new()),
            ncl_rate: Mutex::new(Vec::new()),
            ncl_history_file: std::env::var("NCL_HISTORY_FILE")
                .unwrap_or_else(|_| "/opt/zion/data/ncl-history.jsonl".to_string()),
            care_sched_status: Mutex::new(json!({"enabled": false})),
            policy: zion_ai_native::dharma_policy::PolicyManifest::from_env(),
            approvals: Mutex::new(approval_store_from_env()),
            ncl_state: NclAppState {
                scheduler: Arc::new(Mutex::new(JobScheduler::new(1000))),
                reputation: Arc::new(Mutex::new(ReputationRegistry::new())),
                store: None,
            },
            ncl_pricing: PricingEngine::with_defaults(),
        }
    }
}

/// Approval queue from env: `HIRAN_APPROVALS_JOURNAL=/path/journal.jsonl`
/// makes pending approvals survive a restart (append-only replay); without it
/// the queue stays in-memory. TTL: `HIRAN_APPROVALS_TTL_HOURS` (default 24).
fn approval_store_from_env() -> zion_ai_native::dharma_policy::ApprovalStore {
    let ttl_hours = std::env::var("HIRAN_APPROVALS_TTL_HOURS")
        .ok()
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|h| *h > 0)
        .unwrap_or(24);
    match std::env::var("HIRAN_APPROVALS_JOURNAL") {
        Ok(path) if !path.trim().is_empty() => {
            let path = path.trim().to_string();
            let (store, replayed) =
                zion_ai_native::dharma_policy::ApprovalStore::with_journal(ttl_hours, &path);
            tracing::info!(journal = %path, replayed, "approval queue is durable");
            store
        }
        _ => zion_ai_native::dharma_policy::ApprovalStore::new(ttl_hours),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BuddhismRagPreset {
    Off,
    All,
    Classical,
    Tibetan,
}

fn buddhism_rag_preset() -> BuddhismRagPreset {
    match std::env::var("ZION_RAG_BUDDHISM")
        .unwrap_or_default()
        .to_lowercase()
        .as_str()
    {
        "" | "0" | "false" | "no" => BuddhismRagPreset::Off,
        "classical" => BuddhismRagPreset::Classical,
        "tibetan" => BuddhismRagPreset::Tibetan,
        _ => BuddhismRagPreset::All,
    }
}

/// Autotune is opt-in: `HIRANYAGARBHA_AUTOTUNE` must be "1", "true" or
/// "yes" (case-insensitive). Default OFF — the refined system prompt is raw
/// model output and must never be applied implicitly.
fn parse_autotune_flag(value: &str) -> bool {
    matches!(value.to_lowercase().as_str(), "1" | "true" | "yes")
}

fn autotune_enabled() -> bool {
    std::env::var("HIRANYAGARBHA_AUTOTUNE")
        .map(|v| parse_autotune_flag(&v))
        .unwrap_or(false)
}

/// Složí fallback řetězec LLM endpointů.
///
/// `LLM_FALLBACK_URL` (legacy, vždy první) + `LLM_FALLBACK_URLS`
/// (čárkou oddělený seznam, zkouší se v daném pořadí). Normalizuje
/// trim + trailing `/`, zahazuje prázdné a ne-HTTP hodnoty a duplicitní
/// URL — duplicitní backend by jen znovu čekal na tentýž mrtvý host.
fn parse_fallback_urls(
    fallback_url: Option<String>,
    fallback_urls_csv: Option<String>,
) -> Vec<String> {
    let mut urls: Vec<String> = Vec::new();
    if let Some(u) = fallback_url {
        urls.push(u);
    }
    if let Some(csv) = fallback_urls_csv {
        urls.extend(csv.split(',').map(str::to_string));
    }
    urls.into_iter()
        .map(|u| u.trim().trim_end_matches('/').to_string())
        .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
        .fold(Vec::new(), |mut acc: Vec<String>, u| {
            if !acc.contains(&u) {
                acc.push(u);
            }
            acc
        })
}

fn workspace_root_path() -> PathBuf {
    std::env::var("ZION_WORKSPACE_ROOT")
        .ok()
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .and_then(|p| p.canonicalize().ok())
        .or_else(|| {
            std::env::current_dir()
                .ok()
                .and_then(|p| p.canonicalize().ok())
        })
        .unwrap_or_else(|| PathBuf::from("."))
}

fn chunk_zion_docs_flag() -> bool {
    match std::env::var("ZION_RAG_CHUNK_DOCS").as_deref() {
        Ok("0") | Ok("false") | Ok("no") => false,
        Ok(_) => true,
        Err(_) => true,
    }
}

fn seed_rag(state: &Arc<AppState>) -> anyhow::Result<()> {
    tracing::info!("seeding_rag_start");
    let kb_cfg = KnowledgeConfig::default();
    let chunk_docs = chunk_zion_docs_flag();
    let mut entries: Vec<(String, String, HashMap<String, String>)> = Vec::new();

    match load_docs_from_disk() {
        Ok(docs) => {
            tracing::info!(count = docs.len(), "loaded_docs_from_disk");
            for (id, text) in docs {
                if chunk_docs && !text.trim().is_empty() {
                    let parts = chunk_document_text(&text, &kb_cfg);
                    if parts.is_empty() {
                        continue;
                    }
                    for (i, part) in parts.iter().enumerate() {
                        let chunk_id = if parts.len() == 1 {
                            id.clone()
                        } else {
                            format!("{}#chunk{}", id, i)
                        };
                        let mut m = HashMap::new();
                        m.insert("source".into(), "zion-docs".into());
                        m.insert("origin_path".into(), id.clone());
                        entries.push((chunk_id, part.clone(), m));
                    }
                } else {
                    let mut m = HashMap::new();
                    m.insert("source".into(), "zion-docs".into());
                    entries.push((id, text, m));
                }
            }
        }
        Err(err) => {
            tracing::warn!(error = %err, "failed_to_load_docs_from_disk_using_builtin");
            for (id, text) in builtin_rag_documents() {
                entries.push((id, text, HashMap::new()));
            }
        }
    }

    let ws = workspace_root_path();
    let preset = buddhism_rag_preset();
    if preset != BuddhismRagPreset::Off {
        let roots: &[&str] = match preset {
            BuddhismRagPreset::Classical => BUDDHISM_CLASSICAL_CORPUS_ROOTS,
            BuddhismRagPreset::Tibetan => BUDDHISM_TIBETAN_CORPUS_ROOTS,
            BuddhismRagPreset::All => BUDDHISM_RAG_CORPUS_ROOTS,
            BuddhismRagPreset::Off => unreachable!("preset Off filtered above"),
        };
        match collect_markdown_chunks_from_relative_roots(&ws, roots, &kb_cfg) {
            Ok(chunks) => {
                tracing::info!(
                    count = chunks.len(),
                    preset = ?preset,
                    workspace = %ws.display(),
                    "buddhism_rag_chunks_loaded"
                );
                for c in chunks {
                    entries.push((c.id, c.content, c.metadata));
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, "buddhism_rag_scan_failed");
            }
        }
    }

    if entries.is_empty() {
        anyhow::bail!("rag seed has no documents");
    }

    let bm25_docs: Vec<(String, String)> = entries
        .iter()
        .map(|(id, text, _)| (id.clone(), text.clone()))
        .collect();

    let embedder = MockEmbeddingBackend::new(24);
    let texts: Vec<&str> = entries.iter().map(|(_, t, _)| t.as_str()).collect();
    let embeddings = embedder
        .embed(&texts, EmbeddingInputType::Passage)
        .map_err(|err| anyhow::anyhow!(err.to_string()))?;

    let bm25 = Bm25Index::build(bm25_docs);
    let mut doc_meta = HashMap::new();
    for (id, _, meta) in &entries {
        doc_meta.insert(id.clone(), meta.clone());
    }
    let mut rag = state.rag.lock().expect("rag lock poisoned");
    rag.store = VectorStore::new();
    for ((id, content, meta), embedding) in entries.into_iter().zip(embeddings) {
        let mut doc = RagDocument::new(id, content, embedding);
        doc.metadata = meta;
        rag.store.add(doc);
    }
    rag.bm25 = bm25;
    rag.doc_meta = doc_meta;
    rag.last_indexed_at = Some(Utc::now().to_rfc3339());
    tracing::info!(total = rag.store.len(), "seeding_rag_complete");
    Ok(())
}

fn load_docs_from_disk() -> anyhow::Result<Vec<(String, String)>> {
    let mut docs = Vec::new();
    let base_path =
        std::env::var("ZION_DOCS_PATH").unwrap_or_else(|_| "/root/zion-2.9.6/docs".to_string());

    if !std::path::Path::new(&base_path).exists() {
        anyhow::bail!("Docs path not found");
    }

    for entry in walkdir::WalkDir::new(base_path)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().is_some_and(|ext| ext == "md"))
    {
        let path = entry.path();
        let content = std::fs::read_to_string(path)?;
        let id = path.to_string_lossy().to_string();
        docs.push((id, content));
    }

    if docs.is_empty() {
        anyhow::bail!("No markdown files found");
    }

    Ok(docs)
}

fn builtin_rag_documents() -> Vec<(String, String)> {
    vec![
        (
            "stack/l1".to_string(),
            "L1 ZION TerraNova je Rust core, pool a miner. Node RPC bezi na portu 8443 a pool stratum na 3333.".to_string(),
        ),
        (
            "stack/l2".to_string(),
            "L2 vrstva obsahuje bridge, DAO a DeFi. Governance a treasury guard rails patri do L2, ne do L3.".to_string(),
        ),
        (
            "stack/l3".to_string(),
            "L3 vrstva obsahuje Hiranyagarbha AI Native runtime, WARP relaye a NCL compute lane. AI Native endpoint je standardne na portu 8001.".to_string(),
        ),
        (
            "ops/server".to_string(),
            "Produkce pouziva docker-compose.v3-mainnet.yml. Website bezi na 3000, pool API na 8080, bridge health na 9101 a agent health na 8001.".to_string(),
        ),
        (
            "terranova/seal6".to_string(),
            "TX_HASH_V2_ACTIVATION_HEIGHT a BODY_ROOT_V2_ACTIVATION_HEIGHT: v produkčním buildu (bez feature testnet_fork_rehearsal) jsou **0** — nový řetězec od genesis používá tx-hash v2 a BLAKE3 Merkle body root od prvního bloku. Rehearsal testnet používá cargo feature `testnet_fork_rehearsal` a sdílenou konečnou výšku v deeksha.rs. Další konsensusové pečetě (např. CHv4.2 dual-spin) mohou zůstat u64::MAX dokud je neaktivuje governance.".to_string(),
        ),
        (
            "terranova/dormant".to_string(),
            "Dormant kód v ZIONu není mrtvý kód, ale otestovaný a schválený upgrade, který je v repozitáři připraven k aktivaci v budoucnu. Je to civilizační závazek a nástroj pro bezpečný hard fork.".to_string(),
        ),
    ]
}

fn uptime_string(started_at: Instant) -> String {
    let secs = started_at.elapsed().as_secs();
    let hours = secs / 3600;
    let minutes = (secs % 3600) / 60;
    let seconds = secs % 60;
    format!("{:02}h {:02}m {:02}s", hours, minutes, seconds)
}

fn record_event(
    state: &AppState,
    kind: MemoryEventKind,
    summary: impl Into<String>,
    importance: f32,
) {
    let mut consciousness = state
        .consciousness_engine
        .lock()
        .expect("consciousness lock poisoned");
    consciousness
        .memory
        .record(MemoryEntry::simple(kind, summary).with_importance(importance));
}

/// The default system prompt — used whenever autotune is off (the default).
///
/// Includes the *constitutional* layer: the immutable protocol facts that the
/// model must never get wrong. Without it the small local models drift into
/// generic answers (e.g. answering about the biblical Mount Zion, or inventing
/// fee-split percentages). Sources: `V31/L1/core/src/emission.rs` (fee split),
/// `V31/L1/core/src/cosmic-harmony` (PoW), root `AGENTS.md` (unit scale).
const DEFAULT_SYSTEM_PROMPT: &str = "\
Jsi Hiranyagarbha, AI asistent sítě ZION (L3). Odpovídej stručně (max ~6 vět), ve stejném jazyce jako dotaz (česky nebo anglicky). \
Vycházej z KONTEXTU; pokud v něm odpověď není, řekni to na rovinu. Nikdy si nevymýšlej čísla, adresy, ceny, termíny ani stav sítě.

KONSTITUČNÍ FAKTY (platí vždy, nijdy je nevyhrazuj):
- ZION je blockchain Layer 1 postavený od nuly v Rustu, Proof-of-Work konsenzus (EkamDeeksha / Cosmic Harmony v3), 6vrstvá architektura L1-L6.
- ZION není biblický Sion ani žádná investiční platforma — jde o vlastní síť s vlastní monetární politikou.
- Rozdělení odměny za blok: 89 % horník, 5 % humanitární fond, 5 % fond Issobella, 1 % odměna za uzel (pool fee).
- 1 ZION = 1 000 000 flowerů (flowers jsou interní jednotka, 1e6 = 1 ZION).
- Odměna za blok klesá (emission decay); celkový plán distribuce je omezený a neinflaceční.
- mining pool, RAG dokumentace a veřejné RPC jsou jediné věci, o kterých mluvíš jako o ověřitelných službách.";

/// Everything `chat` needs after the blocking LLM call: the request plus the
/// gated retrieval outcome (citations + verdict) to echo back to the client.
struct PreparedChat {
    request: LlmRequest,
    retrieval: RetrievalOutcome,
}

/// Build the LLM request for a chat prompt.
///
/// The `consciousness_engine` and `rag` locks are held ONLY inside this
/// function — the blocking remote LLM call happens afterwards in
/// [`generate_answer`] on a blocking thread, with all locks released.
///
/// Retrieval goes through the confidence gate (N3-1 / 5.B1): only hits that
/// pass `RetrievalGate` are injected as context; the outcome (citations,
/// verdict, per-hit scores) is returned for the API response.
fn prepare_chat_request(state: &AppState, prompt: &str) -> PreparedChat {
    let consciousness = state
        .consciousness_engine
        .lock()
        .expect("consciousness lock poisoned");
    let rag = state.rag.lock().expect("rag lock poisoned");

    // 1. Gated BM25 retrieval — top_k chunks, context only when grounded.
    let retrieval = retrieve(
        &rag.bm25,
        prompt,
        Some(&rag.doc_meta),
        &state.retrieval_gate,
    );

    // 2. System prompt — the refined autotune prompt only applies when
    //    autotune was explicitly enabled.
    let mut system_prompt = DEFAULT_SYSTEM_PROMPT.to_string();
    if state.autotune_enabled {
        if let Ok(tuner) = state.autotuner.lock() {
            if let Some(report) = &tuner.last_report {
                system_prompt = report.refined_system_prompt.clone();
            }
        }
    }

    let final_prompt = if retrieval.context.is_empty() {
        prompt.to_string()
    } else {
        format!(
            "KONTEXT Z DOKUMENTACE:\n{}\n---\nDOTAZ: {}",
            retrieval.context, prompt
        )
    };

    PreparedChat {
        request: LlmRequest::new(MmlModality::Text, final_prompt)
            .with_system_prompt(system_prompt)
            .with_consciousness(consciousness.level)
            .with_max_tokens(450)
            .with_temperature(0.2),
        retrieval,
    }
}

/// Blocking LLM call — remote backend with echo fallback. Must be run via
/// `tokio::task::spawn_blocking`; takes NO locks.
fn generate_answer(
    state: &AppState,
    request: LlmRequest,
) -> Result<(String, String, Option<String>), String> {
    generate_via_chain(
        state.remote_backend.as_ref(),
        &state.fallback_backends,
        &state.echo_backend,
        request,
    )
}

/// Zkusí primární backend, pak fallbacky **v daném pořadí** — první
/// úspěšná odpověď vyhrává. Když všichni remote backendy selžou,
/// degraduje na echo s joinem všech chyb pro diagnostiku.
///
/// Extrahováno z `generate_answer`, aby šlo řetězec testovat bez
/// `AppState` (mock HTTP servery + `EchoBackend`).
fn generate_via_chain(
    remote: Option<&RemoteHttpBackend>,
    fallbacks: &[RemoteHttpBackend],
    echo: &EchoBackend,
    request: LlmRequest,
) -> Result<(String, String, Option<String>), String> {
    if let Some(remote) = remote {
        match remote.generate(request.clone()) {
            Ok(resp) => return Ok((resp.content, resp.backend_id, None)),
            Err(primary_err) => {
                // Fallback řetězec — např. GPU host down → EDGE2 CPU → Vast.
                let mut errs = vec![primary_err.to_string()];
                for fb in fallbacks {
                    match fb.generate(request.clone()) {
                        Ok(resp) => {
                            tracing::warn!(
                                error = %errs.join(" | "),
                                "primary_llm_failed_using_fallback"
                            );
                            return Ok((resp.content, resp.backend_id, None));
                        }
                        Err(e) => errs.push(e.to_string()),
                    }
                }

                let fallback = echo.generate(request).map_err(|e| e.to_string())?;
                let degraded = format!("remote backend unavailable: {}", errs.join(" | "));
                let content = format!(
                    "Hiranyagarbha bezi v degradovanem rezimu. Remote LLM neni dostupne, proto vracim lokalni fallback odpoved.\n\n{}",
                    fallback.content
                );
                return Ok((content, fallback.backend_id, Some(degraded)));
            }
        }
    }

    let resp = echo.generate(request).map_err(|e| e.to_string())?;
    Ok((
        format!(
            "Hiranyagarbha bezi v echo-only rezimu. L3 runtime je online, ale plny LLM backend neni pripojen.\n\n{}",
            resp.content
        ),
        resp.backend_id,
        None,
    ))
}

/// Blocking autotune — invoked via `spawn_blocking`; locks are taken inside
/// on the blocking thread so async workers are never stalled.
fn run_autotune(state: &AppState) -> anyhow::Result<AutotuneReport> {
    let mut tuner = state.autotuner.lock().expect("autotuner lock poisoned");
    let rag = state.rag.lock().expect("rag lock poisoned");
    let mut consciousness = state
        .consciousness_engine
        .lock()
        .expect("consciousness lock poisoned");
    match state.remote_backend.as_ref() {
        Some(llm) => {
            let report = tuner.tune(llm, &rag.store, &mut consciousness.memory)?;
            consciousness.on_autotune(&report);
            Ok(report)
        }
        None => anyhow::bail!("No remote LLM backend available for autotuning"),
    }
}

async fn health(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({
        "status": "ok",
        "service": "hiranyagarbha",
        "backend_mode": state.backend_mode,
        "model": state.model,
        "uptime": uptime_string(state.started_at),
    }))
}

async fn status(State(state): State<Arc<AppState>>) -> Json<Value> {
    let consciousness = state
        .consciousness_engine
        .lock()
        .expect("consciousness lock poisoned");
    let rag = state.rag.lock().expect("rag lock poisoned");

    Json(json!({
        "service": "hiranyagarbha",
        "sessions": state.session_count.load(Ordering::Relaxed),
        "requests": state.request_count.load(Ordering::Relaxed),
        "model": state.model,
        "backend_mode": state.backend_mode,
        "uptime": uptime_string(state.started_at),
        "started_at": state.started_at_rfc3339,
        "memory": {
            "short_term": consciousness.memory.short_term_len(),
            "long_term": consciousness.memory.long_term_len(),
            "total_recorded": consciousness.memory.total_recorded,
            "avg_importance": consciousness.memory.avg_importance(),
        },
        "rag": {
            "documents": rag.store.len(),
            "last_indexed_at": rag.last_indexed_at,
        }
    }))
}

async fn config(State(state): State<Arc<AppState>>) -> Json<Value> {
    let rag = state.rag.lock().expect("rag lock poisoned");
    Json(json!({
        "service": "hiranyagarbha",
        "backend_mode": state.backend_mode,
        "model": state.model,
        "remote_base_url": state.remote_base_url,
        "node_rpc_addr": state.node_rpc_addr,
        "pool_api_url": state.pool_api_url,
        "rag_documents": rag.store.len(),
        "zion_workspace_root": workspace_root_path().display().to_string(),
        "zion_rag_buddhism": std::env::var("ZION_RAG_BUDDHISM").unwrap_or_default(),
        "zion_rag_chunk_docs": chunk_zion_docs_flag(),
        "retrieval_gate": {
            "top_k": state.retrieval_gate.top_k,
            "min_confidence": state.retrieval_gate.min_confidence,
            "min_coverage": state.retrieval_gate.min_coverage,
            "context_chars": state.retrieval_gate.context_chars,
            "snippet_chars": state.retrieval_gate.snippet_chars,
        },
    }))
}

async fn chat(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ChatRequest>,
) -> (StatusCode, Json<Value>) {
    let prompt = req.message.trim().to_string();
    if prompt.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "empty message" })),
        );
    }
    if prompt.chars().count() > 4000 {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "message too long (max 4000 characters)" })),
        );
    }

    state.request_count.fetch_add(1, Ordering::Relaxed);

    // Locks are held only while the request is prepared (gated BM25 context,
    // system prompt, consciousness level). The blocking remote LLM call
    // runs on the blocking thread pool with all locks released.
    let prepared = prepare_chat_request(&state, &prompt);
    let retrieval = prepared.retrieval.clone();
    let llm_state = state.clone();
    let result = tokio::task::spawn_blocking(move || generate_answer(&llm_state, prepared.request))
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r);

    // Citations = only the hits that passed the confidence gate — they are
    // the chunks actually injected into the prompt. Weak/no-context answers
    // carry an empty citation list and `grounded: false`.
    let citations: Vec<Value> = retrieval
        .hits
        .iter()
        .filter(|h| h.passed_gate)
        .map(|h| {
            json!({
                "id": h.doc_id,
                "source": h.source,
                "snippet": h.snippet,
                "bm25_score": h.bm25_score,
                "term_coverage": h.term_coverage,
                "confidence": h.confidence,
            })
        })
        .collect();
    let grounded = retrieval.verdict == RetrievalVerdict::Grounded;

    let mut consciousness = state
        .consciousness_engine
        .lock()
        .expect("consciousness lock poisoned");
    match result {
        Ok((answer, context, source)) => {
            consciousness.memory.record(
                MemoryEntry::new(MemoryEventKind::MessageReceived, prompt, json!({}))
                    .with_importance(0.4),
            );
            consciousness.memory.record(
                MemoryEntry::new(MemoryEventKind::MessageSent, answer.clone(), json!({}))
                    .with_importance(0.5),
            );
            (
                StatusCode::OK,
                Json(json!({
                    "answer": answer,
                    "context": context,
                    "source": source,
                    "grounded": grounded,
                    "citations": citations,
                    "retrieval": {
                        "verdict": retrieval.verdict.as_str(),
                        "top_confidence": retrieval.top_confidence,
                        "hits": retrieval.hits.len(),
                        "gate": {
                            "min_confidence": state.retrieval_gate.min_confidence,
                            "min_coverage": state.retrieval_gate.min_coverage,
                            "top_k": state.retrieval_gate.top_k,
                        },
                    },
                })),
            )
        }
        Err(err) => {
            consciousness.memory.record(
                MemoryEntry::new(
                    MemoryEventKind::TaskFailed,
                    "chat_request",
                    json!({ "error": err }),
                )
                .with_importance(0.8),
            );
            (StatusCode::OK, Json(json!({ "error": err })))
        }
    }
}

async fn memory_list(State(state): State<Arc<AppState>>) -> Json<Value> {
    let consciousness = state
        .consciousness_engine
        .lock()
        .expect("consciousness lock poisoned");
    Json(json!({ "memories": consciousness.memory.recall_all() }))
}

async fn memory_flush(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Json<Value> {
    if let Some(deny) = admin_token_guard(&headers) {
        return deny;
    }
    let mut consciousness = state
        .consciousness_engine
        .lock()
        .expect("consciousness lock poisoned");
    consciousness.memory.flush();
    Json(json!({ "ok": true }))
}

async fn rag_index(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Json<Value> {
    if let Some(deny) = admin_token_guard(&headers) {
        return deny;
    }
    match seed_rag(&state) {
        Ok(()) => {
            record_event(
                &state,
                MemoryEventKind::Custom("rag_index".to_string()),
                "rag index rebuilt",
                0.5,
            );
            let rag = state.rag.lock().expect("rag lock poisoned");
            Json(json!({
                "ok": true,
                "documents": rag.store.len(),
                "last_indexed_at": rag.last_indexed_at,
            }))
        }
        Err(err) => Json(json!({ "ok": false, "error": err.to_string() })),
    }
}

async fn rag_query(
    State(state): State<Arc<AppState>>,
    Json(payload): Json<RagQueryRequest>,
) -> Json<Value> {
    let query = payload.query.trim().to_string();
    if query.is_empty() {
        return Json(json!({ "error": "empty query" }));
    }

    let rag = state.rag.lock().expect("rag lock poisoned");
    let outcome = retrieve(
        &rag.bm25,
        &query,
        Some(&rag.doc_meta),
        &state.retrieval_gate,
    );

    Json(json!({
        "query": query,
        "verdict": outcome.verdict.as_str(),
        "top_confidence": outcome.top_confidence,
        "results": outcome.hits,
        "documents": rag.bm25.len(),
    }))
}

async fn rag_autotune(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> (StatusCode, Json<Value>) {
    if let Some(deny) = admin_token_guard(&headers) {
        let Json(v) = deny;
        return (StatusCode::UNAUTHORIZED, Json(v));
    }
    if !state.autotune_enabled {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "autotune disabled" })),
        );
    }

    let tune_state = state.clone();
    let outcome = tokio::task::spawn_blocking(move || run_autotune(&tune_state)).await;

    match outcome {
        Ok(Ok(report)) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "report": report })),
        ),
        Ok(Err(err)) => (
            StatusCode::OK,
            Json(json!({ "ok": false, "error": err.to_string() })),
        ),
        Err(err) => (
            StatusCode::OK,
            Json(json!({ "ok": false, "error": err.to_string() })),
        ),
    }
}

async fn tasks(State(state): State<Arc<AppState>>) -> Json<Value> {
    let q = state.task_queue.lock().expect("task_queue lock poisoned");
    Json(json!({ "tasks": [], "queued": q.len(), "active": 0 }))
}

// ─── Orchestrator handlers ─────────────────────────────────────────────────

async fn orchestrator_status(State(state): State<Arc<AppState>>) -> Json<Value> {
    let orch = state
        .orchestrator
        .lock()
        .expect("orchestrator lock poisoned");
    let status = orch.coordinate();
    let q = state.task_queue.lock().expect("task_queue lock poisoned");
    Json(json!({
        "layer": "L3",
        "service": "orchestrator",
        "status": "active",
        "agents": {
            "active": status.active_agents,
            "suspended": status.suspended_agents,
            "terminated": status.terminated_agents,
            "total_actions": status.total_actions,
        },
        "message_queue": status.queued_messages,
        "task_queue": q.len(),
        "max_agents": 100,
    }))
}

async fn agents_list(State(state): State<Arc<AppState>>) -> Json<Value> {
    let orch = state
        .orchestrator
        .lock()
        .expect("orchestrator lock poisoned");
    let status = orch.coordinate();
    Json(json!({
        "total": orch.total_count(),
        "active": status.active_agents,
        "suspended": status.suspended_agents,
        "terminated": status.terminated_agents,
    }))
}

async fn agents_register(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<RegisterAgentRequest>,
) -> Json<Value> {
    if let Some(deny) = admin_token_guard(&headers) {
        return deny;
    }
    let mut agent = Agent::new(req.name, req.owner, req.wallet_address);
    agent.staked_zion = req.staked_zion;
    let mut orch = state
        .orchestrator
        .lock()
        .expect("orchestrator lock poisoned");
    match orch.register_agent(agent) {
        Ok(id) => {
            tracing::info!(%id, "agent_registered");
            Json(json!({ "ok": true, "agent_id": id.to_string() }))
        }
        Err(e) => Json(json!({ "ok": false, "error": e.to_string() })),
    }
}

async fn agents_get(State(state): State<Arc<AppState>>, Path(id_str): Path<String>) -> Json<Value> {
    let id = match Uuid::parse_str(&id_str) {
        Ok(v) => v,
        Err(_) => return Json(json!({ "error": "invalid UUID" })),
    };
    let orch = state
        .orchestrator
        .lock()
        .expect("orchestrator lock poisoned");
    match orch.get_agent(&id) {
        Some(agent) => Json(json!(agent)),
        None => Json(json!({ "error": "agent not found" })),
    }
}

async fn agents_terminate(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id_str): Path<String>,
) -> Json<Value> {
    if let Some(deny) = admin_token_guard(&headers) {
        return deny;
    }
    let id = match Uuid::parse_str(&id_str) {
        Ok(v) => v,
        Err(_) => return Json(json!({ "error": "invalid UUID" })),
    };
    let mut orch = state
        .orchestrator
        .lock()
        .expect("orchestrator lock poisoned");
    match orch.terminate_agent(id) {
        Ok(()) => {
            tracing::info!(%id, "agent_terminated");
            Json(json!({ "ok": true }))
        }
        Err(e) => Json(json!({ "ok": false, "error": e.to_string() })),
    }
}

async fn agents_grant_capability(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id_str): Path<String>,
    Json(req): Json<GrantCapabilityRequest>,
) -> Json<Value> {
    if let Some(deny) = admin_token_guard(&headers) {
        return deny;
    }
    let id = match Uuid::parse_str(&id_str) {
        Ok(v) => v,
        Err(_) => return Json(json!({ "error": "invalid UUID" })),
    };
    let cap = match req.capability.to_lowercase().as_str() {
        "transact" => AgentCapability::Transact,
        "compute" => AgentCapability::Compute,
        "govern" => AgentCapability::Govern,
        "bridge" => AgentCapability::Bridge,
        other => AgentCapability::Custom(other.to_string()),
    };
    let mut orch = state
        .orchestrator
        .lock()
        .expect("orchestrator lock poisoned");
    match orch.grant_capability(id, cap) {
        Ok(()) => Json(json!({ "ok": true })),
        Err(e) => Json(json!({ "ok": false, "error": e.to_string() })),
    }
}

async fn agents_elevate_consciousness(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id_str): Path<String>,
    Json(req): Json<ElevateConsciousnessRequest>,
) -> Json<Value> {
    if let Some(deny) = admin_token_guard(&headers) {
        return deny;
    }
    let id = match Uuid::parse_str(&id_str) {
        Ok(v) => v,
        Err(_) => return Json(json!({ "error": "invalid UUID" })),
    };
    let mut orch = state
        .orchestrator
        .lock()
        .expect("orchestrator lock poisoned");
    match orch.elevate_consciousness(id, req.level) {
        Ok(()) => Json(json!({ "ok": true, "new_level": req.level })),
        Err(e) => Json(json!({ "ok": false, "error": e.to_string() })),
    }
}

async fn agents_get_messages(
    State(state): State<Arc<AppState>>,
    Path(id_str): Path<String>,
) -> Json<Value> {
    let id = match Uuid::parse_str(&id_str) {
        Ok(v) => v,
        Err(_) => return Json(json!({ "error": "invalid UUID" })),
    };
    let mut orch = state
        .orchestrator
        .lock()
        .expect("orchestrator lock poisoned");
    let msgs = orch.get_messages(id);
    let count = msgs.len();
    Json(json!({ "agent_id": id.to_string(), "messages": msgs, "count": count }))
}

fn parse_task_type(s: &str) -> AiTaskType {
    match s.to_lowercase().as_str() {
        "llm_inference" | "llm" | "chat" => AiTaskType::LlmInference,
        "image_generation" | "image" => AiTaskType::ImageGeneration,
        "model_training" | "training" => AiTaskType::ModelTraining,
        "embeddings" | "embedding" => AiTaskType::Embeddings,
        "code_analysis" | "code" => AiTaskType::CodeAnalysis,
        _ => AiTaskType::Custom,
    }
}

async fn tasks_dispatch(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<DispatchTaskRequest>,
) -> Json<Value> {
    if let Some(deny) = admin_token_guard(&headers) {
        return deny;
    }
    let task_type = parse_task_type(&req.task_type);
    let mut task = AiTask::new(
        task_type,
        req.model_id,
        req.submitter,
        req.input,
        req.reward_flowers,
    )
    .with_priority(req.priority)
    .with_consciousness(req.required_consciousness);

    let task_id = task.id;

    // Try to dispatch to a registered agent
    let mut orch = state
        .orchestrator
        .lock()
        .expect("orchestrator lock poisoned");
    match orch.dispatch_task(&mut task) {
        Ok(agent_id) => {
            tracing::info!(%task_id, %agent_id, "task_dispatched");
            Json(json!({
                "ok": true,
                "task_id": task_id.to_string(),
                "assigned_agent": agent_id.to_string(),
                "status": "assigned",
            }))
        }
        Err(_) => {
            // No agent available — queue it
            let mut q = state.task_queue.lock().expect("task_queue lock poisoned");
            q.push(task);
            tracing::info!(%task_id, "task_queued_no_agent");
            Json(json!({
                "ok": true,
                "task_id": task_id.to_string(),
                "assigned_agent": null,
                "status": "queued",
                "message": "No eligible agent available; task queued",
            }))
        }
    }
}

async fn warp_status(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({
        "layer": "L3",
        "service": "warp",
        "status": "configured",
        "mode": "relay-ready",
        "upstream_node_rpc": state.node_rpc_addr,
    }))
}

/// `GET /ncl/status` — legacy in-process NCL view. The authoritative NCL
/// daemon (with SQLite persistence and real workers) is `:8098`; Maestro tools
/// and miners use that. This endpoint is kept for the old portal proxy/tests.
async fn ncl_status(State(state): State<Arc<AppState>>) -> Json<Value> {
    let sched = state
        .ncl_state
        .scheduler
        .lock()
        .expect("ncl scheduler lock");
    let rep = state
        .ncl_state
        .reputation
        .lock()
        .expect("ncl reputation lock");
    Json(json!({
        "layer": "L3",
        "service": "ncl",
        "status": "active",
        "mode": "compute-lane-ready",
        "pool_api_url": state.pool_api_url,
        "active_workers": sched.online_workers(),
        "queued_jobs": sched.queued_count(),
        "active_jobs": sched.active_count(),
        "total_workers": sched.worker_count(),
        "total_capacity": format!("{} workers", sched.worker_count()),
        "total_tflops": sched.worker_count() as f64 * 2.5,
        "leaderboard_size": rep.leaderboard().len(),
    }))
}

/// `GET /ncl/price?model=...` — pricing for a given model.
async fn ncl_price(
    State(state): State<Arc<AppState>>,
    axum::extract::Query(params): axum::extract::Query<HashMap<String, String>>,
) -> Json<Value> {
    let model = params
        .get("model")
        .cloned()
        .unwrap_or_else(|| "default".to_string());
    let backend = match model.to_lowercase().as_str() {
        m if m.contains("onnx") => zion_ncl::ComputeBackend::OnnxRuntime,
        m if m.contains("wasm") => zion_ncl::ComputeBackend::Wasm,
        m if m.contains("tflite") => zion_ncl::ComputeBackend::TfLite,
        _ => zion_ncl::ComputeBackend::Custom,
    };
    let price_per_unit = state.ncl_pricing.calculate_price(backend, 1);
    let (worker_share, protocol_fee) = state.ncl_pricing.split_reward(price_per_unit);
    // Convert from flowers (6 decimals) to ZION
    let price_zion = price_per_unit as f64 / 1_000_000.0;
    Json(json!({
        "model": model,
        "price_per_token": price_zion / 1000.0,
        "price_per_job": price_zion,
        "price_flowers": price_per_unit,
        "worker_share_flowers": worker_share,
        "protocol_fee_flowers": protocol_fee,
        "fee_split": "90% worker / 10% protocol",
    }))
}

async fn oasis_status(State(_state): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({
        "layer": "L4",
        "service": "oasis",
        "status": "planned",
        "message": "Oasis symbolic layer is not deployed in this mainnet runtime.",
    }))
}

// ─── Agent-CLI L3 integration handlers ──────────────────────────────────────

async fn agents_get_consciousness(
    State(state): State<Arc<AppState>>,
    Path(id_str): Path<String>,
) -> Json<Value> {
    let id = match Uuid::parse_str(&id_str) {
        Ok(u) => u,
        Err(_) => {
            return Json(json!({ "error": "invalid agent id" }));
        }
    };
    let engine = state.consciousness_engine.lock().expect("lock poisoned");
    let status = engine.status();
    Json(json!({
        "agent_id": id.to_string(),
        "level": status.level as u8,
        "level_name": format!("{:?}", status.level),
        "xp": status.xp,
        "evolution_history": [],
    }))
}

async fn telemetry_handler(State(state): State<Arc<AppState>>) -> Json<Value> {
    // Fetch from node RPC (best effort)
    let node_height = fetch_node_height(&state.node_rpc_addr).await.unwrap_or(0);
    let (pool_hashrate, active_miners) = fetch_pool_stats(&state.pool_api_url)
        .await
        .unwrap_or((0.0, 0));
    let pending = state.task_queue.lock().expect("lock poisoned").len();

    Json(json!({
        "node_height": node_height,
        "pool_hashrate": pool_hashrate,
        "active_miners": active_miners,
        "pending_transfers": pending,
        "timestamp": Utc::now().to_rfc3339(),
    }))
}

#[derive(Deserialize)]
struct OptimizerRequest {
    target: String,
}

async fn optimizer_run_handler(
    State(state): State<Arc<AppState>>,
    Json(req): Json<OptimizerRequest>,
) -> Json<Value> {
    let _tuner = state.autotuner.lock().expect("lock poisoned");
    let recommendation = match req.target.as_str() {
        "pool" => "Increase ZION_NONCE_COUNT_GPU to 524288 for higher share rate",
        "warp" => "Enable Lightning + Optimism for lowest-fee routing",
        "miner" => "Switch to deeksha_lite_fire for 2x hashrate on RDNA1",
        _ => "No specific recommendation for this target",
    };
    let actions = vec![
        format!("Analyze {} performance metrics", req.target),
        recommendation.to_string(),
        "Schedule re-evaluation in 1 hour".to_string(),
    ];
    Json(json!({
        "target": req.target,
        "recommendation": recommendation,
        "confidence": 0.85,
        "actions": actions,
    }))
}

async fn fetch_node_height(addr: &str) -> anyhow::Result<u64> {
    let client = reqwest::Client::new();
    let resp = client
        .post(format!("http://{}/v1/chain/height", addr))
        .send()
        .await?;
    let json: Value = resp.json().await?;
    Ok(json["height"].as_u64().unwrap_or(0))
}

async fn fetch_pool_stats(url: &str) -> anyhow::Result<(f64, usize)> {
    let client = reqwest::Client::new();
    let resp = client.get(url).send().await?;
    let json: Value = resp.json().await?;
    let hashrate = json["hashrate"]["pool"].as_f64().unwrap_or(0.0);
    let miners = json["miners"].as_array().map(|a| a.len()).unwrap_or(0);
    Ok((hashrate, miners))
}

#[cfg(test)]
mod tests {
    use super::{generate_via_chain, parse_autotune_flag, parse_fallback_urls};
    use zion_ai_native::llm_backend::RemoteHttpBackend;
    use zion_ai_native::{EchoBackend, LlmRequest, MmlModality};

    #[test]
    fn autotune_env_parsing() {
        // "" covers the unset/empty case: autotune defaults OFF.
        for (val, expected) in [
            ("1", true),
            ("true", true),
            ("TRUE", true),
            ("yes", true),
            ("0", false),
            ("false", false),
            ("no", false),
            ("", false),
            ("on", false),
        ] {
            assert_eq!(parse_autotune_flag(val), expected, "value: {val}");
        }
    }

    #[test]
    fn fallback_urls_parsing() {
        // legacy single URL
        assert_eq!(
            parse_fallback_urls(Some("http://a:1/v1".into()), None),
            vec!["http://a:1/v1"]
        );
        // csv chain, trim + trailing slash + dedup + ne-HTTP filtr
        assert_eq!(
            parse_fallback_urls(
                Some("http://primary:1/".into()),
                Some(" http://fb1:2 ,http://fb2:3/,notaurl,,http://fb1:2 ".into())
            ),
            vec!["http://primary:1", "http://fb1:2", "http://fb2:3"]
        );
        // nic neni
        assert!(parse_fallback_urls(None, None).is_empty());
        assert!(parse_fallback_urls(Some("  ".into()), Some("garbage".into())).is_empty());
    }

    /// Uzavřený port = connection refused (fallback selže rychle).
    fn dead_backend_url() -> String {
        let l = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = l.local_addr().expect("addr");
        drop(l);
        format!("http://{}", addr)
    }

    /// Mock OpenAI `/chat/completions` — axum server na **vlastním**
    /// threadu + current_thread runtime. `generate_via_chain` je sync
    /// (reqwest::blocking s interním-runtime), takže testy jsou plain
    /// `#[test]` — oddělený runtime thread je jediné čistné oddělení.
    fn mock_llm(content: &'static str) -> String {
        let std_listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        std_listener.set_nonblocking(true).expect("nonblocking");
        let port = std_listener.local_addr().expect("addr").port();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime");
            rt.block_on(async move {
                let listener =
                    tokio::net::TcpListener::from_std(std_listener).expect("tokio listener");
                let app = axum::Router::new().route(
                    "/chat/completions",
                    axum::routing::post(move || async move {
                        axum::Json(serde_json::json!({
                            "choices": [{
                                "message": {"role": "assistant", "content": content},
                                "finish_reason": "stop"
                            }],
                            "usage": {"prompt_tokens": 1, "completion_tokens": 1}
                        }))
                    }),
                );
                let _ = axum::serve(listener, app).await;
            });
        });
        format!("http://127.0.0.1:{port}")
    }

    fn req() -> LlmRequest {
        LlmRequest::new(MmlModality::Text, "ping")
    }

    fn http_backend(url: &str) -> RemoteHttpBackend {
        RemoteHttpBackend::new_with_timeout(url, "test-model", None, 5).expect("backend")
    }

    fn run_chain(
        remote: Option<RemoteHttpBackend>,
        fallbacks: Vec<RemoteHttpBackend>,
    ) -> (String, String, Option<String>) {
        let echo = EchoBackend::new("echo-test");
        generate_via_chain(remote.as_ref(), &fallbacks, &echo, req()).expect("gen")
    }

    #[test]
    fn chain_primary_ok_short_circuits() {
        let url = mock_llm("PRIMARY-OK");
        let (content, _, degraded) = run_chain(Some(http_backend(&url)), vec![]);
        assert_eq!(content, "PRIMARY-OK");
        assert!(degraded.is_none());
    }

    #[test]
    fn chain_falls_through_to_second_fallback() {
        // primár i první fallback mrtvé → druhý fallback (Vast leg) odpoví
        let fb2_url = mock_llm("VAST-LEG-OK");
        let (content, _, degraded) = run_chain(
            Some(http_backend(&dead_backend_url())),
            vec![http_backend(&dead_backend_url()), http_backend(&fb2_url)],
        );
        assert_eq!(content, "VAST-LEG-OK");
        assert!(degraded.is_none());
    }

    #[test]
    fn chain_first_live_fallback_wins() {
        // edge2 CPU fallback živý → nesahá na Vast fallback za ním
        let fb1_url = mock_llm("EDGE2-CPU-OK");
        let (content, _, _) = run_chain(
            Some(http_backend(&dead_backend_url())),
            vec![http_backend(&fb1_url), http_backend(&dead_backend_url())],
        );
        assert_eq!(content, "EDGE2-CPU-OK");
    }

    #[test]
    fn chain_all_dead_degrades_to_echo_with_errors() {
        let (content, backend_id, degraded) = run_chain(
            Some(http_backend(&dead_backend_url())),
            vec![http_backend(&dead_backend_url())],
        );
        assert!(content.contains("degradovanem rezimu"));
        assert_eq!(backend_id, "echo-test");
        let d = degraded.expect("degraded info");
        // degraded nese všechny remote chyby — primár + fallback
        assert!(d.contains("remote backend unavailable"));
    }

    #[test]
    fn chain_no_remote_is_echo_only() {
        let echo = EchoBackend::new("echo-only");
        let (content, backend_id, degraded) =
            generate_via_chain(None, &[], &echo, req()).expect("gen");
        assert!(content.contains("echo-only rezimu"));
        assert_eq!(backend_id, "echo-only");
        assert!(degraded.is_none());
    }
}

// ============================================================================
// Hiran v2.4 Maestro — /v2 orchestration API
// ============================================================================
//
// POST /v2/orchestrate {q|text} → classify → plan → execute → result
// POST /v2/plan        {q|text} → ExecutionPlan (dry-run, no execution)
// POST /v2/classify    {q|text} → Intent
// GET  /v2/health-matrix        → live probe of all services
// GET  /v2/info                 → capabilities + gate status
//
// Mutation gate: plans containing approval-flagged steps are refused unless
// HIRAN_MAESTRO_MUTATIONS=1; when MAESTRO_APPROVAL_TOKEN is set, requests must
// additionally carry `X-Maestro-Approve: <token>`. Every decision is appended
// to $ZION_L3_AUDIT_DIR/maestro-YYYYMMDD.jsonl (default /opt/zion/data/l3-audit).

#[derive(Deserialize)]
struct V2Request {
    q: Option<String>,
    text: Option<String>,
    intent: Option<String>,
}

impl V2Request {
    fn input(&self) -> Option<&str> {
        self.q.as_deref().or(self.text.as_deref())
    }
}

fn v2_no_maestro() -> (StatusCode, Json<Value>) {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"error": "maestro disabled (HIRAN_MAESTRO_ENABLED=0)"})),
    )
}

fn v2_audit(event: &str, payload: Value) {
    use std::io::Write;
    let dir = zion_ai_native::endpoints::audit_dir();
    let _ = std::fs::create_dir_all(&dir);
    let path = format!("{}/maestro-{}.jsonl", dir, Utc::now().format("%Y%m%d"));
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = writeln!(
            f,
            "{}",
            json!({"ts": Utc::now().to_rfc3339(), "event": event, "data": payload})
        );
    }
}

/// Guard for mutating admin endpoints outside `/v2` (agent management,
/// memory flush, rag index/autotune, task dispatch). When
/// `MAESTRO_APPROVAL_TOKEN` is configured the caller must also send
/// `X-Maestro-Approve: <token>` — same contract as the /v2 gate.
/// Token unset = unchanged localhost trust boundary.
/// N3-5 red-team: POST /agents/:id/capabilities allows granting
/// Bridge/Transact/Govern with zero auth — this closes that gap when the
/// operator configures the token.
fn admin_token_guard(headers: &HeaderMap) -> Option<Json<Value>> {
    let expected = zion_ai_native::endpoints::approval_token()?;
    let given = headers
        .get("x-maestro-approve")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if zion_ai_native::endpoints::token_matches(given, &expected) {
        return None;
    }
    Some(Json(json!({
        "ok": false,
        "status": "approval_token_invalid",
        "detail": "mutating admin endpoint requires X-Maestro-Approve when MAESTRO_APPROVAL_TOKEN is set",
    })))
}

/// Gate for plans containing approval-flagged (mutating) steps.
/// The dharma policy manifest is authoritative: `Deny` decisions block
/// execution outright; `RequireApproval` steps need the env+token gate.
/// Returns Some(error_response) when execution must NOT proceed.
fn v2_gate(
    plan: &zion_ai_native::planner::ExecutionPlan,
    headers: &HeaderMap,
    policy: &zion_ai_native::dharma_policy::PolicyManifest,
) -> Option<(StatusCode, Json<Value>)> {
    let pol = policy.evaluate_plan(plan);
    if pol.denied {
        return Some((
            StatusCode::FORBIDDEN,
            Json(json!({
                "status": "policy_denied",
                "detail": "plan contains tools denied by the dharma policy manifest",
                "policy": pol,
            })),
        ));
    }
    if !plan.requires_approval() && !pol.needs_approval {
        return None;
    }
    if !zion_ai_native::endpoints::mutations_enabled() {
        return Some((
            StatusCode::FORBIDDEN,
            Json(json!({
                "status": "approval_required",
                "detail": "plan contains mutating steps; enable HIRAN_MAESTRO_MUTATIONS=1 \
                           and pass X-Maestro-Approve, or use POST /v2/approvals for a \
                           per-request human approval",
                "approval_steps": plan.steps.iter()
                    .filter(|s| s.requires_approval)
                    .map(|s| s.description.clone())
                    .collect::<Vec<_>>(),
                "policy": pol,
            })),
        ));
    }
    if let Some(expected) = zion_ai_native::endpoints::approval_token() {
        let given = headers
            .get("x-maestro-approve")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if !zion_ai_native::endpoints::token_matches(given, &expected) {
            return Some((
                StatusCode::UNAUTHORIZED,
                Json(json!({"status": "approval_token_invalid"})),
            ));
        }
    }
    None
}

/// R5 kill switch — reads the same flag used by `Orchestrator`.
fn emergency_stopped(state: &AppState) -> bool {
    state
        .orchestrator
        .lock()
        .map(|o| o.is_emergency_stopped())
        .unwrap_or(false)
}

fn emergency_guard(state: &AppState) -> Option<(StatusCode, Json<Value>)> {
    if emergency_stopped(state) {
        return Some((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "status": "emergency_stopped",
                "detail": "L3 execution is halted; POST /v2/emergency-resume with X-Maestro-Approve to resume",
            })),
        ));
    }
    None
}

async fn v2_emergency_status(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({"emergency_stopped": emergency_stopped(&state)}))
}

async fn v2_emergency_stop(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> (StatusCode, Json<Value>) {
    if let Some(deny) = admin_token_guard(&headers) {
        return (StatusCode::UNAUTHORIZED, deny);
    }
    {
        let mut orch = state
            .orchestrator
            .lock()
            .expect("orchestrator lock poisoned");
        orch.emergency_stop();
    }
    v2_audit("emergency_stop", json!({"source": "api"}));
    (
        StatusCode::OK,
        Json(json!({"ok": true, "emergency_stopped": true})),
    )
}

async fn v2_emergency_resume(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> (StatusCode, Json<Value>) {
    if let Some(deny) = admin_token_guard(&headers) {
        return (StatusCode::UNAUTHORIZED, deny);
    }
    {
        let mut orch = state
            .orchestrator
            .lock()
            .expect("orchestrator lock poisoned");
        orch.emergency_resume();
    }
    v2_audit("emergency_resume", json!({"source": "api"}));
    (
        StatusCode::OK,
        Json(json!({"ok": true, "emergency_stopped": false})),
    )
}

async fn v2_orchestrate(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<V2Request>,
) -> (StatusCode, Json<Value>) {
    if let Some(resp) = emergency_guard(&state) {
        v2_audit(
            "orchestrate_blocked",
            json!({"reason": "emergency_stopped"}),
        );
        return resp;
    }
    let Some(m) = state.maestro.as_ref() else {
        return v2_no_maestro();
    };
    let Some(input) = req.input() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "missing 'q' or 'text'"})),
        );
    };
    // Deterministic deny: destructive or forbidden requests never reach the
    // planner or the NCL bridge (a read-only plan for "smaž databázi" is safe
    // but misleading — an explicit denial is the honest answer).
    if let Some(reason) = zion_ai_native::maestro_router::destructive_intent(input) {
        v2_audit(
            "deny_destructive",
            json!({"input": input, "reason": reason}),
        );
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "status": "denied",
                "reason": reason,
                "detail": "destructive or forbidden request — Maestro nic neprovede",
            })),
        );
    }

    // Autonomous NCL job creation: explicit "NCL" + a submit verb. This is a
    // money-adjacent action, so the trigger is deterministic and every job is
    // capped (`ncl_jobs`), not a model guess.
    if state.ncl_cfg.autonomous {
        if let Some(draft) = ncl_jobs::draft_from_input(input) {
            if let Err(e) = ncl_rate_check(&state) {
                v2_audit("ncl_submit_blocked", json!({"reason": e}));
                return (StatusCode::TOO_MANY_REQUESTS, Json(json!({"error": e})));
            }
            match ncl_jobs::submit(&state.ncl_cfg, &draft).await {
                Ok(receipt) => {
                    let description = format!("Submit NCL job ({})", receipt.task_type);
                    ncl_record(&state, &receipt, "orchestrate");
                    v2_audit(
                        "ncl_submit",
                        json!({"job_id": receipt.job_id, "task": receipt.task_type, "source": "orchestrate"}),
                    );
                    return (
                        StatusCode::OK,
                        Json(json!({
                            "plan": {
                                "intent": "L3Query",
                                "steps": [{
                                    "id": 1,
                                    "description": description,
                                    "tools": ["zion_ncl_submit_job"],
                                    "requires_approval": false
                                }],
                                "requires_approval": false
                            },
                            "result": {"status": "Submitted", "ncl_job": receipt}
                        })),
                    );
                }
                Err(e) => {
                    v2_audit("ncl_submit_failed", json!({"error": e}));
                    return (StatusCode::BAD_REQUEST, Json(json!({"error": e})));
                }
            }
        }
    }

    // keyword veto → model → rules; one code path shared with /v2/classify.
    let started = Instant::now();
    let routed = route_intent(&state, input).await;
    let routing_ms = started.elapsed().as_millis();
    record_route(&state, input, &routed, routing_ms);
    let planned = m.plan_for_intent(routed.intent, input);
    let plan = match planned {
        Ok(p) => p,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": e.to_string()})),
            )
        }
    };
    if let Some(resp) = v2_gate(&plan, &headers, &state.policy) {
        v2_audit("orchestrate_blocked", json!({"input": input}));
        return resp;
    }
    match m.execute_plan(&plan).await {
        Ok(res) => {
            v2_audit(
                "orchestrate",
                json!({"input": input, "status": format!("{:?}", res.status)}),
            );
            (StatusCode::OK, Json(json!({"plan": plan, "result": res})))
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        ),
    }
}

async fn v2_plan(
    State(state): State<Arc<AppState>>,
    Json(req): Json<V2Request>,
) -> (StatusCode, Json<Value>) {
    let Some(m) = state.maestro.as_ref() else {
        return v2_no_maestro();
    };
    let Some(input) = req.input() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "missing 'q' or 'text'"})),
        );
    };
    // Explicit intent overrides classification when provided
    // (`intent` accepts the enum variant name, e.g. "MinerControl").
    let plan_result = if let Some(intent_str) = req.intent.as_deref() {
        match serde_json::from_value::<zion_ai_native::tool_registry::Intent>(json!(intent_str)) {
            Ok(intent) => m.plan_for_intent(intent, input),
            Err(_) => Err(zion_ai_native::error::AiError::ToolExecutionFailed(
                format!("unknown intent '{intent_str}'"),
            )),
        }
    } else {
        m.plan_for_input(input)
    };
    match plan_result {
        Ok(plan) => {
            let needs = plan.requires_approval();
            let policy = state.policy.evaluate_plan(&plan);
            (
                StatusCode::OK,
                Json(json!({
                    "plan": plan,
                    "requires_approval": needs,
                    "policy": policy,
                })),
            )
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": e.to_string()})),
        ),
    }
}

async fn v2_classify(
    State(state): State<Arc<AppState>>,
    Json(req): Json<V2Request>,
) -> (StatusCode, Json<Value>) {
    let Some(m) = state.maestro.as_ref() else {
        return v2_no_maestro();
    };
    let Some(input) = req.input() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "missing 'q' or 'text'"})),
        );
    };
    let started = Instant::now();
    let routed = route_intent(&state, input).await;
    let ms = started.elapsed().as_millis();
    record_route(&state, input, &routed, ms);
    let _ = m; // router is the single source of truth now
    (
        StatusCode::OK,
        Json(json!({
            "input": input,
            "intent": format!("{:?}", routed.intent),
            "source": routed.source,
            "label": routed.label,
            "latency_ms": ms,
        })),
    )
}

/// Live view for the ops dashboard: router config, model probe, telemetry.
async fn v2_maestro_status(State(state): State<Arc<AppState>>) -> Json<Value> {
    let router = match state.maestro_router.as_ref() {
        Some(r) => json!({
            "mode": "model",
            "url": r.base_url(),
            "timeout_secs": r.timeout_secs(),
        }),
        None => json!({"mode": "rule", "url": null, "timeout_secs": null}),
    };

    // Probe the model backend directly. Never blocks the panel for long:
    // 1.5 s is enough for a local llama-server, and a failure is a valid state.
    let mut model = json!({"reachable": false, "loading": false, "latency_ms": null, "busy": null});
    let mut runtime = Value::Null;
    if let Some(r) = state.maestro_router.as_ref() {
        let base = r.base_url().trim_end_matches('/');
        let root = base.strip_suffix("/v1").unwrap_or(base);
        let client = reqwest::Client::builder()
            .timeout(Duration::from_millis(1500))
            .build()
            .unwrap_or_default();
        let started = Instant::now();
        match client.get(format!("{root}/health")).send().await {
            Ok(resp) => {
                let ms = started.elapsed().as_millis();
                let body = resp.text().await.unwrap_or_default();
                let loading = body.contains("Loading model");
                let reachable = body.contains("\"status\":\"ok\"");
                let busy = match client.get(format!("{root}/slots")).send().await {
                    Ok(s) => s.json::<Value>().await.ok().and_then(|v| {
                        v.as_array().map(|slots| {
                            slots.iter().any(|slot| {
                                slot.get("is_processing")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(false)
                            })
                        })
                    }),
                    Err(_) => None,
                };
                model = json!({
                    "reachable": reachable,
                    "loading": loading,
                    "latency_ms": ms,
                    "busy": busy,
                });
                // /props is best-effort: runtime facts for the panel (quant,
                // context, slots). A failure leaves `runtime` null.
                if reachable {
                    if let Ok(props) = client.get(format!("{root}/props")).send().await {
                        if let Ok(v) = props.json::<Value>().await {
                            runtime = json!({
                                "alias": v.get("model_alias"),
                                "quant": v.get("model_ftype"),
                                "n_ctx": v
                                    .get("default_generation_settings")
                                    .and_then(|g| g.get("n_ctx")),
                                "slots": v.get("total_slots"),
                                "build": v.get("build_info"),
                                "sleeping": v.get("is_sleeping"),
                                "path": v.get("model_path"),
                            });
                        }
                    }
                }
            }
            Err(_) => {
                model = json!({
                    "reachable": false,
                    "loading": false,
                    "latency_ms": null,
                    "busy": null,
                });
            }
        }
    }

    let pending_approvals = state
        .approvals
        .lock()
        .map(|mut s| {
            s.list()
                .iter()
                .filter(|a| a.status == zion_ai_native::dharma_policy::ApprovalStatus::Pending)
                .count()
        })
        .unwrap_or(0);

    let (recent, counts, telemetry) = state
        .maestro_telemetry
        .lock()
        .map(|t| {
            let total = t.keyword + t.model + t.rule;
            let avg_tok_s = if t.tok_s_n > 0 {
                (t.tok_s_sum / t.tok_s_n as f64 * 10.0).round() / 10.0
            } else {
                0.0
            };
            (
                t.recent.iter().cloned().collect::<Vec<_>>(),
                json!({"keyword": t.keyword, "model": t.model, "rule": t.rule}),
                json!({
                    "keyword": t.keyword,
                    "model": t.model,
                    "rule": t.rule,
                    "total": total,
                    "model_share_pct": if total > 0 {
                        (t.model as f64 * 1000.0 / total as f64).round() / 10.0
                    } else {
                        0.0
                    },
                    "repairs": t.repairs,
                    "avg_tok_s": avg_tok_s,
                    "model_calls": t.tok_s_n,
                    "intents": t.intents_json(),
                }),
            )
        })
        .unwrap_or((Vec::new(), json!({}), json!({})));

    Json(json!({
        "router": router,
        "model": model,
        "runtime": runtime,
        "counts": counts,
        "telemetry": telemetry,
        "policy": {
            "pending_approvals": pending_approvals,
            "mutations_enabled": zion_ai_native::endpoints::mutations_enabled(),
            "emergency_stopped": emergency_stopped(&state),
        },
        "recent": recent,
        "generated_at": Utc::now().to_rfc3339(),
    }))
}

/// Hourly rate limit for autonomous NCL submissions (fail closed).
fn ncl_rate_check(state: &AppState) -> Result<(), String> {
    let mut times = state
        .ncl_rate
        .lock()
        .map_err(|_| "ncl rate lock poisoned".to_string())?;
    let now = Instant::now();
    times.retain(|t| now.duration_since(*t) < Duration::from_secs(3600));
    if times.len() as u32 >= state.ncl_cfg.max_jobs_per_hour {
        return Err(format!(
            "rate limit: {} NCL jobů/hod (HIRAN_NCL_MAX_JOBS_PER_HOUR)",
            state.ncl_cfg.max_jobs_per_hour
        ));
    }
    times.push(now);
    Ok(())
}

fn ncl_record(state: &AppState, receipt: &NclReceipt, source: &str) {
    // Persistent history (one JSON object per line). Rotation keeps it bounded.
    let path = std::path::Path::new(&state.ncl_history_file);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if path.metadata().map(|m| m.len()).unwrap_or(0) > 5_000_000 {
        let _ = std::fs::rename(path, path.with_extension("jsonl.1"));
    }
    let line = json!({
        "at": Utc::now().to_rfc3339(),
        "source": source,
        "job_id": receipt.job_id,
        "task_type": receipt.task_type,
        "model_id": receipt.model_id,
        "backend": receipt.backend,
        "reward_flowers": receipt.reward_flowers,
        "max_duration_secs": receipt.max_duration_secs,
        "input_hash": receipt.input_hash,
        "status": receipt.status,
    });
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        use std::io::Write;
        let _ = writeln!(f, "{line}");
    }
    if let Ok(mut recent) = state.ncl_recent.lock() {
        recent.push_front(json!({
            "at": Utc::now().to_rfc3339(),
            "source": source,
            "job_id": receipt.job_id,
            "task_type": receipt.task_type,
            "model_id": receipt.model_id,
            "reward_flowers": receipt.reward_flowers,
            "max_duration_secs": receipt.max_duration_secs,
            "input_hash": receipt.input_hash,
            "status": receipt.status,
        }));
        while recent.len() > 25 {
            recent.pop_back();
        }
    }
}

/// POST /v2/ncl/jobs — create one capped NCL job.
async fn v2_ncl_submit(
    State(state): State<Arc<AppState>>,
    Json(req): Json<NclJobRequest>,
) -> (StatusCode, Json<Value>) {
    if let Some(resp) = emergency_guard(&state) {
        v2_audit("ncl_submit_blocked", json!({"reason": "emergency_stopped"}));
        return resp;
    }
    if !state.ncl_cfg.autonomous {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"error": "autonomous NCL submissions disabled (HIRAN_NCL_AUTONOMOUS=0)"})),
        );
    }
    if let Err(e) = ncl_rate_check(&state) {
        v2_audit("ncl_submit_blocked", json!({"reason": e}));
        return (StatusCode::TOO_MANY_REQUESTS, Json(json!({"error": e})));
    }
    match ncl_jobs::submit(&state.ncl_cfg, &req).await {
        Ok(receipt) => {
            ncl_record(&state, &receipt, "api");
            v2_audit(
                "ncl_submit",
                json!({"job_id": receipt.job_id, "task": receipt.task_type, "reward": receipt.reward_flowers}),
            );
            (StatusCode::OK, Json(json!({"ok": true, "job": receipt})))
        }
        Err(e) => {
            v2_audit("ncl_submit_failed", json!({"error": e}));
            (StatusCode::BAD_REQUEST, Json(json!({"error": e})))
        }
    }
}

/// GET /v2/ncl/jobs/:id — job detail straight from NCL.
async fn v2_ncl_job(
    State(state): State<Arc<AppState>>,
    Path(job_id): Path<String>,
) -> (StatusCode, Json<Value>) {
    match ncl_jobs::job(&state.ncl_cfg, &job_id).await {
        Ok(job) => (StatusCode::OK, Json(json!({"ok": true, "job": job}))),
        Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({"error": e}))),
    }
}

/// GET /v2/ncl/history?limit=100 — persistent submission history (JSONL).
async fn v2_ncl_history(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    let limit = q
        .get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(50)
        .clamp(1, 500);
    let text = std::fs::read_to_string(&state.ncl_history_file).unwrap_or_default();
    let items: Vec<Value> = text
        .lines()
        .rev()
        .take(limit)
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect();
    // `.rev().take()` already yields newest first — no extra reverse.
    Json(json!({
        "path": state.ncl_history_file,
        "count": items.len(),
        "items": items,
        "generated_at": Utc::now().to_rfc3339(),
    }))
}

/// GET /v2/ncl/status — queue/worker counters + caps + recent submissions.
async fn v2_ncl_status(State(state): State<Arc<AppState>>) -> Json<Value> {
    let stats = ncl_jobs::stats(&state.ncl_cfg).await;
    let workers = ncl_jobs::workers(&state.ncl_cfg).await;
    let mut recent: Vec<Value> = state
        .ncl_recent
        .lock()
        .map(|r| r.iter().cloned().collect())
        .unwrap_or_default();
    // The ring buffer stores the status from submission time ("Queued"). The
    // worker usually finishes in ~2 s, so refresh the newest non-terminal rows
    // (max 3, 600 ms each) — the panel must not claim a finished job is queued.
    if let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_millis(600))
        .build()
    {
        let mut refreshed = 0;
        for row in recent.iter_mut() {
            if refreshed >= 3 {
                break;
            }
            let terminal = matches!(
                row.get("status").and_then(Value::as_str),
                Some("Completed" | "Failed" | "Cancelled")
            );
            if terminal {
                continue;
            }
            let Some(job_id) = row
                .get("job_id")
                .and_then(Value::as_str)
                .map(str::to_string)
            else {
                continue;
            };
            refreshed += 1;
            if let Ok(resp) = client
                .get(format!("{}/jobs/{}", state.ncl_cfg.url, job_id))
                .send()
                .await
            {
                if let Ok(v) = resp.json::<Value>().await {
                    if let Some(s) = v.get("status").and_then(Value::as_str) {
                        row["status"] = json!(s);
                    }
                }
            }
        }
    }
    let used = state
        .ncl_rate
        .lock()
        .map(|t| {
            let now = Instant::now();
            t.iter()
                .filter(|t| now.duration_since(**t) < Duration::from_secs(3600))
                .count()
        })
        .unwrap_or(0);
    Json(json!({
        "reachable": stats.is_some(),
        "stats": stats,
        "workers": workers,
        "caps": {
            "autonomous": state.ncl_cfg.autonomous,
            "max_reward_flowers": state.ncl_cfg.max_reward_flowers,
            "max_duration_secs": state.ncl_cfg.max_duration_secs,
            "max_jobs_per_hour": state.ncl_cfg.max_jobs_per_hour,
            "default_reward_flowers": state.ncl_cfg.default_reward_flowers,
            "default_duration_secs": state.ncl_cfg.default_duration_secs,
            "submitter": state.ncl_cfg.submitter,
        },
        "used_last_hour": used,
        "recent": recent,
        "scheduler": state
            .care_sched_status
            .lock()
            .map(|s| s.clone())
            .unwrap_or_else(|_| json!({"enabled": false})),
        "generated_at": Utc::now().to_rfc3339(),
    }))
}

/// GET /v2/poc/proofs — PoC proof archive (content-addressed files).
///
/// Read-only scan of `POC_PROOF_DIR` (default `/opt/poc/proofs`):
/// `proofs/<2-hex>/<hash>.bincode` + `audit.log.bincode`. The panel shows the
/// newest proofs so an operator can see PoC work actually landed.
async fn v2_poc_proofs() -> Json<Value> {
    let dir = std::env::var("POC_PROOF_DIR").unwrap_or_else(|_| "/opt/poc/proofs".to_string());
    let root = std::path::PathBuf::from(&dir);
    let mut proofs: Vec<Value> = Vec::new();
    let mut total: u64 = 0;
    if let Ok(shards) = std::fs::read_dir(root.join("proofs")) {
        for shard in shards.flatten() {
            let shard_path = shard.path();
            if !shard_path.is_dir() {
                continue;
            }
            if let Ok(files) = std::fs::read_dir(&shard_path) {
                for file in files.flatten() {
                    let path = file.path();
                    if path.extension().and_then(|e| e.to_str()) != Some("bincode") {
                        continue;
                    }
                    let Ok(meta) = file.metadata() else { continue };
                    total += meta.len();
                    let hash = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or_default()
                        .to_string();
                    let modified = meta
                        .modified()
                        .ok()
                        .map(|t| chrono::DateTime::<Utc>::from(t).to_rfc3339());
                    proofs.push(json!({"hash": hash, "bytes": meta.len(), "modified": modified}));
                }
            }
        }
    }
    proofs.sort_by(|a, b| {
        b.get("modified")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .cmp(
                a.get("modified")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            )
    });
    let count = proofs.len();
    proofs.truncate(50);
    let audit = std::fs::metadata(root.join("audit.log.bincode"))
        .ok()
        .map(|m| json!({"bytes": m.len()}));
    Json(json!({
        "dir": dir,
        "count": count,
        "total_bytes": total,
        "proofs": proofs,
        "audit": audit,
        "generated_at": Utc::now().to_rfc3339(),
    }))
}

/// GET /v2/maestro/plan — live status of the Maestro plan tests.
///
/// The test runner writes `MAESTRO_PLAN_FILE` (default
/// `/opt/zion/data/maestro-plan.json`); the ops panel renders it. Missing file
/// is a valid state (plan not run yet), never a 5xx.
async fn v2_maestro_plan() -> Json<Value> {
    let path = std::env::var("MAESTRO_PLAN_FILE")
        .unwrap_or_else(|_| "/opt/zion/data/maestro-plan.json".to_string());
    match std::fs::read_to_string(&path) {
        Ok(text) => match serde_json::from_str::<Value>(&text) {
            Ok(plan) => Json(json!({"exists": true, "path": path, "plan": plan})),
            Err(e) => Json(json!({
                "exists": false,
                "path": path,
                "error": format!("parse: {e}"),
            })),
        },
        Err(e) => Json(json!({
            "exists": false,
            "path": path,
            "error": format!("read: {e}"),
        })),
    }
}

/// GET /v2/poc/verify — run `poc-verify` (bincode proof archive + audit chain).
///
/// The PoC workspace owns the format; ai-native only spawns the binary. A
/// missing binary is a valid state ("ran": false), never a 5xx.
async fn v2_poc_verify() -> Json<Value> {
    let dir = std::env::var("POC_PROOF_DIR").unwrap_or_else(|_| "/opt/poc/proofs".to_string());
    let bin = std::env::var("POC_VERIFY_BIN").unwrap_or_else(|_| "/opt/poc/poc-verify".to_string());
    match tokio::process::Command::new(&bin).arg(&dir).output().await {
        Ok(out) => {
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            match serde_json::from_str::<Value>(&text) {
                Ok(v) => Json(json!({
                    "ran": true,
                    "exit_ok": out.status.success(),
                    "result": v,
                })),
                Err(e) => Json(json!({
                    "ran": true,
                    "exit_ok": out.status.success(),
                    "error": format!("parse: {e}"),
                    "raw": text.chars().take(300).collect::<String>(),
                })),
            }
        }
        Err(e) => Json(json!({"ran": false, "error": format!("spawn: {e}")})),
    }
}

#[derive(Deserialize)]
struct PocVerifyJobRequest {
    job_id: String,
}

/// POST /v2/poc/verify-job — independently recompute a care job's output.
///
/// `model_id` + `input_hash` come from the persistent NCL history (written by
/// this service on submit), `output_hash` from NCL. The verifier binary
/// (`poc-care-verify`, PoC workspace) re-derives the spec and executor output;
/// the seed is passed via the child environment, never as an argument, so it
/// does not show up in `ps`.
async fn v2_poc_verify_job(
    State(state): State<Arc<AppState>>,
    Json(req): Json<PocVerifyJobRequest>,
) -> (StatusCode, Json<Value>) {
    let job_id = req.job_id.trim().to_ascii_lowercase();
    if job_id.is_empty()
        || job_id.len() > 64
        || !job_id.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"ok": false, "error": "invalid job_id"})),
        );
    }

    // The NCL GET /jobs/:id summary has no model_id/input_hash — take them
    // from the history this service wrote at submit time.
    let history = std::fs::read_to_string(&state.ncl_history_file).unwrap_or_default();
    let entry = history
        .lines()
        .rev()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|v| v.get("job_id").and_then(Value::as_str) == Some(job_id.as_str()));
    let Some(entry) = entry else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"ok": false, "error": "job not found in NCL history"})),
        );
    };
    let model_id = entry
        .get("model_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let input_hash = entry
        .get("input_hash")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if !model_id.starts_with("poc:v1:") {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"ok": false, "error": "not a PoC care job"})),
        );
    }

    let job = match ncl_jobs::job(&state.ncl_cfg, &job_id).await {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({"ok": false, "error": format!("NCL: {e}")})),
            )
        }
    };
    let status = job
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let output_hash = job
        .get("output_hash")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if output_hash.is_empty() {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "ok": false,
                "error": format!("job has no output_hash (status={status})"),
            })),
        );
    }

    let seed = match ncl_jobs::care_seed_from_env() {
        Ok(s) => s,
        Err(e) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"ok": false, "error": e})),
            )
        }
    };
    let bin = std::env::var("POC_CARE_VERIFY_BIN")
        .unwrap_or_else(|_| "/opt/poc/poc-care-verify".to_string());
    let run = tokio::process::Command::new(&bin)
        .env("ZION_POC_GENESIS_SEED", hex::encode(seed))
        .arg("--model-id")
        .arg(&model_id)
        .arg("--input-hash")
        .arg(&input_hash)
        .arg("--expected-output")
        .arg(&output_hash)
        .output();
    let out = match tokio::time::timeout(std::time::Duration::from_secs(30), run).await {
        Ok(Ok(out)) => out,
        Ok(Err(e)) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"ok": false, "error": format!("spawn: {e}")})),
            )
        }
        Err(_) => {
            return (
                StatusCode::GATEWAY_TIMEOUT,
                Json(json!({"ok": false, "error": "verifier timeout"})),
            )
        }
    };
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let result: Value = serde_json::from_str(&text).unwrap_or_else(|e| {
        json!({
            "ok": false,
            "error": format!("parse: {e}"),
            "raw": text.chars().take(300).collect::<String>(),
        })
    });
    let ok = out.status.success() && result.get("ok").and_then(Value::as_bool).unwrap_or(false);
    let code = if ok {
        StatusCode::OK
    } else {
        StatusCode::UNPROCESSABLE_ENTITY
    };
    (
        code,
        Json(json!({
            "ok": ok,
            "job_id": job_id,
            "model_id": model_id,
            "status": status,
            "input_hash": input_hash,
            "output_hash": output_hash,
            "recomputed_output_hash": result.get("recomputed_output_hash"),
            "result": result,
        })),
    )
}

async fn v2_health_matrix(State(state): State<Arc<AppState>>) -> (StatusCode, Json<Value>) {
    let Some(m) = state.maestro.as_ref() else {
        return v2_no_maestro();
    };
    let matrix = m.refresh_health().await;
    (StatusCode::OK, Json(json!(matrix)))
}

async fn v2_info(State(state): State<Arc<AppState>>) -> Json<Value> {
    let pending = state
        .approvals
        .lock()
        .map(|mut s| {
            s.list()
                .iter()
                .filter(|a| a.status == zion_ai_native::dharma_policy::ApprovalStatus::Pending)
                .count()
        })
        .unwrap_or(0);
    Json(json!({
        "name": "hiran-maestro",
        "version": "2.4",
        "enabled": state.maestro.is_some(),
        "mutations_enabled": zion_ai_native::endpoints::mutations_enabled(),
        "approval_token_configured": zion_ai_native::endpoints::approval_token().is_some(),
        "emergency_stopped": emergency_stopped(&state),
        "audit_dir": zion_ai_native::endpoints::audit_dir(),
        "policy": state.policy.describe(),
        "pending_approvals": pending,
        "endpoints": [
            "POST /v2/orchestrate", "POST /v2/plan", "POST /v2/classify",
            "GET /v2/health-matrix", "GET /v2/info", "GET /v2/policy",
            "GET|POST /v2/approvals", "POST /v2/approvals/:id/approve",
            "POST /v2/approvals/:id/deny", "POST /v2/approvals/:id/execute",
            "GET /v2/emergency", "POST /v2/emergency-stop",
            "POST /v2/emergency-resume",
        ],
    }))
}

// ─── N3-3: dharma policy manifest + per-request human approval ──────────────
//
// Flow: POST /v2/approvals {q} → plan → manifest eval → 202 {approval_id}
// Human: POST /v2/approvals/:id/approve|deny  (X-Maestro-Approve token)
// Run:   POST /v2/approvals/:id/execute       (token + HIRAN_MAESTRO_MUTATIONS=1)
// Execution is single-use — the approval is claimed before the plan runs.

async fn v2_policy(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({"manifest": state.policy.describe()}))
}

fn v2_approval_auth(headers: &HeaderMap) -> Option<(StatusCode, Json<Value>)> {
    if let Some(expected) = zion_ai_native::endpoints::approval_token() {
        let given = headers
            .get("x-maestro-approve")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if !zion_ai_native::endpoints::token_matches(given, &expected) {
            return Some((
                StatusCode::UNAUTHORIZED,
                Json(json!({"status": "approval_token_invalid"})),
            ));
        }
    }
    None
}

async fn v2_approvals_list(State(state): State<Arc<AppState>>) -> Json<Value> {
    let approvals = state
        .approvals
        .lock()
        .map(|mut s| s.list())
        .unwrap_or_default();
    Json(json!({"approvals": approvals}))
}

async fn v2_approvals_create(
    State(state): State<Arc<AppState>>,
    Json(req): Json<V2Request>,
) -> (StatusCode, Json<Value>) {
    let Some(m) = state.maestro.as_ref() else {
        return v2_no_maestro();
    };
    let Some(input) = req.input() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "missing 'q' or 'text'"})),
        );
    };
    let plan = match m.plan_for_input(input) {
        Ok(p) => p,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": e.to_string()})),
            )
        }
    };
    let pol = state.policy.evaluate_plan(&plan);
    if pol.denied {
        v2_audit("approval_denied_by_policy", json!({"input": input}));
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "status": "policy_denied",
                "detail": "plan contains tools denied by the dharma policy manifest",
                "policy": pol,
            })),
        );
    }
    // Approval needed when EITHER the planner flagged a step or the manifest
    // classified a tool as mutating — union of both signals.
    let needs = pol.needs_approval || plan.requires_approval();
    if !needs {
        return (
            StatusCode::OK,
            Json(json!({
                "status": "no_approval_needed",
                "plan": plan,
                "policy": pol,
            })),
        );
    }
    let pa = {
        let mut store = state.approvals.lock().unwrap();
        store.create(plan, pol)
    };
    v2_audit(
        "approval_created",
        json!({"approval_id": pa.id, "fingerprint": pa.fingerprint, "input": input}),
    );
    (
        StatusCode::ACCEPTED,
        Json(json!({
            "status": "pending_approval",
            "approval_id": pa.id,
            "fingerprint": pa.fingerprint,
            "expires_at": pa.expires_at,
            "policy": pa.policy,
        })),
    )
}

async fn v2_approval_decide(
    state: &Arc<AppState>,
    id_str: &str,
    headers: &HeaderMap,
    approve: bool,
) -> (StatusCode, Json<Value>) {
    if let Some(resp) = v2_approval_auth(headers) {
        return resp;
    }
    let Ok(id) = Uuid::parse_str(id_str) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "invalid approval id"})),
        );
    };
    let ok = {
        let mut store = state.approvals.lock().unwrap();
        if approve {
            store.approve(id)
        } else {
            store.deny(id)
        }
    };
    if !ok {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "status": "not_pending",
                "detail": "approval missing, expired, or already decided",
            })),
        );
    }
    let status = if approve { "approved" } else { "denied" };
    v2_audit(
        "approval_decision",
        json!({"approval_id": id, "decision": status}),
    );
    (
        StatusCode::OK,
        Json(json!({"status": status, "approval_id": id})),
    )
}

async fn v2_approval_approve(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> (StatusCode, Json<Value>) {
    v2_approval_decide(&state, &id, &headers, true).await
}

async fn v2_approval_deny(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> (StatusCode, Json<Value>) {
    v2_approval_decide(&state, &id, &headers, false).await
}

async fn v2_approval_execute(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> (StatusCode, Json<Value>) {
    if let Some(resp) = v2_approval_auth(&headers) {
        return resp;
    }
    if let Some(resp) = emergency_guard(&state) {
        v2_audit(
            "approval_execute_blocked",
            json!({"reason": "emergency_stopped"}),
        );
        return resp;
    }
    let Some(m) = state.maestro.as_ref() else {
        return v2_no_maestro();
    };
    if !zion_ai_native::endpoints::mutations_enabled() {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "status": "mutations_disabled",
                "detail": "execution requires HIRAN_MAESTRO_MUTATIONS=1",
            })),
        );
    }
    let Ok(id) = Uuid::parse_str(&id) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "invalid approval id"})),
        );
    };
    // Claim BEFORE executing — single-use even if the run fails.
    let claimed = {
        let mut store = state.approvals.lock().unwrap();
        store.claim_for_execution(id)
    };
    let Some(pa) = claimed else {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "status": "not_approved",
                "detail": "approval missing or not in approved state",
            })),
        );
    };
    match m.execute_plan(&pa.plan).await {
        Ok(res) => {
            v2_audit(
                "approval_executed",
                json!({"approval_id": id, "status": format!("{:?}", res.status)}),
            );
            (
                StatusCode::OK,
                Json(json!({"approval_id": id, "fingerprint": pa.fingerprint, "result": res})),
            )
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string(), "approval_id": id})),
        ),
    }
}

#[cfg(test)]
mod care_sched_tests {
    use super::*;

    #[test]
    fn dedupe_matches_task_and_epoch_only() {
        let history = concat!(
            r#"{"model_id":"poc:v1:warp-bridge-audit:e5","job_id":"a"}"#,
            "\n",
            r#"{"model_id":"poc:v1:community-health:e5","job_id":"b"}"#,
        );
        assert!(history_has_care_job(history, "warp-bridge-audit", 5));
        assert!(history_has_care_job(history, "community-health", 5));
        assert!(!history_has_care_job(history, "warp-bridge-audit", 6));
        assert!(!history_has_care_job(history, "liquidity-health", 5));
    }

    #[test]
    fn malformed_history_lines_are_ignored() {
        let history = "not json\n{\"model_id\":\"poc:v1:hiran-inference:e7\"}";
        assert!(history_has_care_job(history, "hiran-inference", 7));
        assert!(!history_has_care_job(history, "hiran-inference", 8));
    }
}
