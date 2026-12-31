//! NCL REST API — Axum handler functions.
//!
//! ## Endpoints
//!
//! ```text
//! GET  /health
//! POST /jobs
//! GET  /jobs/:id
//! GET  /jobs/next/:worker_id   (pull: miner claims the next job)
//! POST /jobs/:id/complete
//! POST /jobs/:id/fail
//! POST /workers
//! GET  /workers
//! GET  /leaderboard
//! POST /schedule
//! ```
//!
//! ## Usage
//!
//! ```rust,no_run
//! use zion_ncl::api::{create_router, NclAppState};
//! use zion_ncl::{JobScheduler, ReputationRegistry};
//! use std::sync::{Arc, Mutex};
//!
//! let scheduler = Arc::new(Mutex::new(JobScheduler::new(1000)));
//! let reputation = Arc::new(Mutex::new(ReputationRegistry::new()));
//! let state = NclAppState { scheduler, reputation, store: None };
//! let app = create_router(state);
//! // axum::serve(listener, app).await.unwrap();
//! ```

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
    routing::{get, post},
    Router,
};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};
use uuid::Uuid;

use crate::error::NclError;
use crate::reputation::ReputationRegistry;
use crate::scheduler::JobScheduler;
use crate::store::JobStore;
use crate::types::{ComputeBackend, NclJob, NclJobStatus, NclTaskType, NclWorker};

// ─── App state ───────────────────────────────────────────────────────────────

/// Shared application state injected into every handler via `axum::extract::State`.
#[derive(Clone)]
pub struct NclAppState {
    pub scheduler: Arc<Mutex<JobScheduler>>,
    pub reputation: Arc<Mutex<ReputationRegistry>>,
    /// Optional persistent job store. Handlers persist after every state
    /// change so jobs survive restarts (load via `JobStore::load_pending`).
    pub store: Option<JobStore>,
}

impl NclAppState {
    /// In-memory state (tests / ephemeral).
    pub fn ephemeral(scheduler: JobScheduler, reputation: ReputationRegistry) -> Self {
        Self {
            scheduler: Arc::new(Mutex::new(scheduler)),
            reputation: Arc::new(Mutex::new(reputation)),
            store: None,
        }
    }

    /// Persistent state — scheduler is pre-loaded by the caller via
    /// `JobStore::load_pending` before serving.
    pub fn persistent(
        scheduler: JobScheduler,
        reputation: ReputationRegistry,
        store: JobStore,
    ) -> Self {
        Self {
            scheduler: Arc::new(Mutex::new(scheduler)),
            reputation: Arc::new(Mutex::new(reputation)),
            store: Some(store),
        }
    }

    fn persist_job(&self, job: &NclJob) {
        if let Some(store) = &self.store {
            if let Err(e) = store.update_job(job) {
                tracing::warn!("ncl store update_job {} failed: {}", job.id, e);
            }
        }
    }

    fn prune_terminal_store(&self, max_keep: usize) {
        if let Some(store) = &self.store {
            if let Err(e) = store.purge_terminal_except_latest(max_keep) {
                tracing::warn!("ncl store terminal purge failed: {}", e);
            }
        }
    }
}

// ─── Request / Response types ─────────────────────────────────────────────────

/// `POST /jobs` request body.
#[derive(Debug, Deserialize)]
pub struct SubmitJobRequest {
    pub submitter: String,
    pub model_id: String,
    pub backend: ComputeBackend,
    pub input_hash: String,
    pub reward_flowers: u64,
    /// Maximum job execution time in seconds
    pub max_duration_secs: u64,
    #[serde(default = "default_priority")]
    pub priority: u8,
    #[serde(default)]
    pub min_consciousness: u8,
    #[serde(default = "default_task_type")]
    pub task_type: NclTaskType,
}

fn default_priority() -> u8 {
    5
}
fn default_task_type() -> NclTaskType {
    NclTaskType::Custom
}

/// `POST /jobs` response.
#[derive(Debug, Serialize)]
pub struct SubmitJobResponse {
    pub job_id: Uuid,
    pub status: NclJobStatus,
}

/// `GET /jobs/:id` response.
#[derive(Debug, Serialize)]
pub struct JobStatusResponse {
    pub job_id: Uuid,
    pub status: NclJobStatus,
    pub worker_id: Option<String>,
    pub output_hash: Option<String>,
    pub completed_at: Option<String>,
}

/// `POST /jobs/:id/complete` request.
///
/// TODO(BUG-021/BUG-022): `worker_id` is self-asserted. The handler checks it
/// against the job assignment, but that is not authentication. Signed worker
/// identity/capability verification requires a separate design.
#[derive(Debug, Deserialize)]
pub struct CompleteJobRequest {
    pub worker_id: String,
    pub output_hash: String,
    /// Actual completion time in milliseconds
    pub duration_ms: f64,
}

