//! Payout sweep thread for the ZION stratum pool.
//!
//! Periodically drains the pool's pending PPLNS payouts, builds a single
//! multi-output V31 UTXO transaction, signs it with the pool wallet key, and
//! submits it to the connected Zion V31 L1 node.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, Result};
use serde_json::json;
use tokio::time::interval;
use tracing::{info, warn};
use zion_core::emission::COINBASE_MATURITY;
use zion_core::transaction::Transaction;
use zion_core::v31_wallet::{build_batch_payout, BatchRecipient, SpendableUtxo};

use crate::notifications::Notifier;
use crate::pool::Pool;
use crate::rpc_client::L1Endpoints;
use crate::store::{PayoutRecord, ShareStore};
use crate::v3_pplns::PayoutEntry;

/// Background task that sweeps pending payouts to the chain.
pub struct PayoutSweeper {
    pool: Arc<Mutex<Pool>>,
    interval: Duration,
    notifier: Option<Arc<Notifier>>,
    share_store: Option<Arc<ShareStore>>,
    broadcast_tracker: Option<Arc<crate::broadcast::BroadcastTracker>>,
}

impl PayoutSweeper {
    pub fn new(pool: Arc<Mutex<Pool>>, interval: Duration) -> Self {
        Self {
            pool,
            interval,
            notifier: None,
            share_store: None,
            broadcast_tracker: None,
        }
    }

    /// Set a Notifier for payout failure alerts.
    pub fn with_notifier(mut self, notifier: Arc<Notifier>) -> Self {
        self.notifier = Some(notifier);
        self
    }

    /// Attach an optional `ShareStore` to record confirmed payouts.
    pub fn with_share_store(mut self, store: Option<Arc<ShareStore>>) -> Self {
        self.share_store = store;
        self
    }

    /// Attach the broadcast convergence tracker so every accepted payout
    /// tx is re-submitted to nodes missing it until it confirms.
    pub fn with_broadcast_tracker(
        mut self,
        tracker: Option<Arc<crate::broadcast::BroadcastTracker>>,
    ) -> Self {
        self.broadcast_tracker = tracker;
        self
    }

    /// Run the sweeper forever (or until the async runtime is cancelled).
    pub async fn run(self) {
        let mut tick = interval(self.interval);
        loop {
            tick.tick().await;
            if let Err(e) = self.sweep().await {
                warn!("payout sweep error: {}", e);
                if let Some(ref notifier) = self.notifier {
                    notifier.notify_payout_failed(0, &e.to_string());
                }
            }
        }
    }

