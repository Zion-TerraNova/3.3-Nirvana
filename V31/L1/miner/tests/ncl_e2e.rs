//! E2E: miner ↔ NCL (opt-in spike) proti **reálnému** axum serveru.
//!
//! Ověřuje celý řetěz, který dřív v kódu neexistoval (`V33_GAP_ANALYSIS.md`
//! §N3 „miner nemá žádnou referenci na NCL"):
//!
//! 1. server založí frontu a přijme job přes `POST /jobs`,
//! 2. miner se zaregistruje pod **svým** id (`POST /workers` s `id`),
//! 3. miner si job vyzvedne (`GET /jobs/next/:worker_id`),
//! 4. spočítá `blake3(input_hash)` a nahlásí `POST /jobs/:id/complete`,
//! 5. job skončí `Completed` s tím správným `output_hash`.
//!
//! Test záměrně netestuje odměny — spike žádnou payout cestu nemá.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::Json;
use zion_ncl::api::{create_router, NclAppState};
use zion_ncl::{JobScheduler, ReputationRegistry};

/// Jak dlouho čekat, než se job dokončí (poll 250 ms × 60 = 15 s strop).
const WAIT_STEPS: usize = 60;
const WAIT_STEP: Duration = Duration::from_millis(250);

#[tokio::test]
async fn miner_claims_job_and_reports_completion() {
    // ── server ────────────────────────────────────────────────────────
    let state = NclAppState::ephemeral(JobScheduler::new(100), ReputationRegistry::new());
    let app = create_router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral port");
    let addr = listener.local_addr().expect("local addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    // ── job do fronty (přes veřejné API, jako to dělá submitter) ───────
    let submit = client
        .post(format!("{base}/jobs"))
        .json(&serde_json::json!({
            "submitter": "zion1user",
            "model_id": "spike-model",
            "backend": "Custom",
            "input_hash": "abc123",
            "reward_flowers": 1000,
            "max_duration_secs": 30
        }))
        .send()
        .await
        .expect("POST /jobs");
    assert!(submit.status().is_success(), "submit: {}", submit.status());
    let job_id = submit
        .json::<serde_json::Value>()
        .await
        .expect("submit json")["job_id"]
        .as_str()
        .expect("job_id")
        .to_string();

    // ── miner loop ────────────────────────────────────────────────────
    let config = zion_miner::ncl::NclConfig {
        url: base.clone(),
        worker_id: "miner-e2e".into(),
        address: "zion1miner".into(),
        backends: vec!["custom".into()],
        max_concurrent: 1,
        poll: Duration::from_millis(250),
        http_timeout: Duration::from_millis(2000),
    };
    tokio::spawn(zion_miner::ncl::run_loop(config));

    // ── čekej na dokončení ────────────────────────────────────────────
    let expected = blake3::hash(b"abc123").to_hex().to_string();
    let mut final_status = String::new();
    let mut output_hash = String::new();
    let mut worker_seen = false;

    for _ in 0..WAIT_STEPS {
        tokio::time::sleep(WAIT_STEP).await;
        let job = client
            .get(format!("{base}/jobs/{job_id}"))
            .send()
            .await
            .expect("GET /jobs/:id")
            .json::<serde_json::Value>()
            .await
            .expect("job json");

        final_status = job["status"].as_str().unwrap_or_default().to_string();
        output_hash = job["output_hash"].as_str().unwrap_or_default().to_string();
        if job["worker_id"].as_str() == Some("miner-e2e") {
            worker_seen = true;
        }
        if final_status == "Completed" {
            break;
        }
    }

    assert!(
        worker_seen,
        "job nepřevzal miner pod svým id (worker_id v jobu chybí)"
    );
    assert_eq!(final_status, "Completed", "job nedoběhl do Completed");
    assert_eq!(
        output_hash, expected,
        "output_hash neodpovídá blake3(input_hash)"
    );

    // Worker si po dokončení uvolnil kapacitu → další poll vrací 204.
    let empty = client
        .get(format!("{base}/jobs/next/miner-e2e"))
        .send()
        .await
        .expect("GET /jobs/next");
    assert_eq!(empty.status().as_u16(), 204, "prázdná fronta = 204");
}

/// N6-3 pilot: job s `input_hash` = blake3(ncl-pilot-spec-v1.txt) musí
/// projít **vědeckou** cestou — output_hash = blake3(kanonický JSON
/// výsledků scanu), ne placeholder `blake3(input_hash)`.
#[tokio::test]
async fn miner_computes_science_spec_job() {
    let spec_hash =
        zion_miner::ncl_science::spec_input_hash("alcubierre-ekam-scan").expect("známý pilot spec");
    let expected_output = zion_miner::ncl_science::compute_science_output(&spec_hash)
        .expect("science output pro spec hash");
    let placeholder = blake3::hash(spec_hash.as_bytes()).to_hex().to_string();
    assert_ne!(
        expected_output, placeholder,
        "science output se nesmí rovnat placeholderu"
    );

    // ── server ────────────────────────────────────────────────────────
    let state = NclAppState::ephemeral(JobScheduler::new(100), ReputationRegistry::new());
    let app = create_router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral port");
    let addr = listener.local_addr().expect("local addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    // ── science job do fronty ─────────────────────────────────────────
    let submit = client
        .post(format!("{base}/jobs"))
        .json(&serde_json::json!({
            "submitter": "desci-pilot",
            "model_id": "alcubierre-ekam-scan",
            "backend": "Custom",
            "task_type": "Custom",
            "input_hash": spec_hash,
            "reward_flowers": 0,
            "max_duration_secs": 120
        }))
        .send()
        .await
        .expect("POST /jobs");
    assert!(submit.status().is_success(), "submit: {}", submit.status());
    let job_id = submit
        .json::<serde_json::Value>()
        .await
        .expect("submit json")["job_id"]
        .as_str()
        .expect("job_id")
        .to_string();

    // ── miner loop (delší timeout — kernel je ~sekundy v debug) ───────
    let config = zion_miner::ncl::NclConfig {
        url: base.clone(),
        worker_id: "miner-science-e2e".into(),
        address: "zion1science".into(),
        backends: vec!["custom".into()],
        max_concurrent: 1,
        poll: Duration::from_millis(250),
        http_timeout: Duration::from_millis(5000),
    };
    tokio::spawn(zion_miner::ncl::run_loop(config));

    // ── čekej na dokončení ────────────────────────────────────────────
    let mut final_status = String::new();
    let mut output_hash = String::new();
    for _ in 0..WAIT_STEPS {
        tokio::time::sleep(WAIT_STEP).await;
        let job = client
            .get(format!("{base}/jobs/{job_id}"))
            .send()
            .await
            .expect("GET /jobs/:id")
            .json::<serde_json::Value>()
            .await
            .expect("job json");

        final_status = job["status"].as_str().unwrap_or_default().to_string();
        output_hash = job["output_hash"].as_str().unwrap_or_default().to_string();
        if final_status == "Completed" {
            break;
        }
    }

    assert_eq!(
        final_status, "Completed",
        "science job nedoběhl do Completed"
    );
    assert_eq!(
        output_hash, expected_output,
        "output_hash neodpovídá blake3(kanonického výsledku specu)"
    );
    assert_ne!(
        output_hash, placeholder,
        "miner šel placeholder cestou místo science kernelu"
    );
}

/// Concurrency: `ZION_NCL_MAX_CONCURRENT` must actually run that many claim
/// loops, not just advertise the number. The mock NCL server delays every
/// `complete` by 200 ms and records the in-flight peak, so a sequential loop
/// can never exceed 1.
#[tokio::test]
async fn run_loop_uses_max_concurrent_loops() {
    const JOBS: usize = 3;

    let in_flight = Arc::new(AtomicUsize::new(0));
    let max_in_flight = Arc::new(AtomicUsize::new(0));
    let completed = Arc::new(AtomicUsize::new(0));
    let next_job = Arc::new(AtomicUsize::new(0));

    let claim_state = next_job.clone();
    let claim_route = get(move || {
        let next_job = claim_state.clone();
        async move {
            let n = next_job.fetch_add(1, Ordering::SeqCst);
            if n < JOBS {
                (
                    StatusCode::OK,
                    Json(serde_json::json!({
                        "id": format!("job-{n}"),
                        "input_hash": format!("input-{n}"),
                        "reward_flowers": 1000,
                        // Not a science spec hash → placeholder blake3 path.
                        "timeout_ms": 5000,
                    })),
                )
                    .into_response()
            } else {
                StatusCode::NO_CONTENT.into_response()
            }
        }
    });

    let inflight_state = in_flight.clone();
    let peak_state = max_in_flight.clone();
    let done_state = completed.clone();
    let complete_route = post(move || {
        let in_flight = inflight_state.clone();
        let max_in_flight = peak_state.clone();
        let completed = done_state.clone();
        async move {
            let now = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            max_in_flight.fetch_max(now, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(200)).await;
            in_flight.fetch_sub(1, Ordering::SeqCst);
            completed.fetch_add(1, Ordering::SeqCst);
            (StatusCode::OK, Json(serde_json::json!({"ok": true}))).into_response()
        }
    });

    let app = axum::Router::new()
        .route("/workers", post(|| async { StatusCode::OK }))
        .route("/jobs/next/:worker_id", claim_route)
        .route("/jobs/:id/complete", complete_route);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral port");
    let addr = listener.local_addr().expect("local addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let config = zion_miner::ncl::NclConfig {
        url: format!("http://{addr}"),
        worker_id: "miner-concurrent-e2e".into(),
        address: "zion1concurrent".into(),
        backends: vec!["custom".into()],
        max_concurrent: JOBS,
        poll: Duration::from_millis(10),
        http_timeout: Duration::from_millis(2000),
    };
    tokio::spawn(zion_miner::ncl::run_loop(config));

    let mut peak = 0;
    for _ in 0..100 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        peak = max_in_flight.load(Ordering::SeqCst);
        if peak >= JOBS && completed.load(Ordering::SeqCst) >= JOBS {
            break;
        }
    }

    assert_eq!(
        completed.load(Ordering::SeqCst),
        JOBS,
        "ne všechny joby doběhly (peak in-flight {peak})"
    );
    assert_eq!(
        peak, JOBS,
        "max_concurrent={JOBS}, ale nejvíc souběžných jobů bylo {peak} — loop je sériový"
    );
}