/// `POST /jobs/:id/fail` request.
///
/// TODO(BUG-021/BUG-022): as with completion, the worker id is an assignment
/// claim rather than an authenticated identity.
#[derive(Debug, Deserialize)]
pub struct FailJobRequest {
    pub worker_id: String,
    pub reason: String,
}

/// `POST /workers` request — register a new worker.
#[derive(Debug, Deserialize)]
pub struct RegisterWorkerRequest {
    /// Stable worker id. Optional for backwards compatibility: when omitted
    /// the server generates a UUID (push model). A **pull** worker (miner
    /// polling `/jobs/next/:id`) must supply its own id, otherwise it can
    /// never recognise its own jobs after a restart.
    #[serde(default)]
    pub id: Option<String>,
    pub address: String,
    pub backends: Vec<ComputeBackend>,
    pub max_concurrent: usize,
    #[serde(default)]
    pub consciousness_level: u8,
}

/// Generic success reply.
#[derive(Debug, Serialize)]
pub struct OkResponse {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl OkResponse {
    fn ok() -> Self {
        Self {
            ok: true,
            message: None,
        }
    }
    fn msg(m: impl Into<String>) -> Self {
        Self {
            ok: true,
            message: Some(m.into()),
        }
    }
}

/// `GET /health` response.
#[derive(Debug, Serialize)]
pub struct HealthResponse {
    pub status: &'static str,
    pub queued: usize,
    pub active: usize,
    pub total_workers: usize,
    pub online_workers: usize,
}

/// Leaderboard entry.
#[derive(Debug, Serialize)]
pub struct LeaderboardEntry {
    pub rank: usize,
    pub worker_id: String,
    pub wallet_address: String,
    pub score: f64,
    pub jobs_completed: u64,
    pub avg_completion_ms: f64,
}

// ─── Helpers ─────────────────────────────────────────────────────────────────

type ApiResult<T> = Result<Json<T>, (StatusCode, Json<serde_json::Value>)>;

fn lock_err() -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(serde_json::json!({ "error": "lock poisoned" })),
    )
}

fn not_found(id: &str) -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({ "error": format!("not found: {id}") })),
    )
}

fn bad_request(msg: impl Into<String>) -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::BAD_REQUEST,
        Json(serde_json::json!({ "error": msg.into() })),
    )
}

fn request_error(error: NclError) -> (StatusCode, Json<serde_json::Value>) {
    let status = match &error {
        NclError::JobNotFound(_) | NclError::WorkerNotFound(_) => StatusCode::NOT_FOUND,
        NclError::InvalidStateTransition { .. }
        | NclError::WorkerNotAssigned { .. }
        | NclError::IdempotencyConflict { .. } => StatusCode::CONFLICT,
        _ => StatusCode::BAD_REQUEST,
    };
    (
        status,
        Json(serde_json::json!({ "error": error.to_string() })),
    )
}

// ─── Handlers ────────────────────────────────────────────────────────────────

/// `GET /health`
pub async fn health(State(state): State<NclAppState>) -> ApiResult<HealthResponse> {
    let sched = state.scheduler.lock().map_err(|_| lock_err())?;
    Ok(Json(HealthResponse {
        status: "ok",
        queued: sched.queued_count(),
        active: sched.active_count(),
        total_workers: sched.worker_count(),
        online_workers: sched.online_workers(),
    }))
}

/// `POST /jobs`
pub async fn submit_job(
    State(state): State<NclAppState>,
    Json(req): Json<SubmitJobRequest>,
) -> ApiResult<SubmitJobResponse> {
    if req.max_duration_secs == 0 {
        return Err(bad_request("max_duration_secs must be greater than zero"));
    }
    if req.reward_flowers > i64::MAX as u64 {
        return Err(bad_request(
            NclError::ArithmeticOverflow("reward_flowers exceeds SQLite INTEGER range".into())
                .to_string(),
        ));
    }
    let timeout_ms = req.max_duration_secs.checked_mul(1_000).ok_or_else(|| {
        bad_request(
            NclError::ArithmeticOverflow("max_duration_secs -> timeout_ms".into()).to_string(),
        )
    })?;
    let job = NclJob::new(
        req.model_id,
        req.backend,
        req.input_hash,
        req.submitter,
        req.reward_flowers,
        timeout_ms,
    )
    .with_priority(req.priority)
    .with_task_type(req.task_type)
    .with_min_consciousness(req.min_consciousness);

    let mut sched = state.scheduler.lock().map_err(|_| lock_err())?;
    let job_id = sched.submit_job(job).map_err(request_error)?;
    if let Some(job) = sched.get_job(&job_id) {
        state.persist_job(job);
    }
    state.prune_terminal_store(sched.max_terminal_jobs());

    Ok(Json(SubmitJobResponse {
        job_id,
        status: NclJobStatus::Queued,
    }))
}