    async fn sweep(&self) -> Result<()> {
        let (mut payouts, signing_key, hybrid_signing_key, pool_address, fee_flowers, rpc_url) = {
            let mut pool = self.pool.lock().expect("pool lock poisoned");
            (
                pool.take_pending_payouts(),
                pool.signing_key.clone(),
                pool.hybrid_signing_key.clone(),
                pool.config.pool_address.clone(),
                pool.config.payout_tx_fee_flowers,
                pool.config.l1_rpc_url.clone().unwrap_or_default(),
            )
        };

        if !payouts.is_empty() {
            info!("payout_sweep_started pending={}", payouts.len());
        }

        if payouts.is_empty() {
            return Ok(());
        }

        let pool_is_hybrid = pool_address.encoded.starts_with("zpq1");
        if pool_is_hybrid {
            if hybrid_signing_key.is_none() {
                warn!("payout sweep skipped: zpq1 pool wallet needs ZION_POOL_WALLET_MNEMONIC");
                self.requeue(payouts);
                return Ok(());
            }
        } else if signing_key.is_none() {
            warn!("payout sweep skipped: no pool_wallet_key configured");
            self.requeue(payouts);
            return Ok(());
        }

        if rpc_url.is_empty() {
            warn!("payout sweep skipped: no l1_rpc_url configured");
            self.requeue(payouts);
            return Ok(());
        }

        let endpoints = match L1Endpoints::from_urls(&rpc_url) {
            Some(e) => e,
            None => {
                warn!("payout sweep skipped: invalid L1 RPC URL — requeueing");
                self.requeue(payouts);
                return Err(anyhow!("invalid L1 RPC URL: {}", rpc_url));
            }
        };
        let current_height = crate::deferred_payout::get_chain_height(&rpc_url)
            .await
            .unwrap_or(0);

        // QZION hybrid payouts (`zpq1…`) are fail-closed before activation
        // (D-090/D-096; default 167 000, overridable via ZION_PQC_ACTIVATION).
        // Defer them so legacy miners keep getting paid while hybrid outputs
        // would otherwise be rejected by the node.
        let activation_height = std::env::var("ZION_PQC_ACTIVATION")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(167_000);
        if current_height < activation_height
            && payouts.iter().any(|(_, p)| p.address.starts_with("zpq1"))
        {
            let (deferred, keep): (Vec<_>, Vec<_>) = payouts
                .into_iter()
                .partition(|(_, p)| p.address.starts_with("zpq1"));
            payouts = keep;
            warn!(
                "payout sweep deferring {} QZION hybrid payouts until activation height {} (chain {})",
                deferred.len(),
                activation_height,
                current_height
            );
            self.requeue(deferred);
            if payouts.is_empty() {
                return Ok(());
            }
        }

        // Self-sends do not require a transaction.
        payouts.retain(|(_, p)| p.address != pool_address.encoded);
        if payouts.is_empty() {
            return Ok(());
        }

        let pool_encoded = pool_address.encoded;
        let utxos = match fetch_utxos(&endpoints, &pool_encoded, current_height).await {
            Ok(u) => u,
            Err(e) => {
                // P0-A5: the drain persists `pending_payouts` removal, so a
                // lost batch is a permanent miner payout loss. Requeue on
                // EVERY failure before a confirmed broadcast; `sent_payouts`
                // and `paid_block_heights` stay untouched, so the recovered
                // batch is paid once without re-distributing the block.
                warn!(
                    "payout sweep utxo fetch failed: {} — requeueing {} payouts",
                    e,
                    payouts.len()
                );
                self.requeue(payouts);
                return Err(e);
            }
        };
        if utxos.is_empty() {
            warn!(
                "payout sweep skipped: no UTXOs available for pool wallet {}",
                pool_encoded
            );
            self.requeue(payouts);
            return Ok(());
        }

        // Respect the batch recipient cap imposed by the wallet.
        if payouts.len() > zion_core::v31_wallet::MAX_BATCH_RECIPIENTS {
            let overflow = payouts.split_off(zion_core::v31_wallet::MAX_BATCH_RECIPIENTS);
            warn!(
                "payout batch cap exceeded, requeuing {} overflow payouts",
                overflow.len()
            );
            self.requeue(overflow);
        }

        let recipients: Vec<BatchRecipient> = payouts
            .iter()
            .map(|(_, p)| BatchRecipient {
                address: p.address.clone(),
                amount: p.amount,
            })
            .collect();

        // Use a fee that covers the serialized transaction size, capped at a
        // fraction of the total payout to avoid operator misconfiguration or a
        // compromised fee oracle draining the pool wallet.
        const MAX_FEE_PERCENT: f64 = 0.10;
        let total_payout: u64 = recipients.iter().map(|r| r.amount).sum();
        let max_fee = (total_payout as f64 * MAX_FEE_PERCENT) as u64;
        let base_size = zion_core::fee::estimate_tx_size(utxos.len(), recipients.len() + 1);
        let hybrid_recipients = recipients
            .iter()
            .filter(|r| r.address.starts_with("zpq1"))
            .count();
        // Hybrid QZION inputs carry the Ed25519+ML-DSA witness and hybrid
        // outputs carry a 33-byte script; the wallet builder checks the fee
        // against the witness-aware size. Estimate the same way here so the
        // sweeper does not submit a fee that `build_hybrid_batch_payout`
        // rejects as `FeeTooLow` (seen live after the 167 000 switch).
        let fee_size_bytes = if pool_is_hybrid {
            let key = hybrid_signing_key
                .as_deref()
                .expect("hybrid key checked above");
            let witness_len = key.public_key().len()
                + match key.scheme() {
                    zion_core::pqc::Scheme::MlDsa65 => 3_309,
                    zion_core::pqc::Scheme::MlDsa87 => 4_627,
                }
                + 70;
            base_size + utxos.len() * witness_len + (hybrid_recipients + 1) * 39
        } else {
            // Even a legacy pool wallet paying a `zpq1m65…` miner needs the
            // 39-byte hybrid output surcharge in the fee floor.
            base_size + hybrid_recipients * 39
        };
        let fee = zion_core::fee::minimum_fee_for_size(fee_size_bytes).max(fee_flowers);

        if fee > max_fee {
            // Clamping the fee below the network minimum produced txs that
            // broadcast but never mined — the exact mechanism behind the
            // legacy unconfirmed-payout residue. Defer the batch instead:
            // the queue re-accumulates until 10 % covers the required fee.
            warn!(
                "payout sweep deferred: required fee {} exceeds 10% cap {} \
                 (total {} flowers, {} recipients) — requeueing",
                fee,
                max_fee,
                total_payout,
                recipients.len()
            );
            self.requeue(payouts);
            return Ok(());
        }

        if fee == 0 {
            warn!("payout sweep skipped: fee is zero");
            self.requeue(payouts);
            return Ok(());
        }

        let build_result = if pool_is_hybrid {
            match zion_core::v31_wallet::build_hybrid_batch_payout(
                hybrid_signing_key
                    .as_deref()
                    .expect("hybrid key checked above"),
                zion_core::pqc::Network::Mainnet,
                &recipients,
                fee,
                &utxos,
            ) {
                Ok(r) => r,
                Err(e) => {
                    warn!(
                        "payout sweep hybrid batch build failed (e.g. TooManyInputs): {} — requeueing {} payouts",
                        e,
                        payouts.len()
                    );
                    self.requeue(payouts);
                    return Err(anyhow!("failed to build hybrid batch payout: {}", e));
                }
            }
        } else {
            match build_batch_payout(
                signing_key.as_ref().expect("legacy key checked above"),
                &pool_encoded,
                &recipients,
                fee,
                &utxos,
            ) {
                Ok(r) => r,
                Err(e) => {
                    warn!(
                        "payout sweep batch build failed: {} — requeueing {} payouts",
                        e,
                        payouts.len()
                    );
                    self.requeue(payouts);
                    return Err(anyhow!("failed to build batch payout: {}", e));
                }
            }
        };

        let tx = build_result.transaction;
        let change = build_result.change_amount;
        info!(
            "payout_broadcast pool={} recipients={} inputs={} outputs={} fee={} change={}",
            pool_encoded,
            payouts.len(),
            tx.inputs.len(),
            tx.outputs.len(),
            fee,
            change
        );

        let payload = match submit_payload(&tx) {
            Ok(p) => p,
            Err(e) => {
                warn!("payout sweep serialize failed: {} — requeueing", e);
                self.requeue(payouts);
                return Err(e);
            }
        };
        let response = match endpoints.call_all(&payload).await {
            Ok(r) => r,
            Err(e) => {
                // Ambiguous outcome: the transport error may mean the node
                // never saw the tx — or that it accepted it and the reply
                // was lost. Verify against the inputs before requeueing:
                // if the batch's selected UTXOs are now spent, the tx
                // landed and resubmitting would double-pay.
                if self
                    .inputs_still_unspent(&endpoints, &pool_encoded, &tx)
                    .await
                {
                    self.requeue(payouts);
                } else {
                    warn!(
                        "payout submit ambiguous: inputs already spent — \
                         treating as submitted, entries dropped to prevent \
                         double-pay (operator reconcile required)"
                    );
                }
                return Err(e);
            }
        };

        let tx_id = match crate::deferred_payout::parse_payout_submit_response(&response) {
            Ok(id) => id,
            Err(e) => {
                // The shared parser distinguishes an explicit node rejection
                // (safe to requeue — nothing landed) from an indeterminate
                // envelope (NOT safe — the tx may have been accepted).
                let rejected = submit_explicitly_rejected(&response);
                if rejected {
                    warn!("payout submit rejected by node: {e} — requeueing");
                    self.requeue(payouts);
                } else if self
                    .inputs_still_unspent(&endpoints, &pool_encoded, &tx)
                    .await
                {
                    warn!("payout submit indeterminate but inputs unspent: {e} — requeueing");
                    self.requeue(payouts);
                } else {
                    warn!(
                        "payout submit indeterminate and inputs spent: {e} — \
                         holding entries as submitted to prevent double-pay"
                    );
                }
                return Err(e);
            }
        };

        let block_height = payouts.first().map(|(h, _)| *h).unwrap_or(0);

        // Record payouts in the share store so /api/v1/payouts populates.
        // Each row carries its own entry height — a batch can mix heights
        // (multiple on_block_found rounds between sweeps), and stamping every
        // row with the batch head produced phantom duplicates in the ledger
        // reconcile (same address+height+amount across two different txs).
        if let Some(ref store) = self.share_store {
            let records: Vec<PayoutRecord> = payouts
                .iter()
                .map(|(h, p)| PayoutRecord {
                    miner_id: p.miner_id.clone(),
                    address: p.address.clone(),
                    amount_flowers: p.amount,
                    tx_id: tx_id.clone(),
                    height: *h,
                    block_hash: String::new(),
                    coin: "zion".to_string(),
                })
                .collect();
            let store = Arc::clone(store);
            tokio::task::spawn_blocking(move || {
                for rec in records {
                    if let Err(e) = store.record_payout(&rec) {
                        warn!("share_store record_payout failed: {}", e);
                    }
                }
            });
        }

        {
            let mut pool = self.pool.lock().expect("pool lock poisoned");
            // One ledger persist for the whole batch — per-recipient
            // mark_payout_sent rewrote+fsynced the full ledger N times
            // under the pool lock and stalled /stats for minutes.
            pool.mark_payouts_sent(
                payouts
                    .iter()
                    .map(|(height, payout)| (*height, payout.address.as_str())),
            );
        }

        // Hand the accepted tx to the convergence tracker: node mempools
        // are node-local with no relay, so endpoints that rejected the
        // fanout would otherwise never see this tx again.
        if let Some(ref tracker) = self.broadcast_tracker {
            tracker.track(tx_id.clone(), payload);
        }

        info!(
            "payout_submitted height={} tx_id={} recipients={} inputs={} outputs={} fee={} change={} pool={}",
            block_height,
            tx_id,
            payouts.len(),
            tx.inputs.len(),
            tx.outputs.len(),
            fee,
            change,
            pool_encoded
        );

        Ok(())
    }

