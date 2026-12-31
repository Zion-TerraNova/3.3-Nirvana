//! Dedicated NCL worker daemon — the marketplace needs a consumer.
//!
//! `ncl-worker` runs **only** the miner's NCL loop (no PoW, no GPU):
//! register → poll `GET /jobs/next/:id` → claim → compute → complete.
//! It exists so NCL jobs finish without running a full miner, and so the
//! Maestro `/v2/ncl/jobs` path can be verified end-to-end in production.
//!
//! **No reward path.** `reward_flowers` is only logged; the process holds no
//! key and signs nothing (see `miner::ncl` module docs).
//!
//! Env (all optional except the first):
//!
//! | Proměnná | Default | Význam |
//! |---|---|---|
//! | `ZION_NCL_ENABLED` | — | `1`/`true`/`yes`/`on` (jinak proces skončí s 2) |
//! | `ZION_NCL_URL` | `http://127.0.0.1:8098` | NCL API |
//! | `ZION_NCL_WORKER_ID` | `miner-<address>` | stabilní id |
//! | `ZION_NCL_BACKENDS` | `custom` | čárkou oddělený seznam |
//! | `ZION_NCL_POLL_MS` | `3000` | interval dotazu |
//! | `ZION_NCL_TIMEOUT_MS` | `5000` | HTTP timeout |

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_target(false)
        .init();

    let Some(config) = zion_miner::ncl::NclConfig::from_env() else {
        eprintln!("ncl-worker: ZION_NCL_ENABLED is not set (1/true/yes/on) — nothing to do");
        std::process::exit(2);
    };

    tracing::info!(
        url = %config.url,
        worker_id = %config.worker_id,
        backends = ?config.backends,
        poll_ms = config.poll.as_millis() as u64,
        "ncl-worker start (no reward path, no mining)"
    );

    zion_miner::ncl::run_loop(config).await;
}