/// `GET /jobs/:id`
pub async fn get_job(
    State(state): State<NclAppState>,
    Path(id): Path<Uuid>,
) -> ApiResult<JobStatusResponse> {
    let sched = state.scheduler.lock().map_err(|_| lock_err())?;
    let job = sched
        .get_job(&id)
        .ok_or_else(|| not_found(&id.to_string()))?;

    Ok(Json(JobStatusResponse {
        job_id: job.id,
        status: job.status,
        worker_id: job.worker_id.clone(),
        output_hash: job.output_hash.clone(),
        completed_at: job.completed_at.map(|dt| dt.to_rfc3339()),
    }))
}

/// `GET /jobs/next/:worker_id` — pull the next job for a registered worker.
///
/// Answers **200** with the job, or **204 No Content** when there is nothing
/// to do (empty queue, wrong backend, worker at capacity). 404 only when the
/// worker was never registered — a miner polls every few seconds, so an
/// empty poll must not look like an error.
pub async fn claim_job(
    State(state): State<NclAppState>,
    Path(worker_id): Path<String>,
) -> Result<Response, (StatusCode, Json<serde_json::Value>)> {
    let mut sched = state.scheduler.lock().map_err(|_| lock_err())?;
    let expired = sched.reconcile_timeouts();
    for job in &expired {
        state.persist_job(job);
    }
    let claimed = match sched.claim_next_for(&worker_id) {
        Ok(job) => job,
        Err(crate::error::NclError::WorkerNotFound(id)) => return Err(not_found(&id)),
        Err(e) => return Err(request_error(e)),
    };
    if let Some(job) = &claimed {
        state.persist_job(job);
    }
    state.prune_terminal_store(sched.max_terminal_jobs());
    drop(sched);

    Ok(match claimed {
        Some(job) => Json(job).into_response(),
        None => StatusCode::NO_CONTENT.into_response(),
    })
}

/// `POST /jobs/:id/complete`
pub async fn complete_job(
    State(state): State<NclAppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<CompleteJobRequest>,
) -> ApiResult<OkResponse> {
    let mut sched = state.scheduler.lock().map_err(|_| lock_err())?;
    let reward = sched
        .get_job(&id)
        .ok_or_else(|| not_found(&id.to_string()))
        .map(|job| job.reward_flowers)?;

    let changed = sched
        .complete_job_for(id, &req.worker_id, req.output_hash)
        .map_err(request_error)?;
    if let Some(job) = sched.get_job(&id) {
        state.persist_job(job);
    }
    state.prune_terminal_store(sched.max_terminal_jobs());
    drop(sched);

    // Reputation must follow the state transition, not an idempotent retry.
    if changed {
        if let Ok(mut rep) = state.reputation.lock() {
            rep.ensure(&req.worker_id, ""); // ensure record exists
            if let Some(record) = rep.get_mut(&req.worker_id) {
                if let Err(error) = record.record_success("ncl", req.duration_ms, reward) {
                    tracing::warn!(
                        "ncl reputation update failed for worker {}: {}",
                        req.worker_id,
                        error
                    );
                }
            }
        }
    }

    Ok(Json(OkResponse::ok()))
}

/// `POST /jobs/:id/fail`
pub async fn fail_job(
    State(state): State<NclAppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<FailJobRequest>,
) -> ApiResult<OkResponse> {
    let mut sched = state.scheduler.lock().map_err(|_| lock_err())?;
    let changed = sched
        .fail_job_for(id, &req.worker_id)
        .map_err(request_error)?;
    if let Some(job) = sched.get_job(&id) {
        state.persist_job(job);
    }
    state.prune_terminal_store(sched.max_terminal_jobs());
    drop(sched);

    if changed {
        if let Ok(mut rep) = state.reputation.lock() {
            if let Some(record) = rep.get_mut(&req.worker_id) {
                if let Err(error) = record.record_failure("ncl") {
                    tracing::warn!(
                        "ncl reputation update failed for worker {}: {}",
                        req.worker_id,
                        error
                    );
                }
            }
        }
    }

    Ok(Json(OkResponse::msg(format!("job {id} marked failed"))))
}

/// `POST /workers`
pub async fn register_worker(
    State(state): State<NclAppState>,
    Json(req): Json<RegisterWorkerRequest>,
) -> ApiResult<OkResponse> {
    let worker_id = req
        .id
        .clone()
        .filter(|id| !id.trim().is_empty())
        .unwrap_or_else(|| Uuid::new_v4().to_string());

    let mut worker = NclWorker::new(worker_id.clone(), req.address.clone(), req.backends);
    worker.max_concurrent = req.max_concurrent;
    worker.consciousness_level = req.consciousness_level;

    {
        let mut sched = state.scheduler.lock().map_err(|_| lock_err())?;
        let expired = sched.reconcile_timeouts();
        let registered = sched.try_register_worker(worker);
        for job in &expired {
            state.persist_job(job);
        }
        state.prune_terminal_store(sched.max_terminal_jobs());
        registered.map_err(request_error)?;
    }

    // Pre-create reputation record
    state
        .reputation
        .lock()
        .map_err(|_| lock_err())?
        .ensure(&worker_id, &req.address);

    Ok(Json(OkResponse::msg(format!("registered {worker_id}"))))
}

