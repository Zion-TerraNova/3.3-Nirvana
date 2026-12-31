//! Broadcast convergence tracker for pool-submitted transactions.
//!
//! Node mempools are node-local with no peer relay: `L1Endpoints::call_all`
//! fans each submit out to every configured node, but a node that rejects
//! (stale UTXO view, transient sync lag) never sees the tx again — and
//! block templates built from that node's mempool never include it. The
//! 2026-11-22 incident left ~222 M ZION of payout inputs hidden in one
//! node's mempool for hours while `getUtxos` reported ~12 M ZION.
//!
//! `BroadcastTracker` records every accepted `submitUtxoTransaction`
//! payload; a background relay loop periodically probes each node's
//! `getMempoolTransactions` and re-submits the tx ONLY to the nodes
//! missing it, until the tx confirms (leaves every mempool) or the
//! tracking window expires. Re-submitting the identical tx is
//! idempotent: nodes dedupe by hash and the txid never changes.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use tracing::{debug, info, warn};

use crate::rpc_client::{attempt_timeout, L1Endpoints};

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(default)
}

/// How often the relay loop probes node mempools.
fn tick_secs() -> u64 {
    env_u64("ZION_BROADCAST_TICK_SECS", 60).max(5)
}

/// Minimum interval between re-submits of the same tx to the same node.
fn rebroadcast_secs() -> u64 {
    env_u64("ZION_BROADCAST_REBROADCAST_SECS", 120).max(tick_secs())
}

/// How long a tx is tracked for convergence. Past this the deferred /
/// resurrect path owns the payout — the tx may still confirm on its own.
fn window_secs() -> u64 {
    env_u64("ZION_BROADCAST_WINDOW_SECS", 6 * 60 * 60)
}

/// How long a tx may be absent from EVERY responding mempool before the
/// tracker assumes it confirmed (mined) or died and stops tracking it.
/// ~15 min ≈ 36 blocks — far longer than the 1–2 blocks a converged tx
/// needs, short enough to bound dead-tx churn.
fn absent_evict_secs() -> u64 {
    env_u64("ZION_BROADCAST_ABSENT_EVICT_SECS", 15 * 60)
}

/// Per-transaction convergence state. The map key is the txid.
struct PendingBroadcast {
    /// Full `submitUtxoTransaction` JSON-RPC payload, reused verbatim.
    payload: Value,
    first_seen: u64,
    last_submit: u64,
    /// First time the tx was observed missing from every responding
    /// mempool. `None` while present anywhere. Used to evict txs that
    /// already confirmed (they leave all mempools when mined).
    absent_since: Option<u64>,
}

/// Shared registry of submitted-but-unconfirmed transactions.
#[derive(Default)]
pub struct BroadcastTracker {
    inner: Mutex<HashMap<String, PendingBroadcast>>,
}

