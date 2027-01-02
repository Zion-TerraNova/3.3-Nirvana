//! Deferred payout queue + payout confirmation tracking + fee payout sweep.
//!
//! Ports `DeferredPayout`, `check_tx_on_chain`, `get_chain_height`,
//! `execute_fee_payout`, `fee_payout_recipients`, and the deferred payout
//! background processor from the V3 pool server
//! (`archive/V3/L1/pool/src/bin/server.rs`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::anyhow;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::{info, warn};

use crate::store::{PayoutRow, ShareStore};
use crate::v3_pplns::PayoutEntry;

// ── DeferredPayout ─────────────────────────────────────────────────

/// A batch of payouts that failed to execute immediately (usually because
/// the pool wallet balance hasn't been credited yet by the node).
/// Retried periodically until success or max retries exceeded.
/// `queued_at_unix` replaces the old runtime-only `Instant` so the entry
/// survives the durable-queue sidecar round-trip (4.B3).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeferredPayout {
    pub payouts: Vec<PayoutEntry>,
    pub height: u64,
    pub queued_at_unix: u64,
    pub retry_count: u32,
}

pub type DeferredPayoutQueue = Arc<Mutex<Vec<DeferredPayout>>>;

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Persist the deferred queue to `<state_path>.deferred.json` using the
/// same tmp+fsync+rename+dir-fsync discipline as the payout ledger —
/// without it, a restart silently drops payouts that were already
/// drained out of `pending_payouts` (4.B3).
pub fn persist_deferred_queue(
    queue: &DeferredPayoutQueue,
    path: &std::path::Path,
) -> std::io::Result<()> {
    let snapshot: Vec<DeferredPayout> = queue.lock().unwrap().clone();
    let tmp = path.with_extension("deferred.json.tmp");
    let body = serde_json::to_vec(&snapshot).map_err(std::io::Error::other)?;
    {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(&body)?;
        f.flush()?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    #[cfg(unix)]
    {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| std::path::Path::new("."));
        std::fs::File::open(parent)?.sync_all()?;
    }
    Ok(())
}