/// `GET /workers`
pub async fn list_workers(State(state): State<NclAppState>) -> ApiResult<serde_json::Value> {
    let rep = state.reputation.lock().map_err(|_| lock_err())?;
    let board: Vec<_> = rep
        .leaderboard()
        .iter()
        .map(|(id, score)| {
            let r = rep.get(id);
            serde_json::json!({
                "worker_id": id,
                "score": score,
                "jobs_completed": r.map(|r| r.jobs_completed).unwrap_or(0),
                "jobs_failed": r.map(|r| r.jobs_failed).unwrap_or(0),
                "consciousness_level": r.map(|r| r.consciousness_level).unwrap_or(0),
            })
        })
        .collect();
    Ok(Json(serde_json::json!({ "workers": board })))
}

/// `GET /leaderboard`
pub async fn leaderboard(State(state): State<NclAppState>) -> ApiResult<serde_json::Value> {
    let rep = state.reputation.lock().map_err(|_| lock_err())?;
    let entries: Vec<LeaderboardEntry> = rep
        .leaderboard()
        .iter()
        .enumerate()
        .map(|(i, (id, score))| {
            let r = rep.get(id);
            LeaderboardEntry {
                rank: i + 1,
                worker_id: id.to_string(),
                wallet_address: r.map(|r| r.wallet_address.clone()).unwrap_or_default(),
                score: *score,
                jobs_completed: r.map(|r| r.jobs_completed).unwrap_or(0),
                avg_completion_ms: r.map(|r| r.avg_completion_ms).unwrap_or(0.0),
            }
        })
        .collect();
    Ok(Json(serde_json::json!({ "leaderboard": entries })))
}

/// `POST /schedule` — trigger one scheduling cycle.
pub async fn schedule(State(state): State<NclAppState>) -> ApiResult<serde_json::Value> {
    let mut sched = state.scheduler.lock().map_err(|_| lock_err())?;
    let expired = sched.reconcile_timeouts();
    for job in &expired {
        state.persist_job(job);
    }
    let mut assigned = 0usize;
    let mut errors = Vec::new();

    loop {
        match sched.try_assign_next() {
            Ok(Some((job_id, _))) => {
                assigned = assigned.checked_add(1).ok_or_else(|| {
                    bad_request(
                        NclError::ArithmeticOverflow("assigned job counter".into()).to_string(),
                    )
                })?;
                if let Some(job) = sched.get_job(&job_id) {
                    state.persist_job(job);
                }
            }
            Ok(None) => break,
            Err(error) => {
                errors.push(error.to_string());
                break;
            }
        }
    }
    state.prune_terminal_store(sched.max_terminal_jobs());

    Ok(Json(serde_json::json!({
        "assigned": assigned,
        "queued_remaining": sched.queued_count(),
        "errors": errors,
    })))
}

// ─── Router ──────────────────────────────────────────────────────────────────