    /// Re-fetch the pool wallet's UTXO set and check whether every input of
    /// `tx` is still unspent. Used to disambiguate a failed submit: inputs
    /// gone ⇒ the transaction was accepted (resubmitting would double-pay);
    /// inputs present ⇒ nothing landed and a requeue is safe. A failed probe
    /// returns `false` — fail-closed, at-most-once wins over availability.
    async fn inputs_still_unspent(
        &self,
        endpoints: &L1Endpoints,
        pool_address: &str,
        tx: &Transaction,
    ) -> bool {
        let fresh = match fetch_utxos(endpoints, pool_address, u64::MAX).await {
            Ok(u) => u,
            Err(e) => {
                warn!("payout input-probe failed ({e}) — treating submit as landed");
                return false;
            }
        };
        let unspent: std::collections::HashSet<([u8; 32], u32)> =
            fresh.iter().map(|u| (u.tx_hash, u.output_index)).collect();
        tx.inputs
            .iter()
            .all(|i| unspent.contains(&(i.previous_output.0, i.index)))
    }

    fn requeue(&self, payouts: Vec<(u64, PayoutEntry)>) {
        if payouts.is_empty() {
            return;
        }
        info!("payout_requeue count={}", payouts.len());
        let mut pool = self.pool.lock().expect("pool lock poisoned");
        pool.requeue_payouts(payouts);
    }
}