/// Load the persisted deferred queue. Missing file = empty (first run);
/// corrupt file = quarantined to `<path>.corrupt-<unix>` and the error
/// propagates — same fail-closed policy as the payout ledger (a silent
/// empty start would permanently drop deferred payouts).
pub fn load_deferred_queue(path: &std::path::Path) -> std::io::Result<Vec<DeferredPayout>> {
    match std::fs::read(path) {
        Ok(bytes) => match serde_json::from_slice::<Vec<DeferredPayout>>(&bytes) {
            Ok(v) => Ok(v),
            Err(e) => {
                let quarantine = path.with_extension(format!("corrupt-{}", now_unix()));
                let _ = std::fs::rename(path, &quarantine);
                Err(std::io::Error::other(format!(
                    "deferred queue corrupt (quarantined to {}): {e}",
                    quarantine.display()
                )))
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

/// Configuration for the deferred payout processor.
#[derive(Debug, Clone)]
pub struct DeferredPayoutConfig {
    pub max_retries: u32,
    pub retry_interval: Duration,
    /// Slow backoff once `max_retries` fast attempts are exhausted (P0-A6).
    pub park_retry_interval: Duration,
}

impl Default for DeferredPayoutConfig {
    fn default() -> Self {
        Self {
            max_retries: 300,
            retry_interval: Duration::from_secs(2),
            park_retry_interval: Duration::from_secs(60),
        }
    }
}

impl DeferredPayoutConfig {
    pub fn from_env() -> Self {
        Self {
            max_retries: std::env::var("ZION_PAYOUT_MAX_RETRIES")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(300),
            retry_interval: Duration::from_millis(
                std::env::var("ZION_PAYOUT_RETRY_INTERVAL_MS")
                    .ok()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(2000),
            ),
            park_retry_interval: Duration::from_millis(
                std::env::var("ZION_PAYOUT_PARK_INTERVAL_MS")
                    .ok()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(60_000),
            ),
        }
    }
}

/// Handle an exhausted fast-retry budget WITHOUT deleting the miner's claim
/// (P0-A6). Keeps the head entry in the queue with a capped `retry_count`,
/// persists the queue, and lets the caller notify once on the transition to
/// parked mode. The parked entry is retried indefinitely on `park_retry_interval`.
pub(crate) fn handle_retry_exhaustion(
    queue: &DeferredPayoutQueue,
    max_retries: u32,
    persist_path: Option<&std::path::Path>,
    notify: impl FnOnce(u64, usize, u64),
) {
    let (height, miners, total) = {
        let mut guard = queue.lock().unwrap();
        let Some(head) = guard.first_mut() else {
            return;
        };
        head.retry_count = max_retries.saturating_add(1);
        (
            head.height,
            head.payouts.len(),
            head.payouts.iter().map(|p| p.amount).sum(),
        )
    };
    warn!(
        "payout_deferred_parked height={} miners={} flowers={} reason=fast_retries_exhausted (claim retained, slow backoff)",
        height,
        miners,
        total
    );
    notify(height, miners, total);
    if let Some(path) = persist_path {
        if let Err(e) = persist_deferred_queue(queue, path) {
            warn!("deferred queue persist failed {}: {}", path.display(), e);
        }
    }
}

/// Push a batch of failed payouts onto the deferred queue. When
/// `persist_path` is set the new queue state is written durably before
/// returning — enqueue callers have already drained the source queue,
/// so losing the entry on restart is a permanent payout loss (4.B3).
pub fn enqueue_deferred(
    queue: &DeferredPayoutQueue,
    payouts: Vec<PayoutEntry>,
    height: u64,
    persist_path: Option<&std::path::Path>,
) {
    let count = payouts.len();
    let entry = DeferredPayout {
        payouts,
        height,
        queued_at_unix: now_unix(),
        retry_count: 0,
    };
    queue.lock().unwrap().push(entry);
    if let Some(path) = persist_path {
        if let Err(e) = persist_deferred_queue(queue, path) {
            warn!("deferred queue persist failed {}: {}", path.display(), e);
        }
    }
    info!("payout_deferred_queued height={} miners={}", height, count);
}

// ── Chain query helpers ────────────────────────────────────────────

/// Build a JSON-RPC request value.
fn rpc_request(method: &str, params: serde_json::Value) -> serde_json::Value {
    json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": method,
        "params": params,
    })
}

/// First 20 characters of a tx id for logs — char-boundary safe
/// (`&tx_id[..20]` panics on multi-byte input).
fn short_tx_id(tx_id: &str) -> String {
    tx_id.chars().take(20).collect()
}

/// Parse a `submitUtxoTransaction` RPC envelope and return the accepted
/// tx_id.
///
/// `L1Endpoints::call` surfaces the raw envelope — a JSON-RPC `error`
/// field still arrives as `Ok`, so it must be rejected here explicitly.
/// Both `execute_fee_payout` and the deferred-payout processor share this
/// parser so a rejected or malformed submit can never be mistaken for a
/// paid-out batch.
///
/// Accepted forms:
/// * `{"result": {"accepted": true, "tx_id": "<hex>"}}` — canonical
/// * `{"result": "<tx_id>"}` — legacy bare-string success
///
/// Everything else is an error: a non-null `error` (even alongside a
/// `result`), a missing/null `result`, an object without an explicit
/// `accepted: true`, or a missing/wrong-type/blank `tx_id`.
pub fn parse_payout_submit_response(resp: &Value) -> anyhow::Result<String> {
    if let Some(err) = resp.get("error").filter(|e| !e.is_null()) {
        return Err(anyhow!("payout submit rejected by node: {err}"));
    }
    let result = resp
        .get("result")
        .filter(|r| !r.is_null())
        .ok_or_else(|| anyhow!("payout submit returned no result: {resp}"))?;

    // Legacy form: the node returns the tx id as a bare string.
    if let Some(tx_id) = result.as_str() {
        let tx_id = tx_id.trim();
        if tx_id.is_empty() {
            return Err(anyhow!("payout submit returned an empty tx_id"));
        }
        return Ok(tx_id.to_string());
    }

    // Canonical form: an object that explicitly accepted the tx.
    if result.get("accepted").and_then(|v| v.as_bool()) != Some(true) {
        let reason = result
            .get("reason")
            .and_then(|v| v.as_str())
            .unwrap_or("no reason given");
        return Err(anyhow!("payout submit not accepted: {reason}"));
    }
    let tx_id = result
        .get("tx_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("payout submit accepted but has no tx_id: {resp}"))?;
    Ok(tx_id.to_string())
}

/// Inclusion height + block hash from a `getTransaction` `result`.
///
/// Only a `confirmed: true` record with a positive `block_height` counts
/// as chain evidence (v3_rpc sets `confirmed`; a missing/false/non-bool
/// flag means the node is not attesting inclusion).
fn parse_tx_inclusion(result: &Value) -> Option<(u64, String)> {
    if result.get("confirmed").and_then(|v| v.as_bool()) != Some(true) {
        return None;
    }
    let height = result
        .get("block_height")
        .and_then(|v| v.as_u64())
        .filter(|h| *h > 0)?;
    let block_hash = result
        .get("block_hash")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    Some((height, block_hash))
}

/// Check if a transaction is on-chain.
///
/// Returns the block height and block hash (hex) only when the node
/// reports the transaction as `confirmed` at a positive `block_height`.
/// The response is read from the JSON-RPC `result` envelope.
pub async fn check_tx_on_chain(
    rpc_addr: &str,
    tx_id: &str,
) -> anyhow::Result<Option<(u64, String)>> {
    let eps = crate::rpc_client::L1Endpoints::from_urls(rpc_addr)
        .ok_or_else(|| anyhow::anyhow!("invalid L1 RPC URL: {}", rpc_addr))?;
    let resp = eps
        .call(&rpc_request("getTransaction", json!({ "txid": tx_id })))
        .await?;

    let result = resp.get("result").cloned().unwrap_or(Value::Null);
    Ok(parse_tx_inclusion(&result))
}

/// Get the current chain height from the node.
pub async fn get_chain_height(rpc_addr: &str) -> anyhow::Result<u64> {
    let eps = crate::rpc_client::L1Endpoints::from_urls(rpc_addr)
        .ok_or_else(|| anyhow::anyhow!("invalid L1 RPC URL: {}", rpc_addr))?;
    let result = eps.call(&rpc_request("getChainInfo", json!([]))).await?;

    result
        .get("result")
        .and_then(|r| {
            r.get("native_chain_height")
                .and_then(|v| v.as_u64())
                .or_else(|| r.get("chain_height").and_then(|v| v.as_u64()))
        })
        .ok_or_else(|| anyhow::anyhow!("missing chain_height in getChainInfo response"))
}

/// Get the network difficulty at the current tip.
pub async fn get_chain_difficulty(rpc_addr: &str) -> u64 {
    let height = match get_chain_height(rpc_addr).await {
        Ok(h) => h,
        Err(_) => return 0,
    };
    let eps = match crate::rpc_client::L1Endpoints::from_urls(rpc_addr) {
        Some(e) => e,
        None => return 0,
    };
    let block = match eps
        .call(&rpc_request(
            "getBlockByHeight",
            json!({ "height": height }),
        ))
        .await
    {
        Ok(b) => b,
        Err(_) => return 0,
    };
    block
        .get("result")
        .and_then(|r| r.get("difficulty"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0)
}

// ── Fee payout ─────────────────────────────────────────────────────

/// Fee payout recipient (humanitarian / issobella / pool fee).
#[derive(Debug, Clone)]
pub struct FeePayoutRecipient {
    pub address: String,
    pub amount: u64,
}

/// Build the list of fee payout recipients from the fee splits.
pub fn fee_payout_recipients(
    humanitarian: u64,
    issobella: u64,
    pool_fee: u64,
    humanitarian_wallet: &str,
    issobella_wallet: &str,
    pool_fee_wallet: &str,
) -> Vec<FeePayoutRecipient> {
    let mut recipients = Vec::new();
    if humanitarian > 0 && !humanitarian_wallet.is_empty() {
        recipients.push(FeePayoutRecipient {
            address: humanitarian_wallet.to_string(),
            amount: humanitarian,
        });
    }
    if issobella > 0 && !issobella_wallet.is_empty() {
        recipients.push(FeePayoutRecipient {
            address: issobella_wallet.to_string(),
            amount: issobella,
        });
    }
    if pool_fee > 0 && !pool_fee_wallet.is_empty() {
        recipients.push(FeePayoutRecipient {
            address: pool_fee_wallet.to_string(),
            amount: pool_fee,
        });
    }
    recipients
}

/// Compute a consensus-valid fee for a payout batch, including hybrid input
/// witness bytes (QZION source) and `0x02` output script surcharges for
/// hybrid recipients. Mirrors the build-time fee formula in `v31_wallet`.
fn payout_batch_fee(
    recipients: &[zion_core::v31_wallet::BatchRecipient],
    utxos: &[zion_core::v31_wallet::SpendableUtxo],
    hybrid_key: Option<&zion_core::pqc::HybridKeypair>,
) -> anyhow::Result<u64> {
    let total: u64 = recipients.iter().map(|r| r.amount).sum();
    if total == 0 {
        return Err(anyhow!("empty fee payout batch"));
    }
    let hybrid_recipients = recipients
        .iter()
        .filter(|r| r.address.starts_with("zpq1"))
        .count();
    let base_size = zion_core::fee::estimate_tx_size(utxos.len(), recipients.len() + 1);
    let size_bytes = if let Some(key) = hybrid_key {
        let witness_len = key.public_key().len()
            + match key.scheme() {
                zion_core::pqc::Scheme::MlDsa65 => 3_309,
                zion_core::pqc::Scheme::MlDsa87 => 4_627,
            }
            + 70;
        base_size + utxos.len() * witness_len + (hybrid_recipients + 1) * 39
    } else {
        // Legacy source: legacy change output is free; only hybrid recipients
        // carry the 6 B v2 envelope + 33 B commitment script.
        base_size + hybrid_recipients * 39
    };
    let fee = zion_core::fee::minimum_fee_for_size(size_bytes);
    let max_fee = (total as f64 * 0.10) as u64;
    if fee > max_fee {
        return Err(anyhow!(
            "required fee {fee} exceeds 10% cap {max_fee} (total {total} flowers)"
        ));
    }
    Ok(fee)
}

/// Build a payout batch tx for either a legacy Ed25519 wallet or a QZION
/// mainnet ML-DSA-65 hybrid wallet. The wallet prefix is authoritative:
/// hybrid wallets fail closed without a matching hybrid keypair.
fn build_deferred_batch(
    wallet: &str,
    recipients: &[zion_core::v31_wallet::BatchRecipient],
    utxos: &[zion_core::v31_wallet::SpendableUtxo],
    legacy_key: Option<&ed25519_dalek::SigningKey>,
    hybrid_key: Option<&zion_core::pqc::HybridKeypair>,
) -> anyhow::Result<zion_core::v31_wallet::BuildResult> {
    let fee = payout_batch_fee(recipients, utxos, hybrid_key)?;
    if wallet.starts_with("zpq1") {
        let key = hybrid_key.ok_or_else(|| {
            anyhow!("zpq1 wallet requires hybrid keypair (ZION_POOL_WALLET_MNEMONIC)")
        })?;
        let derived = key.address(zion_core::pqc::Network::Mainnet);
        if derived != wallet {
            return Err(anyhow!(
                "hybrid keypair derives {derived}, not configured wallet {wallet}"
            ));
        }
        zion_core::v31_wallet::build_hybrid_batch_payout(
            key,
            zion_core::pqc::Network::Mainnet,
            recipients,
            fee,
            utxos,
        )
        .map_err(|e| anyhow!("failed to build hybrid payout tx: {e}"))
    } else {
        let key = legacy_key.ok_or_else(|| anyhow!("legacy wallet requires signing_key_hex"))?;
        zion_core::v31_wallet::build_batch_payout(key, wallet, recipients, fee, utxos)
            .map_err(|e| anyhow!("failed to build payout tx: {e}"))
    }
}

async fn execute_fee_payout_with(
    rpc_addr: &str,
    pool_wallet: &str,
    legacy_key: Option<&ed25519_dalek::SigningKey>,
    hybrid_key: Option<&zion_core::pqc::HybridKeypair>,
    recipients: &[FeePayoutRecipient],
    height: u64,
    broadcast_tracker: Option<Arc<crate::broadcast::BroadcastTracker>>,
) -> anyhow::Result<String> {
    if recipients.is_empty() {
        return Err(anyhow!("no fee recipients"));
    }

    // Fetch UTXOs
    let utxos = fetch_pool_utxos(rpc_addr, pool_wallet).await?;
    if utxos.is_empty() {
        return Err(anyhow!(
            "pool payout wallet {} has no spendable UTXOs for fee payout",
            pool_wallet,
        ));
    }

    // Build batch recipients
    use zion_core::v31_wallet::BatchRecipient;
    let batch: Vec<BatchRecipient> = recipients
        .iter()
        .map(|r| BatchRecipient {
            address: r.address.clone(),
            amount: r.amount,
        })
        .collect();

    let result = build_deferred_batch(pool_wallet, &batch, &utxos, legacy_key, hybrid_key)?;

    let tx_json = serde_json::to_value(&result.transaction)
        .map_err(|e| anyhow!("failed to serialize fee payout tx: {e}"))?;

    let eps = crate::rpc_client::L1Endpoints::from_urls(rpc_addr)
        .ok_or_else(|| anyhow!("invalid L1 RPC URL: {}", rpc_addr))?;
    // Broadcast to all endpoints — mempools are node-local with no relay.
    let payload = rpc_request("submitUtxoTransaction", json!({ "transaction": tx_json }));
    let resp = eps.call_all(&payload).await?;

    // `L1Endpoints::call_all` returns the raw envelope — a JSON-RPC `error`
    // field still arrives as Ok. A rejected submit must not fabricate a
    // tx_id and look like a paid-out batch to the caller.
    let tx_id = parse_payout_submit_response(&resp)?;
    if let Some(ref tracker) = broadcast_tracker {
        tracker.track(tx_id.clone(), payload);
    }

    info!(
        "fee_payout_executed height={} recipients={} tx_id={}",
        height,
        recipients.len(),
        short_tx_id(&tx_id)
    );

    Ok(tx_id)
}

/// Execute a fee payout (humanitarian + issobella + pool fee) from a
/// legacy Ed25519 pool wallet as a single batch UTXO transaction.
pub async fn execute_fee_payout(
    rpc_addr: &str,
    pool_wallet: &str,
    signing_key_hex: &str,
    recipients: &[FeePayoutRecipient],
    height: u64,
    broadcast_tracker: Option<Arc<crate::broadcast::BroadcastTracker>>,
) -> anyhow::Result<String> {
    let key_bytes = hex::decode(signing_key_hex.trim_start_matches("0x"))
        .map_err(|e| anyhow!("invalid signing key hex: {e}"))?;
    if key_bytes.len() != 32 {
        return Err(anyhow!(
            "signing key must be 32 bytes, got {}",
            key_bytes.len()
        ));
    }
    let signing_key =
        ed25519_dalek::SigningKey::from_bytes(key_bytes.as_slice().try_into().unwrap());
    execute_fee_payout_with(
        rpc_addr,
        pool_wallet,
        Some(&signing_key),
        None,
        recipients,
        height,
        broadcast_tracker,
    )
    .await
}

/// Execute a fee payout from a QZION mainnet ML-DSA-65 hybrid pool wallet
/// (`zpq1m65…`). Verify the mnemonic derives `pool_wallet` before signing.
pub async fn execute_fee_payout_hybrid(
    rpc_addr: &str,
    pool_wallet: &str,
    pool_wallet_mnemonic: &str,
    recipients: &[FeePayoutRecipient],
    height: u64,
    broadcast_tracker: Option<Arc<crate::broadcast::BroadcastTracker>>,
) -> anyhow::Result<String> {
    let normalized = pool_wallet_mnemonic
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let keypair =
        zion_core::pqc::HybridKeypair::from_mnemonic(&normalized, zion_core::pqc::Scheme::MlDsa65)
            .map_err(|e| anyhow!("invalid pool_wallet_mnemonic: {e}"))?;
    let derived = keypair.address(zion_core::pqc::Network::Mainnet);
    if derived != pool_wallet {
        return Err(anyhow!(
            "pool_wallet_mnemonic derives {derived}, not configured wallet {pool_wallet}"
        ));
    }
    execute_fee_payout_with(
        rpc_addr,
        pool_wallet,
        None,
        Some(&keypair),
        recipients,
        height,
        broadcast_tracker,
    )
    .await
}

/// Fetch spendable UTXOs for a pool wallet address from the node.
///
/// Uses the cross-endpoint consistent view (`fetch_utxos_consistent`):
/// each node's `getUtxos` hides outputs spent by its LOCAL mempool and
/// mempools diverge, so a single-node view can offer outpoints another
/// node already spends pending — the tx would be rejected there and
/// strand as a zombie (2026-11-22 incident).
async fn fetch_pool_utxos(
    rpc_addr: &str,
    address: &str,
) -> anyhow::Result<Vec<zion_core::v31_wallet::SpendableUtxo>> {
    use zion_core::v31_wallet::SpendableUtxo;
    let eps = crate::rpc_client::L1Endpoints::from_urls(rpc_addr)
        .ok_or_else(|| anyhow::anyhow!("invalid L1 RPC URL: {}", rpc_addr))?;
    // Typed path — same ~27 MB `getUtxos` payload as `payout::fetch_utxos`;
    // skipping the `serde_json::Value` tree is what keeps glibc arenas
    // from bloating (2026-11-13). Fanned out to every endpoint and
    // intersected so the built tx is spendable everywhere.
    let entries = eps.fetch_utxos_consistent(address).await?;
    let utxos = entries
        .into_iter()
        .filter_map(|u| {
            let tx_hash_hex = u.tx_hash.as_deref()?;
            let tx_hash = hex::decode(tx_hash_hex).ok()?;
            if tx_hash.len() != 32 {
                return None;
            }
            let mut arr = [0u8; 32];
            arr.copy_from_slice(&tx_hash);
            Some(SpendableUtxo {
                tx_hash: arr,
                output_index: u.output_index? as u32,
                amount: u.amount?,
                address: address.to_string(),
                script: u.script?,
                block_height: u.block_height?,
                is_coinbase: u.is_coinbase.unwrap_or(false),
            })
        })
        .collect::<Vec<_>>();

    Ok(utxos)
}

// ── Deferred payout processor ──────────────────────────────────────

/// Spawn the deferred payout background processor.
///
/// Retries failed payouts every `retry_interval` until success or
/// `max_retries` exceeded. On permanent failure, logs an alert.
#[allow(clippy::too_many_arguments)]
pub fn spawn_deferred_payout_processor(
    queue: DeferredPayoutQueue,
    config: DeferredPayoutConfig,
    rpc_addr: Option<String>,
    pool_wallet: Option<String>,
    signing_key_hex: Option<String>,
    hybrid_signing_key: Option<Arc<zion_core::pqc::HybridKeypair>>,
    notifier: Option<Arc<crate::notifications::Notifier>>,
    persist_path: Option<std::path::PathBuf>,
    broadcast_tracker: Option<Arc<crate::broadcast::BroadcastTracker>>,
) {
    let max_retries = config.max_retries;
    let retry_interval = config.retry_interval;
    let park_retry_interval = config.park_retry_interval;

    info!(
        "deferred_payout_processor: enabled max_retries={} interval_ms={} park_interval_ms={}",
        max_retries,
        retry_interval.as_millis(),
        park_retry_interval.as_millis()
    );

    tokio::spawn(async move {
        let mut parked_notified = false;
        loop {
            let sleep_for = {
                let q = queue.lock().unwrap();
                if q.first().is_some_and(|d| d.retry_count > max_retries) {
                    park_retry_interval
                } else {
                    retry_interval
                }
            };
            tokio::time::sleep(sleep_for).await;

            let (height, retry, payouts) = {
                let mut queue_guard = queue.lock().unwrap();
                if queue_guard.is_empty() {
                    parked_notified = false;
                    continue;
                }
                let deferred = queue_guard.first_mut().unwrap();
                if deferred.retry_count > max_retries {
                    deferred.retry_count = max_retries;
                }
                deferred.retry_count += 1;
                (
                    deferred.height,
                    deferred.retry_count,
                    deferred.payouts.clone(),
                )
            };

            if retry > max_retries {
                // P0-A6: never silently delete a miner's claim — park it on
                // slow backoff and keep it durably persisted until success.
                handle_retry_exhaustion(
                    &queue,
                    max_retries,
                    persist_path.as_deref(),
                    |height, miners, total| {
                        if !parked_notified {
                            if let Some(ref notifier) = notifier {
                                notifier.notify_payout_failed(
                                    height,
                                    &format!(
                                        "fast_retries_exhausted ({} miners, {} flowers) — parked, retrying on slow backoff",
                                        miners, total
                                    ),
                                );
                            }
                            parked_notified = true;
                        }
                    },
                );
                continue;
            }

            // Need RPC + wallet + matching signer to retry. QZION hybrid
            // wallets use the ML-DSA-65 keypair; legacy wallets use the hex
            // Ed25519 key. Never silently retry with the wrong signer type.
            let wallet_is_hybrid = pool_wallet
                .as_deref()
                .is_some_and(|w| w.starts_with("zpq1"));
            let (rpc, wallet, legacy_key_hex, hybrid_key) = match (
                &rpc_addr,
                &pool_wallet,
                &signing_key_hex,
                &hybrid_signing_key,
            ) {
                (Some(r), Some(w), _, Some(h)) if wallet_is_hybrid => {
                    (r.clone(), w.clone(), None, Some(Arc::clone(h)))
                }
                (Some(r), Some(w), Some(k), _) if !wallet_is_hybrid => {
                    (r.clone(), w.clone(), Some(k.clone()), None)
                }
                _ => continue,
            };

            // Attempt to re-execute the payout
            use zion_core::v31_wallet::BatchRecipient;
            let batch: Vec<BatchRecipient> = payouts
                .iter()
                .map(|p| BatchRecipient {
                    address: p.address.clone(),
                    amount: p.amount,
                })
                .collect();

            match fetch_pool_utxos(&rpc, &wallet).await {
                Ok(utxos) if !utxos.is_empty() => {
                    let signing_key = match legacy_key_hex.as_deref() {
                        None => None,
                        Some(key) => match hex::decode(key.trim_start_matches("0x")) {
                            Ok(b) if b.len() == 32 => Some(ed25519_dalek::SigningKey::from_bytes(
                                b.as_slice().try_into().unwrap(),
                            )),
                            _ => {
                                warn!("deferred_payout: invalid signing key");
                                continue;
                            }
                        },
                    };

                    match build_deferred_batch(
                        &wallet,
                        &batch,
                        &utxos,
                        signing_key.as_ref(),
                        hybrid_key.as_deref(),
                    ) {
                        Ok(result) => {
                            let tx_json = match serde_json::to_value(&result.transaction) {
                                Ok(v) => v,
                                Err(e) => {
                                    warn!("deferred_payout: failed to serialize tx: {e}");
                                    continue;
                                }
                            };
                            let eps = match crate::rpc_client::L1Endpoints::from_urls(&rpc) {
                                Some(e) => e,
                                None => {
                                    warn!("deferred_payout: invalid rpc addr: {}", rpc);
                                    continue;
                                }
                            };
                            let payload = rpc_request(
                                "submitUtxoTransaction",
                                json!({ "transaction": tx_json }),
                            );
                            match eps.call_all(&payload).await {
                                Ok(resp) => {
                                    // `L1Endpoints::call` returns the raw
                                    // envelope — a JSON-RPC `error` field
                                    // still surfaces as Ok. The queue entry
                                    // is only dropped after the shared
                                    // parser confirms an accepted tx_id.
                                    match parse_payout_submit_response(&resp) {
                                        Ok(tx_id) => {
                                            info!(
                                                "payout_deferred_success height={} miners={} tx_id={} retry={}",
                                                height,
                                                payouts.len(),
                                                short_tx_id(&tx_id),
                                                retry
                                            );
                                            // Convergence-track the accepted
                                            // tx — endpoints that rejected
                                            // the fanout get it re-submitted
                                            // until it confirms.
                                            if let Some(ref tracker) = broadcast_tracker {
                                                tracker.track(tx_id.clone(), payload.clone());
                                            }
                                            queue.lock().unwrap().remove(0);
                                            parked_notified = false;
                                            if let Some(ref p) = persist_path {
                                                if let Err(e) = persist_deferred_queue(&queue, p) {
                                                    warn!(
                                                        "deferred queue persist failed {}: {}",
                                                        p.display(),
                                                        e
                                                    );
                                                }
                                            }
                                        }
                                        Err(e) => {
                                            if retry % 10 == 0 || retry <= 3 {
                                                info!(
                                                    "payout_deferred_retry height={} miners={} retry={} error=unexpected_response: {}",
                                                    height,
                                                    payouts.len(),
                                                    retry,
                                                    e
                                                );
                                            }
                                        }
                                    }
                                }
                                Err(e) => {
                                    if retry % 10 == 0 || retry <= 3 {
                                        info!(
                                            "payout_deferred_retry height={} miners={} retry={} error={}",
                                            height,
                                            payouts.len(),
                                            retry,
                                            e
                                        );
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            if retry % 10 == 0 || retry <= 3 {
                                info!(
                                    "payout_deferred_retry height={} miners={} retry={} error=build_failed: {e}",
                                    height,
                                    payouts.len(),
                                    retry
                                );
                            }
                        }
                    }
                }
                _ => {
                    if retry % 10 == 0 || retry <= 3 {
                        info!(
                            "payout_deferred_retry height={} miners={} retry={} reason=no_utxos",
                            height,
                            payouts.len(),
                            retry
                        );
                    }
                }
            }
        }
    });
}

// ── Payout confirmation sweep ──────────────────────────────────────

/// Inclusion height of `tx_id` on a UTXO entry: the entry's `tx_hash`
/// must match exactly and `block_height` must be a positive integer.
/// Entries with a missing, null, malformed or zero height are ignored —
/// they prove nothing about where the tx was included.
///
/// Test-only since the production path moved to the typed
/// `UtxoSetResponse` DTO (2026-11-13 memory work).
#[cfg(test)]
fn utxo_inclusion_height(utxo: &Value, tx_id: &str) -> Option<u64> {
    if utxo.get("tx_hash").and_then(|v| v.as_str())? != tx_id {
        return None;
    }
    utxo.get("block_height")
        .and_then(|v| v.as_u64())
        .filter(|h| *h > 0)
}

/// Confirmations for a tx included at `inclusion_height` when the chain
/// tip is `chain_height`. A future inclusion height (or 0) yields 0;
/// the result saturates at `u32::MAX`.
fn confirmations_at(chain_height: u64, inclusion_height: u64) -> u32 {
    if inclusion_height == 0 || inclusion_height > chain_height {
        return 0;
    }
    (chain_height - inclusion_height + 1).min(u32::MAX as u64) as u32
}

/// Return the inclusion height of `tx_id` as recorded on a matching
/// output in `address`'s UTXO set.
///
/// This is a fallback for nodes where `getTransaction` is not implemented
/// or returns null.  The UTXO `tx_hash` equals the transaction id and the
/// output's positive `block_height` is the tx's actual inclusion height —
/// using the payout's earning height instead would overstate
/// confirmations by the blocks between earning and broadcast.
async fn check_tx_on_chain_via_utxos(
    rpc_addr: &str,
    address: &str,
    tx_id: &str,
) -> anyhow::Result<Option<u64>> {
    let eps = crate::rpc_client::L1Endpoints::from_urls(rpc_addr)
        .ok_or_else(|| anyhow::anyhow!("invalid L1 RPC URL: {}", rpc_addr))?;
    let request = rpc_request("getUtxos", json!({ "address": address }));
    let resp = eps
        .call_typed::<crate::rpc_client::UtxoSetResponse>(&request)
        .await?;

    if let Some(result) = resp.result {
        for utxo in result.entries() {
            if utxo.tx_hash.as_deref() == Some(tx_id) {
                if let Some(height) = utxo.block_height.filter(|h| *h > 0) {
                    return Ok(Some(height));
                }
            }
        }
    }
    Ok(None)
}

/// Spawn a background task that periodically checks submitted payouts
/// against the chain and marks them as confirmed.
///
/// Confirmations are computed from the transaction's actual inclusion
/// height — `block_height` from `getTransaction`, or the `block_height`
/// recorded on the matching output in the recipient's UTXO set. A UTXO
/// entry without a positive `block_height` is not treated as evidence and
/// the payout's earning height is never used as an inclusion height.
/// A payout group whose broadcast tx is provably dead — absent from the
/// chain AND the recipient UTXO set — and older than `stuck_age_secs` is
/// voided in the ledger and its entries re-queued so the next sweep builds
/// a fresh tx. The old tx cannot resurface: no node retains it (mempool
/// is volatile), so the fresh tx is the only payable path. Only `zion`
/// rows are re-queued — external payout chains own their sweeps.
fn resurrect_stuck_group(
    store: &ShareStore,
    pool: &Option<Arc<Mutex<crate::pool::Pool>>>,
    tx_id: &str,
    group: &[PayoutRow],
    stuck_age_secs: u64,
) {
    let Some(pool) = pool else {
        return;
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    // Conservative: void only when every row of the dead tx is past the
    // stuck age (a mixed-age group means something else is going on).
    if !group.iter().all(|p| (now - p.ts) > stuck_age_secs as i64) {
        return;
    }
    let zion_rows: Vec<&PayoutRow> = group.iter().filter(|p| p.coin == "zion").collect();
    if zion_rows.is_empty() {
        return;
    }
    match store.void_payout_rows(tx_id) {
        Ok(0) => return,
        Ok(n) => info!(
            "payout_resurrect tx_id={} voided_rows={} requeue={} — broadcast tx never landed",
            tx_id,
            n,
            zion_rows.len()
        ),
        Err(e) => {
            warn!("payout_resurrect void failed for {tx_id}: {e}");
            return;
        }
    }
    let entries: Vec<(u64, PayoutEntry)> = zion_rows
        .iter()
        .map(|p| {
            (
                p.height,
                PayoutEntry {
                    miner_id: p.miner_id.clone(),
                    address: p.address.clone(),
                    amount: p.amount_flowers,
                    share_count: 0,
                    payout_chain: Some("zion".to_string()),
                    native_units: false,
                    coin: Some("zion".to_string()),
                    revenue_event: Some(format!("resurrect:{tx_id}")),
                },
            )
        })
        .collect();
    pool.lock()
        .expect("pool lock poisoned")
        .requeue_payouts(entries);
}

pub fn spawn_payout_confirmation_sweep(
    rpc_addr: Option<String>,
    interval_secs: u64,
    share_store: Option<Arc<ShareStore>>,
    pool: Option<Arc<Mutex<crate::pool::Pool>>>,
) {
    let interval = Duration::from_secs(interval_secs);
    let maturity_confirmations = std::env::var("ZION_PAYOUT_MATURITY")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(6u32);
    let stuck_age_secs = std::env::var("ZION_PAYOUT_STUCK_AGE_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(7 * 86_400u64);

    info!(
        "payout_confirmation_sweep: enabled interval_secs={} maturity_confirmations={} stuck_age_secs={} resurrect={}",
        interval_secs, maturity_confirmations, stuck_age_secs, pool.is_some()
    );

    tokio::spawn(async move {
        loop {
            tokio::time::sleep(interval).await;

            let rpc = match &rpc_addr {
                Some(r) => r.clone(),
                None => continue,
            };

            let store = match &share_store {
                Some(s) => s.clone(),
                None => continue,
            };

            let chain_height = match get_chain_height(&rpc).await {
                Ok(h) => h,
                Err(e) => {
                    tracing::debug!("payout_confirmation_sweep: get_chain_height failed: {e}");
                    continue;
                }
            };

            let payouts = match store.query_unconfirmed_payouts() {
                Ok(p) => p,
                Err(e) => {
                    tracing::debug!(
                        "payout_confirmation_sweep: query_unconfirmed_payouts failed: {e}"
                    );
                    continue;
                }
            };

            if payouts.is_empty() {
                continue;
            }

            // Group by tx_id so a single UTXO check can confirm a whole batch.
            let mut by_tx: HashMap<String, Vec<PayoutRow>> = HashMap::new();
            for p in payouts {
                by_tx.entry(p.tx_id.clone()).or_default().push(p);
            }

            for (tx_id, group) in by_tx {
                // First try the exact getTransaction RPC.
                let (tx_height, block_hash) = match check_tx_on_chain(&rpc, &tx_id).await {
                    Ok(Some((h, hash))) => (h, hash),
                    Ok(None) => {
                        // Fallback: the tx's inclusion height as recorded on
                        // a matching output in the recipient's UTXO set.
                        let representative = &group[0];
                        match check_tx_on_chain_via_utxos(&rpc, &representative.address, &tx_id)
                            .await
                        {
                            Ok(Some(h)) => (h, String::new()),
                            Ok(None) => {
                                resurrect_stuck_group(
                                    &store,
                                    &pool,
                                    &tx_id,
                                    &group,
                                    stuck_age_secs,
                                );
                                continue;
                            }
                            Err(e) => {
                                tracing::debug!("payout_confirmation_sweep: getUtxos fallback failed for {}: {e}", representative.address);
                                continue;
                            }
                        }
                    }
                    Err(e) => {
                        // `getTransaction` může u neznámého/nového tx vypršet
                        // (node skenuje 12–27 s) — chyba RPC ale neznamená, že
                        // payout zmizel. Zkus UTXO fallback i tady; bez něj
                        // zůstávaly payouty navždy `submitted` (2026-11-22).
                        let representative = &group[0];
                        match check_tx_on_chain_via_utxos(&rpc, &representative.address, &tx_id)
                            .await
                        {
                            Ok(Some(h)) => (h, String::new()),
                            Ok(None) => {
                                tracing::debug!(
                                    "payout_confirmation_sweep: check_tx_on_chain failed for {}: {e}; UTXO fallback nenašel output",
                                    tx_id
                                );
                                continue;
                            }
                            Err(fe) => {
                                tracing::debug!(
                                    "payout_confirmation_sweep: check_tx_on_chain failed for {}: {e}; UTXO fallback failed: {fe}",
                                    tx_id
                                );
                                continue;
                            }
                        }
                    }
                };

                let confirmations = confirmations_at(chain_height, tx_height);

                if confirmations >= maturity_confirmations {
                    // Always record the inclusion height (schema v13): the
                    // UTXO-fallback path has it too (the output's recorded
                    // block_height), only block_hash may be empty.
                    let confirm = store.confirm_payout_with_block(
                        &tx_id,
                        confirmations,
                        &block_hash,
                        tx_height,
                    );
                    if let Err(e) = confirm {
                        warn!(
                            "payout_confirmation_sweep: confirm_payout failed for {}: {}",
                            tx_id, e
                        );
                    } else {
                        info!(
                            "payout_confirmed tx_id={} height={} chain_height={} confirmations={} block_hash={}",
                            tx_id, tx_height, chain_height, confirmations, block_hash
                        );
                    }
                }
            }
        }
    });
}

// ── Tests ──────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deferred_payout_config_defaults() {
        let cfg = DeferredPayoutConfig::default();
        assert_eq!(cfg.max_retries, 300);
        assert_eq!(cfg.retry_interval, Duration::from_secs(2));
        assert_eq!(cfg.park_retry_interval, Duration::from_secs(60));
    }

    #[test]
    fn deferred_claim_is_parked_not_dropped_after_retries_exhausted() {
        let root = std::env::temp_dir().join(format!(
            "zion_deferred_p0a6_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let persist = root.join("pplns.json.deferred.json");
        let queue: DeferredPayoutQueue = Arc::new(Mutex::new(vec![DeferredPayout {
            payouts: vec![crate::v3_pplns::PayoutEntry {
                miner_id: "miner-1".into(),
                address: "zion1miner".into(),
                amount: 12_345_678,
                share_count: 7,
                payout_chain: None,
                native_units: false,
                coin: None,
                revenue_event: None,
            }],
            height: 4242,
            queued_at_unix: 1,
            retry_count: 3,
        }]));
        let mut notifications = 0usize;
        for _ in 0..5 {
            // Simulate ticks past max_retries=2 (the spawned processor's
            // exact giveup path). Claim must survive every tick.
            handle_retry_exhaustion(&queue, 2, Some(&persist), |_, _, _| {
                notifications += 1;
            });
            assert_eq!(queue.lock().unwrap().len(), 1);
            assert_eq!(queue.lock().unwrap()[0].payouts[0].amount, 12_345_678);
            assert_eq!(queue.lock().unwrap()[0].retry_count, 3);
        }
        let disk = load_deferred_queue(&persist).unwrap();
        assert_eq!(disk.len(), 1, "P0-A6: parked claim must be persisted");
        assert_eq!(disk[0].height, 4242);
        assert_eq!(disk[0].payouts[0].amount, 12_345_678);
        assert_eq!(
            notifications, 5,
            "unit handler notifies on each call; loop gates once"
        );
    }

    #[test]
    fn fee_payout_recipients_builds_correctly() {
        let recipients =
            fee_payout_recipients(100, 50, 200, "human_addr", "issobella_addr", "pool_addr");
        assert_eq!(recipients.len(), 3);
        assert_eq!(recipients[0].address, "human_addr");
        assert_eq!(recipients[0].amount, 100);
        assert_eq!(recipients[1].address, "issobella_addr");
        assert_eq!(recipients[1].amount, 50);
        assert_eq!(recipients[2].address, "pool_addr");
        assert_eq!(recipients[2].amount, 200);
    }

    #[test]
    fn fee_payout_recipients_skips_zero() {
        let recipients =
            fee_payout_recipients(0, 50, 0, "human_addr", "issobella_addr", "pool_addr");
        assert_eq!(recipients.len(), 1);
        assert_eq!(recipients[0].address, "issobella_addr");
    }

    #[test]
    fn fee_payout_recipients_skips_empty_wallet() {
        let recipients = fee_payout_recipients(100, 50, 200, "", "issobella_addr", "pool_addr");
        assert_eq!(recipients.len(), 2);
        assert_eq!(recipients[0].address, "issobella_addr");
    }

    #[test]
    fn enqueue_deferred_adds_to_queue() {
        let queue: DeferredPayoutQueue = Arc::new(Mutex::new(Vec::new()));
        let payouts = vec![PayoutEntry {
            miner_id: "miner1".to_string(),
            address: "addr1".to_string(),
            amount: 100,
            share_count: 1,
            payout_chain: None,
            native_units: false,
            coin: None,
            revenue_event: None,
        }];
        enqueue_deferred(&queue, payouts, 42, None);
        assert_eq!(queue.lock().unwrap().len(), 1);
        assert_eq!(queue.lock().unwrap()[0].height, 42);
        assert_eq!(queue.lock().unwrap()[0].retry_count, 0);
    }

    /// 4.B3: a drained-and-deferred batch must survive a "restart" —
    /// enqueue → persist → fresh load reproduces the same queue.
    #[test]
    fn deferred_queue_survives_restart() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!("deferred-test-{}.json", std::process::id()));
        let queue: DeferredPayoutQueue = Arc::new(Mutex::new(Vec::new()));
        let payouts = vec![PayoutEntry {
            miner_id: "miner1".to_string(),
            address: "addr1".to_string(),
            amount: 100,
            share_count: 1,
            payout_chain: None,
            native_units: false,
            coin: None,
            revenue_event: None,
        }];
        enqueue_deferred(&queue, payouts, 42, Some(&path));
        assert!(path.exists(), "persist path must be written on enqueue");

        let restored = load_deferred_queue(&path).unwrap();
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].height, 42);
        assert_eq!(restored[0].payouts.len(), 1);
        assert_eq!(restored[0].payouts[0].address, "addr1");
        std::fs::remove_file(&path).ok();
    }

    /// 4.B3: a corrupt deferred sidecar is quarantined, never silently
    /// treated as empty — silent empty start would drop drained payouts.
    #[test]
    fn deferred_queue_corrupt_is_quarantined() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!("deferred-corrupt-{}.json", std::process::id()));
        std::fs::write(&path, b"{not json").unwrap();
        let err = load_deferred_queue(&path).unwrap_err();
        assert!(err.to_string().contains("quarantined"));
        // Original file moved aside, not deleted.
        assert!(!path.exists());
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with(&format!("deferred-corrupt-{}", std::process::id()))
                && name.contains(".corrupt-")
            {
                std::fs::remove_file(entry.path()).ok();
            }
        }
    }

    // ── parse_payout_submit_response ─────────────────────────────────

    #[test]
    fn parse_submit_accepts_canonical_object() {
        let resp = json!({"result": {"accepted": true, "tx_id": "abc123"}});
        assert_eq!(parse_payout_submit_response(&resp).unwrap(), "abc123");
    }

    #[test]
    fn parse_submit_accepts_legacy_string() {
        let resp = json!({"result": "deadbeef"});
        assert_eq!(parse_payout_submit_response(&resp).unwrap(), "deadbeef");
    }

    #[test]
    fn parse_submit_rejects_table() {
        // (envelope, why it must be rejected)
        let cases = vec![
            // Non-null envelope error — even alongside a valid result.
            (
                json!({"error": {"code": -1, "message": "rejected"}, "result": {"accepted": true, "tx_id": "x"}}),
                "error+result",
            ),
            (json!({"error": "bad tx"}), "error only"),
            (json!({}), "missing result"),
            (json!({"result": null}), "null result"),
            (
                json!({"result": {"accepted": false, "tx_id": "x", "reason": "dup"}}),
                "accepted false",
            ),
            (json!({"result": {"tx_id": "x"}}), "accepted missing"),
            (
                json!({"result": {"accepted": "true", "tx_id": "x"}}),
                "accepted wrong type",
            ),
            (json!({"result": {"accepted": true}}), "tx_id missing"),
            (
                json!({"result": {"accepted": true, "tx_id": 42}}),
                "tx_id wrong type",
            ),
            (
                json!({"result": {"accepted": true, "tx_id": ""}}),
                "tx_id empty",
            ),
            (
                json!({"result": {"accepted": true, "tx_id": "   "}}),
                "tx_id whitespace",
            ),
            (json!({"result": ""}), "legacy empty string"),
            (json!({"result": "   "}), "legacy whitespace string"),
            (
                json!({"result": {"accepted": true, "tx_id": null}}),
                "tx_id null",
            ),
        ];
        for (resp, why) in cases {
            assert!(
                parse_payout_submit_response(&resp).is_err(),
                "must reject: {why} ({resp})"
            );
        }
    }

    #[test]
    fn short_tx_id_is_char_safe() {
        // Multibyte chars must not panic the way `&s[..20]` does.
        let id = "žžžžžžžžžžšššššššššššš";
        assert_eq!(short_tx_id(id).chars().count(), 20);
        assert_eq!(short_tx_id("abc"), "abc");
    }

    // ── payout confirmation inclusion/confirmation math ──────────────

    #[test]
    fn utxo_inclusion_height_requires_match_and_positive_height() {
        let tx = "aa11";
        // Matched tx + positive height → actual inclusion height.
        assert_eq!(
            utxo_inclusion_height(&json!({"tx_hash": tx, "block_height": 199}), tx),
            Some(199)
        );
        // Missing / zero / malformed heights are not evidence.
        assert_eq!(
            utxo_inclusion_height(&json!({"tx_hash": tx}), tx),
            None,
            "missing block_height"
        );
        assert_eq!(
            utxo_inclusion_height(&json!({"tx_hash": tx, "block_height": 0}), tx),
            None,
            "zero block_height"
        );
        assert_eq!(
            utxo_inclusion_height(&json!({"tx_hash": tx, "block_height": "199"}), tx),
            None,
            "string block_height"
        );
        assert_eq!(
            utxo_inclusion_height(&json!({"tx_hash": tx, "block_height": null}), tx),
            None,
            "null block_height"
        );
        // Different tx → not a match.
        assert_eq!(
            utxo_inclusion_height(&json!({"tx_hash": "bb22", "block_height": 199}), tx),
            None
        );
    }

    #[test]
    fn confirmations_use_actual_inclusion_height() {
        // Payout earned at 100, tx included at 199, tip at 200 → 2
        // confirmations (the old earning-height fallback claimed 101).
        let inclusion =
            utxo_inclusion_height(&json!({"tx_hash": "t", "block_height": 199}), "t").unwrap();
        assert_eq!(confirmations_at(200, inclusion), 2);
        assert_ne!(
            confirmations_at(200, 100),
            2,
            "earning height must not be used"
        );
    }

    #[test]
    fn confirmations_immature_below_threshold() {
        let maturity = 6;
        // Included at 199: needs tip >= 204 for 6 confirmations.
        assert!(confirmations_at(203, 199) < maturity);
        assert!(confirmations_at(204, 199) >= maturity);
    }

    #[test]
    fn confirmations_future_height_is_zero() {
        // Inclusion above the tip (reorg/bad data) → 0, never inflated.
        assert_eq!(confirmations_at(200, 250), 0);
        assert_eq!(confirmations_at(200, 0), 0);
        assert_eq!(confirmations_at(200, 200), 1);
    }

    #[test]
    fn confirmations_saturate_at_u32_max() {
        assert_eq!(confirmations_at(u64::MAX, 1), u32::MAX);
    }

    #[test]
    fn tx_inclusion_requires_confirmed_and_positive_height() {
        // False confirmed → not chain evidence.
        assert_eq!(
            parse_tx_inclusion(
                &json!({"confirmed": false, "block_height": 199, "block_hash": "h"})
            ),
            None
        );
        // Missing confirmed → not evidence.
        assert_eq!(
            parse_tx_inclusion(&json!({"block_height": 199, "block_hash": "h"})),
            None
        );
        // Wrong-type confirmed → not evidence.
        assert_eq!(
            parse_tx_inclusion(&json!({"confirmed": "yes", "block_height": 199})),
            None
        );
        // Confirmed but zero/missing height → not evidence.
        assert_eq!(
            parse_tx_inclusion(&json!({"confirmed": true, "block_height": 0})),
            None
        );
        assert_eq!(parse_tx_inclusion(&json!({"confirmed": true})), None);
        // Valid record → (height, hash).
        assert_eq!(
            parse_tx_inclusion(&json!({"confirmed": true, "block_height": 199, "block_hash": "h"})),
            Some((199, "h".to_string()))
        );
    }

    #[test]
    fn deferred_batch_supports_qzion_hybrid_wallet_and_recipients() {
        let mnemonic =
            "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let keypair =
            zion_core::pqc::HybridKeypair::from_mnemonic(mnemonic, zion_core::pqc::Scheme::MlDsa65)
                .unwrap();
        let wallet = keypair.address(zion_core::pqc::Network::Mainnet);
        let script = zion_core::pqc::hybrid_output_script(
            zion_core::pqc::Network::Mainnet,
            keypair.scheme(),
            &keypair.public_key(),
        );
        let mut hash = [0u8; 32];
        hash[0] = 1;
        let utxos = vec![zion_core::v31_wallet::SpendableUtxo {
            tx_hash: hash,
            output_index: 0,
            amount: 500_000_000,
            address: wallet.clone(),
            script,
            block_height: 1,
            is_coinbase: false,
        }];
        let recipients = vec![zion_core::v31_wallet::BatchRecipient {
            address: wallet.clone(),
            amount: 100_000_000,
        }];

        // QZION source: witness inputs + 33-byte 0x02 outputs.
        let built = build_deferred_batch(&wallet, &recipients, &utxos, None, Some(&keypair))
            .expect("hybrid batch");
        assert_eq!(built.transaction.inputs[0].witness.len(), 5_363);
        assert_eq!(built.transaction.outputs.len(), 2);
        assert!(built
            .transaction
            .outputs
            .iter()
            .all(|o| o.script.len() == 33));
        assert_eq!(built.transaction.outputs[0].script[0], 0x02);

        // Legacy source paying a QZION recipient also gets the 0x02 script.
        let legacy_key = ed25519_dalek::SigningKey::from_bytes(&[7u8; 32]);
        let legacy_change = "zion1s27490u7n823g098w42077h8f2n824w0y75w0s3";
        let legacy_built =
            build_deferred_batch(legacy_change, &recipients, &utxos, Some(&legacy_key), None)
                .expect("legacy-to-hybrid batch");
        assert_eq!(legacy_built.transaction.outputs[0].script.len(), 33);
        assert_eq!(legacy_built.transaction.outputs[1].script.len(), 0);

        // Hybrid wallet without mnemonic/keypair is fail-closed.
        assert!(build_deferred_batch(&wallet, &recipients, &utxos, None, None).is_err());
        // Wrong keypair (derives another address) is fail-closed.
        let other = zion_core::pqc::HybridKeypair::from_mnemonic(
            "zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo wrong",
            zion_core::pqc::Scheme::MlDsa65,
        )
        .unwrap();
        assert!(build_deferred_batch(&wallet, &recipients, &utxos, None, Some(&other)).is_err());
    }
}