/// Build the Axum router for the NCL API.
///
/// Mount at `/api/v1/ncl` or any other prefix in your main server.
pub fn create_router(state: NclAppState) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/jobs", post(submit_job))
        .route("/jobs/:id", get(get_job))
        .route("/jobs/next/:worker_id", get(claim_job))
        .route("/jobs/:id/complete", post(complete_job))
        .route("/jobs/:id/fail", post(fail_job))
        .route("/workers", post(register_worker).get(list_workers))
        .route("/leaderboard", get(leaderboard))
        .route("/schedule", post(schedule))
        .with_state(state)
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn make_state() -> NclAppState {
        NclAppState::ephemeral(JobScheduler::new(100), ReputationRegistry::new())
    }

    #[tokio::test]
    async fn test_health_empty() {
        let state = make_state();
        let resp = health(State(state)).await.unwrap();
        assert_eq!(resp.0.queued, 0);
        assert_eq!(resp.0.status, "ok");
    }

    #[tokio::test]
    async fn test_submit_and_get_job() {
        let state = make_state();
        let req = SubmitJobRequest {
            submitter: "zion1test".into(),
            model_id: "gpt-mini".into(),
            backend: ComputeBackend::OnnxRuntime,
            input_hash: "def456".into(),
            reward_flowers: 50_000,
            max_duration_secs: 60,
            priority: 7,
            min_consciousness: 0,
            task_type: NclTaskType::LlmInference,
        };
        let submit_resp = submit_job(State(state.clone()), Json(req)).await.unwrap();
        let job_id = submit_resp.0.job_id;
        assert_eq!(submit_resp.0.status, NclJobStatus::Queued);

        let status_resp = get_job(State(state.clone()), Path(job_id)).await.unwrap();
        assert_eq!(status_resp.0.job_id, job_id);
        assert_eq!(status_resp.0.status, NclJobStatus::Queued);
    }

    #[tokio::test]
    async fn test_register_worker_and_list() {
        let state = make_state();
        let req = RegisterWorkerRequest {
            id: None,
            address: "zion1worker".into(),
            backends: vec![ComputeBackend::OnnxRuntime],
            max_concurrent: 4,
            consciousness_level: 3,
        };
        let resp = register_worker(State(state.clone()), Json(req))
            .await
            .unwrap();
        assert!(resp.0.ok);

        let workers = list_workers(State(state)).await.unwrap();
        let arr = workers.0["workers"].as_array().unwrap();
        assert_eq!(arr.len(), 1);
    }

    #[tokio::test]
    async fn test_schedule_assigns_job() {
        let state = make_state();

        // Register worker
        let _ = register_worker(
            State(state.clone()),
            Json(RegisterWorkerRequest {
                id: None,
                address: "zion1gpu".into(),
                backends: vec![ComputeBackend::OnnxRuntime],
                max_concurrent: 2,
                consciousness_level: 0,
            }),
        )
        .await
        .unwrap();

        // Submit job
        let _ = submit_job(
            State(state.clone()),
            Json(SubmitJobRequest {
                submitter: "zion1user".into(),
                model_id: "bge-small".into(),
                backend: ComputeBackend::OnnxRuntime,
                input_hash: "i1".into(),
                reward_flowers: 10_000,
                max_duration_secs: 30,
                priority: 5,
                min_consciousness: 0,
                task_type: NclTaskType::Embeddings,
            }),
        )
        .await
        .unwrap();

        // Schedule
        let sched_resp = schedule(State(state.clone())).await.unwrap();
        assert_eq!(sched_resp.0["assigned"], 1);
    }

    #[tokio::test]
    async fn test_get_nonexistent_job_404() {
        let state = make_state();
        let result = get_job(State(state), Path(Uuid::new_v4())).await;
        assert!(result.is_err());
        let (status, _) = result.unwrap_err();
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    /// End-to-end lifecycle: register worker → submit job → schedule → complete → verify reputation.
    /// This is the "≥1 job type" verification for V33-5 (NCL ≥1 job typ).
    #[tokio::test]
    async fn test_ncl_full_lifecycle_llm_inference() {
        let state = make_state();

        // 1. Register a worker with OnnxRuntime backend
        let reg = register_worker(
            State(state.clone()),
            Json(RegisterWorkerRequest {
                id: None,
                address: "zion1nclworker".into(),
                backends: vec![ComputeBackend::OnnxRuntime],
                max_concurrent: 2,
                consciousness_level: 3,
            }),
        )
        .await
        .unwrap();
        assert!(reg.0.ok, "worker registration failed");

        // 2. Submit an LlmInference job
        let submit = submit_job(
            State(state.clone()),
            Json(SubmitJobRequest {
                submitter: "zion1submitter".into(),
                model_id: "gpt-mini".into(),
                backend: ComputeBackend::OnnxRuntime,
                input_hash: "abc123".into(),
                reward_flowers: 50_000,
                max_duration_secs: 60,
                priority: 7,
                min_consciousness: 0,
                task_type: NclTaskType::LlmInference,
            }),
        )
        .await
        .unwrap();
        let job_id = submit.0.job_id;
        assert_eq!(submit.0.status, NclJobStatus::Queued);

        // 3. Schedule — should assign the job to the worker
        let sched = schedule(State(state.clone())).await.unwrap();
        assert_eq!(sched.0["assigned"], 1);
        assert_eq!(sched.0["queued_remaining"], 0);

        // 4. Verify job is now Assigned/Running
        let status = get_job(State(state.clone()), Path(job_id)).await.unwrap();
        assert_eq!(status.0.job_id, job_id);
        assert!(
            status.0.status == NclJobStatus::Assigned || status.0.status == NclJobStatus::Running,
            "expected Assigned or Running, got {:?}",
            status.0.status
        );

        // 5. Complete the job
        let worker_id = {
            let sched_lock = state.scheduler.lock().unwrap();
            sched_lock
                .get_job(&job_id)
                .and_then(|j| j.worker_id.clone())
                .unwrap_or_default()
        };
        assert!(
            !worker_id.is_empty(),
            "worker_id should be set after scheduling"
        );

        let complete = complete_job(
            State(state.clone()),
            Path(job_id),
            Json(CompleteJobRequest {
                worker_id: worker_id.clone(),
                output_hash: "output_xyz".into(),
                duration_ms: 150.0,
            }),
        )
        .await
        .unwrap();
        assert!(complete.0.ok);

        // 6. Verify job is Completed
        let final_status = get_job(State(state.clone()), Path(job_id)).await.unwrap();
        assert_eq!(final_status.0.status, NclJobStatus::Completed);
        assert_eq!(final_status.0.output_hash, Some("output_xyz".into()));

        // 7. Verify reputation was updated
        let board = list_workers(State(state)).await.unwrap();
        let arr = board.0["workers"].as_array().unwrap();
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["jobs_completed"], 1);
    }

    /// Failure lifecycle: submit → schedule → fail → verify reputation failure recorded.
    #[tokio::test]
    async fn test_ncl_job_failure_lifecycle() {
        let state = make_state();

        // Register worker
        let _ = register_worker(
            State(state.clone()),
            Json(RegisterWorkerRequest {
                id: None,
                address: "zion1failworker".into(),
                backends: vec![ComputeBackend::Wasm],
                max_concurrent: 1,
                consciousness_level: 0,
            }),
        )
        .await
        .unwrap();

        // Submit a Wasm job
        let submit = submit_job(
            State(state.clone()),
            Json(SubmitJobRequest {
                submitter: "zion1user".into(),
                model_id: "wasm-task".into(),
                backend: ComputeBackend::Wasm,
                input_hash: "input_fail".into(),
                reward_flowers: 5_000,
                max_duration_secs: 30,
                priority: 3,
                min_consciousness: 0,
                task_type: NclTaskType::CodeAnalysis,
            }),
        )
        .await
        .unwrap();
        let job_id = submit.0.job_id;

        // Schedule
        let sched = schedule(State(state.clone())).await.unwrap();
        assert_eq!(sched.0["assigned"], 1);

        // Get worker_id
        let worker_id = {
            let sched_lock = state.scheduler.lock().unwrap();
            sched_lock
                .get_job(&job_id)
                .and_then(|j| j.worker_id.clone())
                .unwrap_or_default()
        };

        // Fail the job
        let fail = fail_job(
            State(state.clone()),
            Path(job_id),
            Json(FailJobRequest {
                worker_id: worker_id.clone(),
                reason: "timeout exceeded".into(),
            }),
        )
        .await
        .unwrap();
        assert!(fail.0.ok);

        // Verify job is Failed
        let final_status = get_job(State(state.clone()), Path(job_id)).await.unwrap();
        assert_eq!(final_status.0.status, NclJobStatus::Failed);

        // Verify reputation failure was recorded
        let board = list_workers(State(state)).await.unwrap();
        let arr = board.0["workers"].as_array().unwrap();
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["jobs_failed"], 1);
    }

    // ── pull model (Miner↔NCL spike) ──────────────────────────────────

    fn pull_worker(id: &str) -> RegisterWorkerRequest {
        RegisterWorkerRequest {
            id: Some(id.into()),
            address: "zion1miner".into(),
            backends: vec![ComputeBackend::Custom],
            max_concurrent: 2,
            consciousness_level: 0,
        }
    }

    fn submit_request(reward_flowers: u64, max_duration_secs: u64) -> SubmitJobRequest {
        SubmitJobRequest {
            submitter: "zion1user".into(),
            model_id: "test-model".into(),
            backend: ComputeBackend::Custom,
            input_hash: "input".into(),
            reward_flowers,
            max_duration_secs,
            priority: 5,
            min_consciousness: 0,
            task_type: NclTaskType::Custom,
        }
    }

    async fn register_test_worker(state: &NclAppState, id: &str, max_concurrent: usize) {
        let mut request = pull_worker(id);
        request.max_concurrent = max_concurrent;
        let _ = register_worker(State(state.clone()), Json(request))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn test_pull_worker_registers_with_its_own_id_and_survives_reregistration() {
        let state = make_state();
        let _ = register_worker(State(state.clone()), Json(pull_worker("miner-1")))
            .await
            .expect("registrace");

        {
            let sched = state.scheduler.lock().unwrap();
            let worker = sched.worker("miner-1").expect("worker pod svým id");
            assert_eq!(worker.address, "zion1miner");
            assert_eq!(worker.active_jobs, 0);
        }

        // Restart mineru = druhá registrace; id i historie musí zůstat.
        let _ = register_worker(State(state.clone()), Json(pull_worker("miner-1")))
            .await
            .expect("re-registrace");
        let sched = state.scheduler.lock().unwrap();
        assert!(sched.worker("miner-1").is_some());
        assert_eq!(
            sched.worker_count(),
            1,
            "re-registrace nesmí založit druhého workera"
        );
    }

    #[tokio::test]
    async fn test_claim_job_returns_job_then_204_then_404() {
        let state = make_state();
        let _ = register_worker(State(state.clone()), Json(pull_worker("miner-1")))
            .await
            .expect("registrace");

        let submitted = submit_job(
            State(state.clone()),
            Json(SubmitJobRequest {
                submitter: "zion1user".into(),
                model_id: "spike".into(),
                backend: ComputeBackend::Custom,
                input_hash: "abc123".into(),
                reward_flowers: 1_000,
                max_duration_secs: 30,
                priority: 5,
                min_consciousness: 0,
                task_type: NclTaskType::Custom,
            }),
        )
        .await
        .unwrap()
        .0
        .job_id;

        let claimed = claim_job(State(state.clone()), Path("miner-1".into()))
            .await
            .unwrap();
        assert_eq!(claimed.status(), StatusCode::OK);
        // Job je tím pádem Assigned na tomhle workerovi.
        let status = get_job(State(state.clone()), Path(submitted))
            .await
            .unwrap();
        assert_eq!(status.0.status, NclJobStatus::Assigned);
        assert_eq!(status.0.worker_id.as_deref(), Some("miner-1"));

        // Prázdná fronta = 204, ne chyba.
        let empty = claim_job(State(state.clone()), Path("miner-1".into()))
            .await
            .unwrap();
        assert_eq!(empty.status(), StatusCode::NO_CONTENT);

        // Neznámý worker = 404.
        assert!(claim_job(State(state), Path("neznámý".into()))
            .await
            .is_err());
    }

    #[tokio::test]
    async fn test_submit_rejects_max_duration_overflow() {
        let state = make_state();
        let result = submit_job(State(state.clone()), Json(submit_request(1_000, u64::MAX))).await;
        let (status, _) = result.unwrap_err();
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(state.scheduler.lock().unwrap().queued_count(), 0);
    }

    #[tokio::test]
    async fn test_submit_rejects_reward_outside_storage_range() {
        let state = make_state();
        let result = submit_job(State(state.clone()), Json(submit_request(u64::MAX, 30))).await;
        let (status, _) = result.unwrap_err();
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(state.scheduler.lock().unwrap().queued_count(), 0);
    }

    #[tokio::test]
    async fn test_complete_and_fail_reject_queued_jobs() {
        let state = make_state();
        let job_id = submit_job(State(state.clone()), Json(submit_request(1_000, 30)))
            .await
            .unwrap()
            .0
            .job_id;

        let complete = complete_job(
            State(state.clone()),
            Path(job_id),
            Json(CompleteJobRequest {
                worker_id: "ghost".into(),
                output_hash: "out".into(),
                duration_ms: 1.0,
            }),
        )
        .await;
        assert_eq!(complete.unwrap_err().0, StatusCode::CONFLICT);

        let fail = fail_job(
            State(state.clone()),
            Path(job_id),
            Json(FailJobRequest {
                worker_id: "ghost".into(),
                reason: "not assigned".into(),
            }),
        )
        .await;
        assert_eq!(fail.unwrap_err().0, StatusCode::CONFLICT);
        assert_eq!(
            get_job(State(state), Path(job_id)).await.unwrap().0.status,
            NclJobStatus::Queued
        );
    }

    #[tokio::test]
    async fn test_completion_rejects_wrong_assignment_and_is_idempotent() {
        let state = make_state();
        register_test_worker(&state, "w1", 1).await;
        register_test_worker(&state, "w2", 1).await;
        let job_id = submit_job(State(state.clone()), Json(submit_request(1_000, 30)))
            .await
            .unwrap()
            .0
            .job_id;
        claim_job(State(state.clone()), Path("w1".into()))
            .await
            .unwrap();

        let wrong = complete_job(
            State(state.clone()),
            Path(job_id),
            Json(CompleteJobRequest {
                worker_id: "w2".into(),
                output_hash: "out".into(),
                duration_ms: 1.0,
            }),
        )
        .await;
        assert_eq!(wrong.unwrap_err().0, StatusCode::CONFLICT);
        assert_eq!(
            state
                .scheduler
                .lock()
                .unwrap()
                .worker("w1")
                .unwrap()
                .active_jobs,
            1
        );

        for output_hash in ["out", "out"] {
            let _ = complete_job(
                State(state.clone()),
                Path(job_id),
                Json(CompleteJobRequest {
                    worker_id: "w1".into(),
                    output_hash: output_hash.into(),
                    duration_ms: 1.0,
                }),
            )
            .await
            .unwrap();
        }

        let conflict = complete_job(
            State(state.clone()),
            Path(job_id),
            Json(CompleteJobRequest {
                worker_id: "w1".into(),
                output_hash: "different".into(),
                duration_ms: 1.0,
            }),
        )
        .await;
        assert_eq!(conflict.unwrap_err().0, StatusCode::CONFLICT);

        {
            let sched = state.scheduler.lock().unwrap();
            let worker = sched.worker("w1").unwrap();
            assert_eq!(worker.active_jobs, 0);
            assert_eq!(worker.total_completed, 1);
            assert_eq!(worker.total_earned, 1_000);
            assert_eq!(
                sched.get_job(&job_id).unwrap().output_hash.as_deref(),
                Some("out")
            );
        }

        let board = list_workers(State(state)).await.unwrap();
        let workers = board.0["workers"].as_array().unwrap();
        let w1 = workers
            .iter()
            .find(|worker| worker["worker_id"] == "w1")
            .unwrap();
        assert_eq!(w1["jobs_completed"], 1);
    }

    #[tokio::test]
    async fn test_failure_rejects_wrong_assignment_and_is_idempotent() {
        let state = make_state();
        register_test_worker(&state, "w1", 1).await;
        register_test_worker(&state, "w2", 1).await;
        let job_id = submit_job(State(state.clone()), Json(submit_request(1_000, 30)))
            .await
            .unwrap()
            .0
            .job_id;
        claim_job(State(state.clone()), Path("w1".into()))
            .await
            .unwrap();

        let wrong = fail_job(
            State(state.clone()),
            Path(job_id),
            Json(FailJobRequest {
                worker_id: "w2".into(),
                reason: "OOM".into(),
            }),
        )
        .await;
        assert_eq!(wrong.unwrap_err().0, StatusCode::CONFLICT);
        assert_eq!(
            state
                .scheduler
                .lock()
                .unwrap()
                .worker("w1")
                .unwrap()
                .active_jobs,
            1
        );

        for _ in 0..2 {
            let _ = fail_job(
                State(state.clone()),
                Path(job_id),
                Json(FailJobRequest {
                    worker_id: "w1".into(),
                    reason: "OOM".into(),
                }),
            )
            .await
            .unwrap();
        }
        assert_eq!(
            state
                .scheduler
                .lock()
                .unwrap()
                .worker("w1")
                .unwrap()
                .active_jobs,
            0
        );

        let board = list_workers(State(state)).await.unwrap();
        let workers = board.0["workers"].as_array().unwrap();
        let w1 = workers
            .iter()
            .find(|worker| worker["worker_id"] == "w1")
            .unwrap();
        assert_eq!(w1["jobs_failed"], 1);
    }

    #[tokio::test]
    async fn test_reregistration_expires_timeout_and_preserves_counters() {
        let state = make_state();
        register_test_worker(&state, "w1", 1).await;

        let completed_id = submit_job(State(state.clone()), Json(submit_request(500, 30)))
            .await
            .unwrap()
            .0
            .job_id;
        claim_job(State(state.clone()), Path("w1".into()))
            .await
            .unwrap();
        let _ = complete_job(
            State(state.clone()),
            Path(completed_id),
            Json(CompleteJobRequest {
                worker_id: "w1".into(),
                output_hash: "first".into(),
                duration_ms: 1.0,
            }),
        )
        .await
        .unwrap();

        let timed_out_id = submit_job(State(state.clone()), Json(submit_request(700, 1)))
            .await
            .unwrap()
            .0
            .job_id;
        claim_job(State(state.clone()), Path("w1".into()))
            .await
            .unwrap();
        {
            let mut sched = state.scheduler.lock().unwrap();
            // Tests can age the assignment without sleeping or exposing a
            // production-only clock override.
            let job = sched.get_job_mut_for_test(&timed_out_id).unwrap();
            job.assigned_at = Some(chrono::Utc::now() - chrono::Duration::seconds(2));
        }

        register_test_worker(&state, "w1", 1).await;
        let sched = state.scheduler.lock().unwrap();
        assert_eq!(
            sched.get_job(&timed_out_id).unwrap().status,
            NclJobStatus::Failed
        );
        let worker = sched.worker("w1").unwrap();
        assert_eq!(worker.active_jobs, 0);
        assert_eq!(worker.total_completed, 1);
        assert_eq!(worker.total_earned, 500);
    }

    #[tokio::test]
    async fn test_persistent_terminal_history_is_capped() {
        let store = JobStore::in_memory().unwrap();
        let state = NclAppState::persistent(
            JobScheduler::new(2),
            ReputationRegistry::new(),
            store.clone(),
        );
        register_test_worker(&state, "w1", 1).await;

        for _ in 0..6 {
            let job_id = submit_job(State(state.clone()), Json(submit_request(1_000, 30)))
                .await
                .unwrap()
                .0
                .job_id;
            claim_job(State(state.clone()), Path("w1".into()))
                .await
                .unwrap();
            let _ = complete_job(
                State(state.clone()),
                Path(job_id),
                Json(CompleteJobRequest {
                    worker_id: "w1".into(),
                    output_hash: "out".into(),
                    duration_ms: 1.0,
                }),
            )
            .await
            .unwrap();
            assert!(store.count(None).unwrap() <= 2);
        }
        assert_eq!(store.count(None).unwrap(), 2);
    }
}