impl BroadcastTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record an accepted submit for convergence tracking. Safe to call
    /// repeatedly for the same txid — the entry is refreshed.
    pub fn track(&self, tx_id: impl Into<String>, payload: Value) {
        let tx_id = tx_id.into();
        let now = now_unix();
        self.inner
            .lock()
            .expect("broadcast tracker poisoned")
            .insert(
                tx_id,
                PendingBroadcast {
                    payload,
                    first_seen: now,
                    last_submit: now,
                    absent_since: None,
                },
            );
    }

    /// Number of tracked transactions (tests/metrics).
    pub fn len(&self) -> usize {
        self.inner.lock().expect("broadcast tracker poisoned").len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// One reconciliation pass: probe every endpoint's mempool once,
    /// update presence/absence bookkeeping, and re-submit each tracked
    /// tx to the endpoints missing it (rate-limited per tx).
    async fn reconcile(&self, endpoints: &L1Endpoints) {
        let now = now_unix();
        let window = window_secs();
        let absent_evict = absent_evict_secs();
        let rebroadcast = rebroadcast_secs();

        // Snapshot the tracked txids; presence bookkeeping mutates the
        // map afterwards under a fresh lock.
        let txids: Vec<String> = {
            let map = self.inner.lock().expect("broadcast tracker poisoned");
            if map.is_empty() {
                return;
            }
            map.keys().cloned().collect()
        };

        // One mempool probe per endpoint covers ALL tracked txs — the
        // per-tx resubmit decision below is pure set membership.
        let mempool_sets = endpoints.mempool_txids_all().await;

        for tx_id in txids {
            // Per-endpoint status for this tx.
            let mut submit_targets: Vec<usize> = Vec::new();
            let mut responded_total = 0usize;
            let mut responded_has = false;
            for (idx, set) in mempool_sets.iter().enumerate() {
                match set {
                    Some(ids) => {
                        responded_total += 1;
                        if ids.contains(&tx_id) {
                            responded_has = true;
                        } else {
                            submit_targets.push(idx);
                        }
                    }
                    // Endpoint unreachable — resubmit is idempotent and
                    // costs one bounded attempt; include it as a target.
                    None => submit_targets.push(idx),
                }
            }
            let all_responded_lack = responded_total > 0 && !responded_has;

            // Update bookkeeping + decide eviction under one lock.
            let (payload, due) = {
                let mut map = self.inner.lock().expect("broadcast tracker poisoned");
                let Some(entry) = map.get_mut(&tx_id) else {
                    continue;
                };
                if now.saturating_sub(entry.first_seen) > window {
                    map.remove(&tx_id);
                    warn!(
                        tx_id = %tx_id,
                        "broadcast tracking window expired — deferred/resurrect path owns it"
                    );
                    continue;
                }
                if all_responded_lack {
                    let since = *entry.absent_since.get_or_insert(now);
                    if now.saturating_sub(since) > absent_evict {
                        map.remove(&tx_id);
                        info!(
                            tx_id = %tx_id,
                            "tx absent from all mempools — confirmed or dead, stop tracking"
                        );
                        continue;
                    }
                } else {
                    entry.absent_since = None;
                }
                let due = now.saturating_sub(entry.last_submit) >= rebroadcast
                    && !submit_targets.is_empty();
                (entry.payload.clone(), due)
            };

            if !due {
                continue;
            }

            // Re-submit ONLY to the endpoints missing the tx. Parallel
            // per-endpoint attempts; each is bounded by attempt_timeout.
            let timeout = attempt_timeout();
            let mut set = tokio::task::JoinSet::new();
            for idx in submit_targets {
                let this = endpoints.clone();
                let req = payload.clone();
                set.spawn(async move { (idx, this.call_addr(idx, &req, timeout).await) });
            }
            let (mut accepted, mut rejected, mut failed) = (0usize, 0usize, 0usize);
            while let Some(joined) = set.join_next().await {
                match joined {
                    Ok((_, Ok(resp))) => {
                        let is_reject = resp.get("error").is_some_and(|e| !e.is_null())
                            || resp
                                .get("result")
                                .and_then(|r| r.get("accepted"))
                                .and_then(|a| a.as_bool())
                                == Some(false);
                        if is_reject {
                            rejected += 1;
                        } else {
                            accepted += 1;
                        }
                    }
                    _ => failed += 1,
                }
            }
            debug!(
                tx_id = %tx_id,
                accepted, rejected, failed,
                "broadcast rebroadcast attempted"
            );

            let mut map = self.inner.lock().expect("broadcast tracker poisoned");
            if let Some(entry) = map.get_mut(&tx_id) {
                entry.last_submit = now;
            }
        }
    }
}

/// Background relay loop: every `ZION_BROADCAST_TICK_SECS` (default 60)
/// probe node mempools and re-submit tracked txs to nodes missing them.
/// Runs until the runtime is cancelled. Returns immediately when no
/// L1 RPC is configured — there is nothing to relay to.
pub async fn relay_loop(rpc_url: String, tracker: Arc<BroadcastTracker>) {
    if rpc_url.trim().is_empty() {
        return;
    }
    let mut tick = tokio::time::interval(Duration::from_secs(tick_secs()));
    loop {
        tick.tick().await;
        if tracker.is_empty() {
            continue;
        }
        let endpoints = match L1Endpoints::from_urls(&rpc_url) {
            Some(e) => e,
            None => {
                warn!("broadcast relay: invalid L1 RPC URL '{}'", rpc_url);
                continue;
            }
        };
        tracker.reconcile(&endpoints).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn track_and_len() {
        let t = BroadcastTracker::new();
        assert!(t.is_empty());
        t.track("aa".to_string(), serde_json::json!({"x": 1}));
        t.track("bb".to_string(), serde_json::json!({"x": 2}));
        assert_eq!(t.len(), 2);
        // Re-tracking refreshes rather than duplicating.
        t.track("aa".to_string(), serde_json::json!({"x": 3}));
        assert_eq!(t.len(), 2);
    }
}
