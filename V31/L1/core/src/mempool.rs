//! Minimal in-memory mempool for the ZION L1 node.
//!
//! A production mempool needs feerate eviction, RBF, and DoS limits. The Alpha
//! implementation keeps the pending transaction set simple while the rest of the
//! node stack is wired together.

use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};

use tokio::sync::Mutex;
use zion_l1_types::Hash;

use crate::transaction::Transaction;
use crate::utxo::Outpoint;

/// Metadata stored for each pending transaction.
#[derive(Clone, Debug)]
pub struct MempoolEntry {
    pub tx: Transaction,
    /// Unix timestamp (seconds) when the transaction entered the mempool.
    pub received_at: u64,
}

/// Pending transaction pool.
#[derive(Default)]
pub struct Mempool {
    txs: Mutex<Vec<MempoolEntry>>,
    /// Outpoints already consumed by a mempool transaction. This prevents
    /// accepting two transactions that spend the same confirmed output.
    spent: Mutex<HashSet<Outpoint>>,
}

fn now_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Time-to-live for mempool transactions, in seconds.
///
/// `ZION_MEMPOOL_TX_TTL_SECS`, default 24 h; `0` disables expiry.
///
/// Node mempools are node-local with no peer relay, so a transaction can
/// land on a node whose template feed never selects it and sit there
/// forever — permanently hiding its inputs from `getUtxos` (the
/// 2026-11-22 pool-wallet "missing balance" incident: ~222 M ZION of
/// pending inputs made the wallet report ~12 M). Expiry bounds that
/// damage: the inputs become visible/spendable again and the pool can
/// rebuild the payout instead of waiting for a zombie that will never
/// confirm. 24 h is far beyond any legitimate mempool wait (coinbase
/// maturity is ~100 blocks ≈ 45 min at current block times).
pub fn mempool_tx_ttl_secs() -> u64 {
    static TTL: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *TTL.get_or_init(|| {
        std::env::var("ZION_MEMPOOL_TX_TTL_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(24 * 60 * 60)
    })
}

impl Mempool {
    pub fn new() -> Self {
        Self {
            txs: Mutex::new(Vec::new()),
            spent: Mutex::new(HashSet::new()),
        }
    }

    /// Add a transaction if its hash is not already present and it does not
    /// spend a mempool outpoint.
    pub async fn add(&self, tx: Transaction) {
        let hash = tx.hash();
        let mut txs = self.txs.lock().await;
        if txs.iter().any(|e| e.tx.hash() == hash) {
            return;
        }
        {
            let mut spent = self.spent.lock().await;
            for input in &tx.inputs {
                spent.insert(Outpoint::new(input.previous_output, input.index));
            }
        }
        txs.push(MempoolEntry {
            tx,
            received_at: now_seconds(),
        });
    }

    /// Return a copy of the pending transactions for block template building.
    pub async fn pending(&self) -> Vec<Transaction> {
        self.txs.lock().await.iter().map(|e| e.tx.clone()).collect()
    }

    /// Return a copy of the pending transaction entries, including metadata
    /// such as the receive timestamp.
    pub async fn pending_entries(&self) -> Vec<MempoolEntry> {
        self.txs.lock().await.clone()
    }

    /// True if the given outpoint is already spent by a mempool transaction.
    pub async fn is_spent(&self, outpoint: &Outpoint) -> bool {
        self.spent.lock().await.contains(outpoint)
    }

    /// Remove transactions included in a block.
    pub async fn remove(&self, hashes: &[Hash]) {
        let mut txs = self.txs.lock().await;
        let removed: Vec<MempoolEntry> = txs
            .drain(..)
            .filter(|e| !hashes.contains(&e.tx.hash()))
            .collect();
        // Recompute the spent set from the remaining transactions.
        let mut spent = self.spent.lock().await;
        spent.clear();
        for e in &removed {
            for input in &e.tx.inputs {
                spent.insert(Outpoint::new(input.previous_output, input.index));
            }
        }
        *txs = removed;
    }

    /// Remove a single transaction by hash.
    pub async fn remove_one(&self, hash: &Hash) {
        self.remove(&[*hash]).await;
    }

    /// Current pending count.
    pub async fn len(&self) -> usize {
        self.txs.lock().await.len()
    }

    /// True if no transactions are pending.
    pub async fn is_empty(&self) -> bool {
        self.txs.lock().await.is_empty()
    }

    /// Union of all outpoints spent by mempool transactions.
    pub async fn spent_outpoints(&self) -> HashSet<Outpoint> {
        self.spent.lock().await.clone()
    }

    /// Drop entries older than [`mempool_tx_ttl_secs`]. Returns the
    /// evicted transaction hashes. Runs the same spent-set rebuild as
    /// `remove` so the double-spend index stays consistent.
    pub async fn sweep_expired(&self) -> Vec<Hash> {
        self.sweep_expired_at(mempool_tx_ttl_secs(), now_seconds())
            .await
    }

    async fn sweep_expired_at(&self, ttl: u64, now: u64) -> Vec<Hash> {
        if ttl == 0 {
            return Vec::new();
        }
        let mut txs = self.txs.lock().await;
        let expired = txs
            .iter()
            .filter(|e| now.saturating_sub(e.received_at) > ttl)
            .count();
        if expired == 0 {
            return Vec::new();
        }
        let mut kept = Vec::with_capacity(txs.len() - expired);
        let mut evicted = Vec::with_capacity(expired);
        for e in txs.drain(..) {
            if now.saturating_sub(e.received_at) > ttl {
                evicted.push(e.tx.hash());
            } else {
                kept.push(e);
            }
        }
        let mut spent = self.spent.lock().await;
        spent.clear();
        for e in &kept {
            for input in &e.tx.inputs {
                spent.insert(Outpoint::new(input.previous_output, input.index));
            }
        }
        *txs = kept;
        evicted
    }

    /// Test hook: insert with an explicit receive timestamp.
    #[cfg(test)]
    async fn add_at(&self, tx: Transaction, received_at: u64) {
        let hash = tx.hash();
        let mut txs = self.txs.lock().await;
        if txs.iter().any(|e| e.tx.hash() == hash) {
            return;
        }
        {
            let mut spent = self.spent.lock().await;
            for input in &tx.inputs {
                spent.insert(Outpoint::new(input.previous_output, input.index));
            }
        }
        txs.push(MempoolEntry { tx, received_at });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transaction::{Transaction, TransactionInput};

    fn tx_spending(byte: u8, index: u32) -> Transaction {
        Transaction::new(
            1,
            vec![TransactionInput {
                previous_output: Hash::new([byte; 32]),
                index,
                script: vec![],
                witness: Vec::new(),
            }],
            vec![],
            vec![],
        )
    }

    #[tokio::test]
    async fn sweep_expired_drops_old_and_rebuilds_spent() {
        let mempool = Mempool::new();
        let old_tx = tx_spending(0xAA, 0);
        let fresh_tx = tx_spending(0xBB, 0);
        mempool.add_at(old_tx.clone(), 100).await;
        mempool.add_at(fresh_tx.clone(), 900).await;

        let outpoint_old = Outpoint::new(Hash::new([0xAA; 32]), 0);
        let outpoint_fresh = Outpoint::new(Hash::new([0xBB; 32]), 0);
        assert!(mempool.is_spent(&outpoint_old).await);
        assert!(mempool.is_spent(&outpoint_fresh).await);

        // ttl=500 at now=1000: old (age 900) evicted, fresh (age 100) kept.
        let evicted = mempool.sweep_expired_at(500, 1000).await;
        assert_eq!(evicted, vec![old_tx.hash()]);
        assert_eq!(mempool.len().await, 1);
        assert!(!mempool.is_spent(&outpoint_old).await);
        assert!(mempool.is_spent(&outpoint_fresh).await);
    }

    #[tokio::test]
    async fn sweep_expired_noop_when_disabled_or_fresh() {
        let mempool = Mempool::new();
        let tx = tx_spending(0xCC, 3);
        mempool.add_at(tx.clone(), 1).await;

        // ttl=0 disables expiry entirely — even ancient entries survive.
        assert!(mempool.sweep_expired_at(0, u64::MAX).await.is_empty());
        assert_eq!(mempool.len().await, 1);

        // Fresh entries survive a normal sweep.
        let fresh = tx_spending(0xDD, 0);
        mempool.add_at(fresh.clone(), 999).await;
        // tx (received_at=1) is now expired at ttl=500/now=1000 — only it
        // is evicted, the fresh one stays.
        let evicted = mempool.sweep_expired_at(500, 1000).await;
        assert_eq!(evicted, vec![tx.hash()]);
        assert_eq!(mempool.len().await, 1);
        assert!(mempool.pending_entries().await[0].tx.hash() == fresh.hash());
    }
}