/// True only when the node explicitly refused the transaction (envelope
/// `error` field, or `result.accepted == false`). An indeterminate envelope —
/// malformed, missing fields — must NOT be treated as a rejection: the node
/// may have accepted the tx, and a resubmit would double-pay.
fn submit_explicitly_rejected(response: &serde_json::Value) -> bool {
    response
        .get("result")
        .and_then(|r| r.get("accepted"))
        .and_then(|a| a.as_bool())
        == Some(false)
        || response
            .get("error")
            .is_some_and(|v| !v.is_null() && v != &serde_json::Value::Null)
}

/// Fetch UTXOs owned by the pool wallet from the L1 node RPC.
///
/// Uses the cross-endpoint consistent view (`fetch_utxos_consistent`):
/// each node's `getUtxos` hides outputs spent by its LOCAL mempool and
/// mempools diverge, so a single-node view can offer outpoints another
/// node already spends pending — the batch would be rejected there and
/// strand as a zombie (2026-11-22 incident). The intersection only
/// yields outpoints safe to spend on every reachable node.
///
/// Only includes outputs that are mature: coinbase outputs require
/// `COINBASE_MATURITY` confirmations.
async fn fetch_utxos(
    endpoints: &L1Endpoints,
    address: &str,
    current_height: u64,
) -> Result<Vec<SpendableUtxo>> {
    let entries = endpoints.fetch_utxos_consistent(address).await?;
    let count = entries.len() as u64;

    let mut out = Vec::new();
    let mut skipped = 0u64;

    for utxo in entries {
        let tx_hash_hex = utxo.tx_hash.unwrap_or_default();
        let output_index = utxo.output_index.unwrap_or_default() as u32;
        let amount = utxo.amount.unwrap_or_default();
        let block_height = utxo.block_height.unwrap_or_default();
        let is_coinbase = utxo.is_coinbase.unwrap_or(false);

        // Skip immature coinbase outputs so the pool never builds an
        // invalid payout transaction.
        if is_coinbase && current_height.saturating_sub(block_height) < COINBASE_MATURITY {
            skipped += 1;
            continue;
        }

        let tx_hash = match hex::decode(tx_hash_hex)
            .ok()
            .and_then(|v| <[u8; 32]>::try_from(v).ok())
        {
            Some(h) => h,
            None => {
                skipped += 1;
                continue;
            }
        };

        out.push(SpendableUtxo {
            tx_hash,
            output_index,
            amount,
            address: address.to_string(),
            script: utxo.script.unwrap_or_default(),
            block_height,
            is_coinbase,
        });
    }

    let total: u64 = out.iter().map(|u| u.amount).sum();
    info!(
        "payout_utxos_fetched address={} count={}/{} available={} skipped={}",
        address,
        out.len(),
        count,
        total,
        skipped
    );

    Ok(out)
}

/// Build the `submitUtxoTransaction` JSON-RPC payload for a signed tx.
/// The same payload is reused for convergence-tracker re-submits —
/// re-submitting the identical transaction is idempotent (nodes dedupe
/// by hash).
fn submit_payload(tx: &Transaction) -> Result<serde_json::Value> {
    let tx_json = serde_json::to_value(tx)?;
    Ok(json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "submitUtxoTransaction",
        "params": { "transaction": tx_json }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rejected_envelope_allows_requeue() {
        // Explicit node rejection — nothing landed, resubmit is safe.
        assert!(submit_explicitly_rejected(&json!({
            "error": {"code": -1, "message": "double spend"}
        })));
        assert!(submit_explicitly_rejected(&json!({
            "result": {"accepted": false, "reason": "bad-txns"}
        })));
    }

    #[test]
    fn indeterminate_envelope_never_counts_as_rejection() {
        // These shapes may accompany an *accepted* tx — classifying them as
        // rejections is what produced the historical double-pay window.
        for resp in [
            json!({"result": {"tx_id": null}}),
            json!({"result": {"accepted": true}}),
            json!({"result": {}}),
            json!({}),
            json!({"error": null, "result": {"tx_id": "ab"}}),
        ] {
            assert!(!submit_explicitly_rejected(&resp), "{resp}");
        }
    }

    /// Minimal newline-delimited JSON-RPC mock matching the L1 node wire
    /// format (`rpc_client::jsonrpc_call_parsed`).
    async fn spawn_rpc_mock<F>(responder: F) -> std::net::SocketAddr
    where
        F: Fn(&serde_json::Value) -> serde_json::Value + Send + Sync + 'static,
    {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let responder = std::sync::Arc::new(responder);
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let responder = Arc::clone(&responder);
                tokio::spawn(async move {
                    let (reader, mut writer) = stream.into_split();
                    let mut reader = BufReader::new(reader);
                    let mut line = String::new();
                    if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                        return;
                    }
                    let req: serde_json::Value = serde_json::from_str(&line).unwrap_or(json!({}));
                    let resp = format!("{}\n", responder(&req));
                    let _ = writer.write_all(resp.as_bytes()).await;
                });
            }
        });
        addr
    }

    fn test_sweeper(
        rpc_addr: std::net::SocketAddr,
        hybrid_key: Option<zion_core::pqc::HybridKeypair>,
        payout_entry: PayoutEntry,
    ) -> (PayoutSweeper, Arc<Mutex<Pool>>, std::path::PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "zion_payout_p0a5_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let state_path = root.join("pplns.json");
        let wallet = hybrid_key
            .as_ref()
            .map(|k| k.address(zion_core::pqc::Network::Mainnet))
            .unwrap_or_else(|| "zion1pool".to_string());
        let config = crate::config::PoolConfig {
            l1_rpc_url: Some(format!("http://{}", rpc_addr)),
            state_path: Some(state_path.to_string_lossy().into_owned()),
            pool_address: zion_l1_types::Address::new(
                zion_l1_types::ChainId::ZionL1,
                vec![],
                wallet,
            )
            .unwrap(),
            ..crate::config::PoolConfig::default()
        };
        let pool = Arc::new(Mutex::new(Pool::new(
            config,
            Arc::new(Mutex::new(crate::telemetry::MinerTelemetryRegistry::new())),
        )));
        {
            let mut p = pool.lock().unwrap();
            p.signing_key = Some(ed25519_dalek::SigningKey::from_bytes(&[7u8; 32]));
            p.hybrid_signing_key = hybrid_key.map(Arc::new);
            // Block height recorded when reward was computed — requeue must
            // never clear this guard (otherwise the block re-distributes).
            p.mark_block_paid(777);
            p.pending_payouts.push((777, payout_entry));
            assert!(p.persist_payout_ledger());
        }
        let ledger_path =
            std::path::PathBuf::from(format!("{}.payouts.json", state_path.display()));
        (
            PayoutSweeper::new(pool.clone(), Duration::from_secs(3600)),
            pool,
            ledger_path,
        )
    }

    fn sample_payout(amount: u64) -> PayoutEntry {
        PayoutEntry {
            miner_id: "miner-1".into(),
            address: "zion1miner".into(),
            amount,
            share_count: 1,
            payout_chain: None,
            native_units: false,
            coin: None,
            revenue_event: None,
        }
    }

    #[tokio::test]
    async fn payout_sweep_requeues_on_utxo_fetch_failure() {
        let addr = spawn_rpc_mock(|req| match req["method"].as_str() {
            Some("getChainInfo") => {
                json!({"jsonrpc":"2.0","id":1,"result":{"chain_height":200_000}})
            }
            _ => json!({"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"rpc down"}}),
        })
        .await;
        let (sweeper, pool, ledger_path) = test_sweeper(addr, None, sample_payout(10_000_000));
        let result = sweeper.sweep().await;
        assert!(
            result.is_err(),
            "sweep returned Ok, pending={:?}",
            pool.lock().unwrap().pending_payouts
        );

        let p = pool.lock().unwrap();
        assert_eq!(p.pending_payouts.len(), 1, "P0-A5: payout must be requeued");
        assert_eq!(p.pending_payouts[0].1.amount, 10_000_000);
        assert!(p.is_paid_block(777), "block guard must stay");
        assert!(p.sent_payouts.is_empty(), "nothing was broadcast");
        let disk: crate::pool::PayoutLedgerState =
            serde_json::from_slice(&std::fs::read(&ledger_path).unwrap()).unwrap();
        assert_eq!(disk.pending_payouts.len(), 1);
    }

    #[tokio::test]
    async fn payout_sweep_requeues_on_batch_build_failure() {
        // Fragmented wallet: 80 × 200_000 flowers = 16M total, but hybrid
        // ML-DSA-65 witnesses cap inputs well below what 10M payout needs →
        // build_hybrid_batch_payout returns TooManyInputs. The whole batch
        // must go back to the pending ledger, not vanish.
        let utxos: Vec<_> = (0..80)
            .map(|i| {
                json!({
                    "tx_hash": format!("{:064x}", i + 1),
                    "output_index": 0,
                    "amount": 200_000u64,
                    "block_height": 1,
                    "is_coinbase": false,
                    "script_hex": "00"
                })
            })
            .collect();
        let addr = spawn_rpc_mock(move |req| match req["method"].as_str() {
            Some("getChainInfo") => {
                json!({"jsonrpc":"2.0","id":1,"result":{"chain_height":200_000}})
            }
            Some("getUtxos") => {
                json!({"jsonrpc":"2.0","id":1,"result":{"count":utxos.len(),"utxos":utxos}})
            }
            _ => json!({"jsonrpc":"2.0","id":1,"error":{"code":-1,"message":"should not submit"}}),
        })
        .await;
        let key = zion_core::pqc::HybridKeypair::from_mnemonic(
            "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about",
            zion_core::pqc::Scheme::MlDsa65,
        )
        .unwrap();
        let (sweeper, pool, ledger_path) = test_sweeper(addr, Some(key), sample_payout(10_000_000));
        let err = sweeper.sweep().await.unwrap_err();
        assert!(
            err.to_string().contains("too many inputs")
                || err.to_string().contains("failed to build"),
            "expected build failure, got: {err}"
        );
        let p = pool.lock().unwrap();
        assert_eq!(p.pending_payouts.len(), 1, "P0-A5: payout must be requeued");
        assert!(p.is_paid_block(777));
        assert!(p.sent_payouts.is_empty());
        let disk: crate::pool::PayoutLedgerState =
            serde_json::from_slice(&std::fs::read(&ledger_path).unwrap()).unwrap();
        assert_eq!(disk.pending_payouts.len(), 1);
    }
}
