//! Non-custodial HTLC swap flow (money path).
//!
//! 1. `create_htlc_order` prices the swap and tells the user what to lock.
//!    Nothing is sent on any chain.
//! 2. The user locks the source asset with the operator as recipient.
//! 3. `confirm_source_lock` reads that lock from the chain and only then locks
//!    the target, at most once per hashlock.
//! 4. The user claims the target on-chain, revealing the preimage.
//! 5. `claim_htlc_swap` (operator only) claims the source with it.
//!
//! The operator's addresses and keys always come from the chain adapters.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use zion_l1_types::{Address, Amount, Asset, ChainFamily, ChainId, Hash};

use super::{OrderCaller, SwapExecutor};
use crate::chain::adapter::{ChainAdapter, HtlcOperator, SourceLockExpectation};
use crate::error::{MultichainError, MultichainResult};
use crate::multichain_wallet::types::{DexOrder, DexOrderStatus};
use crate::swap::htlc::{HtlcSwap, OrderLock, SourceLockDetails};
use crate::types::{Transfer, TransferDirection, TransferEndpoint};

/// A node that does not answer must not hold the HTLC guard.
const VERIFY_TIMEOUT: Duration = Duration::from_secs(30);

/// Time limits and confirmation depths of the HTLC swap.
#[derive(Clone, Debug)]
pub struct HtlcPolicy {
    /// How long an order waits for a verified source lock.
    pub order_ttl_secs: u64,
    pub min_target_lock_secs: u64,
    pub max_target_lock_secs: u64,
    pub default_target_lock_secs: u64,
    /// The source lock must outlive the target lock by at least this much.
    pub source_margin_secs: u64,
    /// Overrides [`Self::confirmations`] for every chain (tests).
    pub confirmations_override: Option<u64>,
}

impl Default for HtlcPolicy {
    fn default() -> Self {
        Self {
            order_ttl_secs: 3_600,
            min_target_lock_secs: 3_600,
            max_target_lock_secs: 12 * 3_600,
            default_target_lock_secs: 2 * 3_600,
            source_margin_secs: 6 * 3_600,
            confirmations_override: None,
        }
    }
}

impl HtlcPolicy {
    /// Defaults with `ZION_HTLC_*` env overrides. The margin never drops
    /// below one hour.
    pub fn from_env() -> Self {
        let read = |name: &str, default: u64| {
            std::env::var(name)
                .ok()
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(default)
        };
        let d = Self::default();
        Self {
            order_ttl_secs: read("ZION_HTLC_ORDER_TTL_SECS", d.order_ttl_secs),
            min_target_lock_secs: read("ZION_HTLC_TARGET_MIN_SECS", d.min_target_lock_secs),
            max_target_lock_secs: read("ZION_HTLC_TARGET_MAX_SECS", d.max_target_lock_secs),
            default_target_lock_secs: d.default_target_lock_secs,
            source_margin_secs: read("ZION_HTLC_SOURCE_MARGIN_SECS", d.source_margin_secs)
                .max(3_600),
            confirmations_override: None,
        }
    }

    /// Depth a source lock needs. `ZION_HTLC_CONFIRMATIONS_<CHAIN>` (e.g.
    /// `..._ZION_L1`) overrides the default; never below 1.
    pub fn confirmations(&self, chain: ChainId) -> u64 {
        if let Some(n) = self.confirmations_override {
            return n.max(1);
        }
        let env = format!(
            "ZION_HTLC_CONFIRMATIONS_{}",
            chain.as_str().to_ascii_uppercase().replace('-', "_")
        );
        let default = match chain {
            ChainId::ZionL1 => 10,
            ChainId::Ethereum => 12,
            ChainId::Bsc => 20,
            ChainId::Polygon => 64,
            _ => 30,
        };
        std::env::var(env)
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(default)
            .max(1)
    }
}

/// What the user asks for. It carries no operator address or key.
#[derive(Debug, Clone)]
pub struct HtlcSwapRequest {
    pub amount_in: Amount,
    pub min_amount_out: Amount,
    pub hashlock: Hash,
    /// How long the target stays claimable, counted from the target lock.
    pub target_lock_secs: Option<u64>,
    pub target_recipient: Address,
    /// User's claim key for a ZION L1 target.
    pub target_claimant_pubkey: Option<[u8; 32]>,
    /// User's refund key for a ZION L1 source.
    pub source_refund_pubkey: Option<[u8; 32]>,
}

/// Terms fixed when the order is created.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct HtlcTerms {
    from: Asset,
    to: Asset,
    target_lock_secs: u64,
    target_recipient: Address,
    target_claimant_pubkey: Option<[u8; 32]>,
    source_refund_pubkey: Option<[u8; 32]>,
}

/// What the user has to lock, and how.
#[derive(Debug, Clone, Serialize)]
pub struct SourceLockInstructions {
    pub chain: String,
    /// Operator address that must be the recipient of the lock.
    pub recipient: String,
    /// ZION L1: claimant key of the HTLC script.
    pub claimant_pubkey_hex: Option<String>,
    /// EVM: HTLC contract to call.
    pub contract: Option<String>,
    /// EVM: the lock id must equal the hashlock.
    pub lock_id: String,
    /// In base units of the source asset.
    pub min_amount: String,
    /// A lock expiring earlier than this is rejected.
    pub min_expires_at: u64,
    /// The source lock must be confirmed and reported before this.
    pub deadline: u64,
    pub confirmations: u64,
}

fn invalid(message: impl Into<String>) -> MultichainError {
    MultichainError::Validation(message.into())
}

fn now_secs() -> u64 {
    chrono::Utc::now().timestamp().max(0) as u64
}

impl SwapExecutor {
    fn htlc_coordinator(&self) -> MultichainResult<&HtlcSwap> {
        self.htlc.as_ref().ok_or_else(|| {
            MultichainError::Unsupported("HTLC swap coordinator not configured".to_string())
        })
    }

    fn htlc_chain(&self, asset: &Asset) -> MultichainResult<(&dyn ChainAdapter, HtlcOperator)> {
        let chain = asset.id.chain;
        let adapter = self
            .adapters
            .get(chain)
            .ok_or_else(|| MultichainError::AdapterNotFound(chain.as_str().to_string()))?;
        if !adapter.supports_htlc_asset(asset) {
            return Err(MultichainError::Unsupported(format!(
                "HTLC not supported for {}",
                asset.id
            )));
        }
        let operator = adapter.htlc_operator()?;
        Ok((adapter, operator))
    }

    /// The server's own definition of a pooled asset (decimals included).
    async fn pooled_asset(&self, asset: &Asset) -> MultichainResult<Asset> {
        self.router
            .read()
            .await
            .find_asset(&asset.id)
            .ok_or_else(|| invalid(format!("no pool for asset {}", asset.id)))
    }

    async fn load_terms(&self, order_id: &str) -> MultichainResult<HtlcTerms> {
        let json = self
            .db
            .lock()
            .await
            .load_htlc_order_terms(order_id)?
            .ok_or_else(|| invalid(format!("order {order_id} has no HTLC terms")))?;
        serde_json::from_str(&json)
            .map_err(|e| MultichainError::Internal(format!("decode HTLC terms: {e}")))
    }

    async fn load_owned_order(
        &self,
        caller: &OrderCaller,
        order_id: &str,
    ) -> MultichainResult<DexOrder> {
        let order = self
            .get_order(order_id)
            .await?
            .ok_or_else(|| invalid(format!("order {order_id} not found")))?;
        caller.authorize(&order)?;
        Ok(order)
    }

    /// Create an HTLC swap order. Sends nothing on-chain.
    pub async fn create_htlc_order(
        &self,
        user_id: &str,
        from: &Asset,
        to: &Asset,
        req: &HtlcSwapRequest,
    ) -> MultichainResult<(DexOrder, SourceLockInstructions)> {
        let htlc = self.htlc_coordinator()?;
        let _serial = self.htlc_guard.lock().await;

        let from = self.pooled_asset(from).await?;
        let to = self.pooled_asset(to).await?;
        if from.id.chain == to.id.chain {
            return Err(invalid("HTLC swap needs two different chains"));
        }
        let (_, source_operator) = self.htlc_chain(&from)?;
        let (_, target_operator) = self.htlc_chain(&to)?;

        if req.amount_in.0 == 0 {
            return Err(invalid("amount_in must be positive"));
        }
        if req.target_recipient.chain != to.id.chain {
            return Err(invalid("target recipient is on another chain"));
        }
        let source_refund_pubkey = match from.id.chain.family() {
            ChainFamily::Zion => {
                let pk = req
                    .source_refund_pubkey
                    .ok_or_else(|| invalid("source_refund_pubkey required for a ZION source"))?;
                if Some(pk) == source_operator.pubkey {
                    return Err(invalid("source refund key must be the user's"));
                }
                if u64::try_from(req.amount_in.0).is_err() {
                    return Err(invalid("amount_in out of range"));
                }
                Some(pk)
            }
            _ => None,
        };
        let target_claimant_pubkey = match to.id.chain.family() {
            ChainFamily::Zion => {
                let pk = req
                    .target_claimant_pubkey
                    .ok_or_else(|| invalid("target_claimant_pubkey required for a ZION target"))?;
                if Some(pk) == target_operator.pubkey {
                    return Err(invalid("target claim key must be the user's"));
                }
                // The L1 script pays `derive_address(claimant)`, nothing else.
                if zion_core::crypto::derive_address(&pk) != req.target_recipient.encoded {
                    return Err(invalid("target_recipient does not match the claim key"));
                }
                Some(pk)
            }
            _ => None,
        };
        let target_lock_secs = req
            .target_lock_secs
            .unwrap_or(self.htlc_policy.default_target_lock_secs);
        if !(self.htlc_policy.min_target_lock_secs..=self.htlc_policy.max_target_lock_secs)
            .contains(&target_lock_secs)
        {
            return Err(invalid(format!(
                "target_lock_secs must be between {} and {}",
                self.htlc_policy.min_target_lock_secs, self.htlc_policy.max_target_lock_secs
            )));
        }

        // The order → HTLC record link is the hashlock alone, and hashlocks
        // are public once locked on-chain: one user and one record each.
        let hash_hex = req.hashlock.to_hex();
        let owners = self
            .db
            .lock()
            .await
            .load_dex_order_owners_by_htlc_hash(&hash_hex)?;
        if owners.iter().any(|owner| owner != user_id)
            || htlc.find_record(&hash_hex).await?.is_some()
        {
            return Err(MultichainError::Forbidden(
                "hashlock is already in use".to_string(),
            ));
        }

        let quote = self.quote(&from, &to, req.amount_in).await?;
        if quote.expected_out < req.min_amount_out {
            return Err(invalid(format!(
                "slippage: expected {} but min was {}",
                quote.expected_out.0, req.min_amount_out.0
            )));
        }

        let order = DexOrder {
            id: uuid::Uuid::new_v4().to_string(),
            user_id: user_id.to_string(),
            from_asset_key: from.id.to_string(),
            to_asset_key: to.id.to_string(),
            amount_in: req.amount_in,
            amount_out: quote.expected_out,
            min_amount_out: req.min_amount_out,
            recipient_address: Some(req.target_recipient.encoded.clone()),
            route: quote.route.iter().map(|a| a.to_string()).collect(),
            tx_hash: None,
            htlc_hash: Some(hash_hex.clone()),
            status: DexOrderStatus::HtlcAwaitingSource,
            created_at: chrono::Utc::now(),
            executed_at: None,
        };
        let terms = HtlcTerms {
            from: from.clone(),
            to,
            target_lock_secs,
            target_recipient: req.target_recipient.clone(),
            target_claimant_pubkey,
            source_refund_pubkey,
        };
        let terms_json = serde_json::to_string(&terms)
            .map_err(|e| MultichainError::Internal(format!("encode HTLC terms: {e}")))?;
        {
            let db = self.db.lock().await;
            db.save_htlc_order_terms(&order.id, &terms_json)?;
            db.save_dex_order(&order)?;
        }

        let deadline = now_secs() + self.htlc_policy.order_ttl_secs;
        let instructions = SourceLockInstructions {
            chain: from.id.chain.as_str().to_string(),
            recipient: source_operator.address.encoded.clone(),
            claimant_pubkey_hex: source_operator.pubkey.map(hex::encode),
            contract: source_operator.contract.clone(),
            lock_id: hash_hex,
            min_amount: req.amount_in.0.to_string(),
            // Still acceptable if the lock is reported at the deadline.
            min_expires_at: deadline + target_lock_secs + self.htlc_policy.source_margin_secs,
            deadline,
            confirmations: self.htlc_policy.confirmations(from.id.chain),
        };
        Ok((order, instructions))
    }

    /// Verify the user's source lock on-chain and, if it holds, lock the
    /// target. Safe to repeat: at most one target lock is ever sent.
    pub async fn confirm_source_lock(
        &self,
        caller: &OrderCaller,
        order_id: &str,
        source_lock_tx_id: Option<&str>,
        source_expires_at: Option<u64>,
    ) -> MultichainResult<DexOrder> {
        let htlc = self.htlc_coordinator()?;
        let _serial = self.htlc_guard.lock().await;

        let mut order = self.load_owned_order(caller, order_id).await?;
        if !matches!(
            order.status,
            DexOrderStatus::HtlcAwaitingSource | DexOrderStatus::HtlcLocked
        ) {
            return Err(invalid(format!(
                "order {order_id} is {}, not awaiting a source lock",
                order.status
            )));
        }
        let hash_hex = order
            .htlc_hash
            .clone()
            .ok_or_else(|| invalid("order missing htlc_hash"))?;
        let hashlock = Hash::from_hex(&hash_hex).ok_or_else(|| invalid("invalid htlc_hash"))?;

        if let Some(record) = htlc.find_record(&hash_hex).await? {
            if record.order_id.as_deref() != Some(order_id) {
                return Err(MultichainError::Forbidden(
                    "hashlock is already in use".to_string(),
                ));
            }
            if record.lock_tx_id.is_empty() {
                return Err(invalid(
                    "target lock was started but its outcome is unknown — operator must reconcile",
                ));
            }
            // Already locked (possibly a crash before the order was saved).
            if order.status != DexOrderStatus::HtlcLocked {
                order.status = DexOrderStatus::HtlcLocked;
                order.tx_hash = Some(record.lock_tx_id);
                self.save_order(&order).await?;
            }
            return Ok(order);
        }
        if order.status != DexOrderStatus::HtlcAwaitingSource {
            return Err(invalid(format!("order {order_id} has no HTLC record")));
        }

        let age = (chrono::Utc::now() - order.created_at).num_seconds().max(0) as u64;
        if age >= self.htlc_policy.order_ttl_secs {
            return Err(invalid(
                "order expired — refund the source lock after its timelock",
            ));
        }

        let terms = self.load_terms(order_id).await?;
        let (source_adapter, source_operator) = self.htlc_chain(&terms.from)?;
        let (_, target_operator) = self.htlc_chain(&terms.to)?;

        let min_expires_at =
            now_secs() + terms.target_lock_secs + self.htlc_policy.source_margin_secs;
        let expectation = SourceLockExpectation {
            hashlock,
            asset: terms.from.clone(),
            min_amount: order.amount_in,
            min_expires_at,
            min_confirmations: self.htlc_policy.confirmations(terms.from.id.chain),
            refund_pubkey: terms.source_refund_pubkey,
            lock_tx_id: source_lock_tx_id.map(str::to_string),
            expires_at: source_expires_at,
        };
        let verified = tokio::time::timeout(
            VERIFY_TIMEOUT,
            source_adapter.verify_source_lock(&expectation),
        )
        .await
        .map_err(|_| invalid("source lock not verified: node timed out"))??;

        // Price again so a late lock cannot take a stale rate; never more than
        // what was quoted at creation.
        let current = self
            .quote(&terms.from, &terms.to, order.amount_in)
            .await?
            .expected_out;
        let amount_out = current.min(order.amount_out);
        if amount_out < order.min_amount_out {
            return Err(invalid(format!(
                "slippage: price moved to {} below min {}",
                amount_out.0, order.min_amount_out.0
            )));
        }
        if terms.to.id.chain == ChainId::ZionL1 && u64::try_from(amount_out.0).is_err() {
            return Err(invalid("amount_out out of range"));
        }

        let expires_at = i64::try_from(verified.expires_at)
            .map_err(|_| invalid("source expiry out of range"))?;
        let mut transfer = Transfer::new(
            format!("htlc-lock-{hash_hex}"),
            TransferDirection::Htlc,
            TransferEndpoint {
                address: target_operator.address.clone(),
                asset: terms.to.clone(),
                amount: amount_out,
            },
            TransferEndpoint {
                address: terms.target_recipient.clone(),
                asset: terms.to.clone(),
                amount: amount_out,
            },
        );
        transfer.hashlock = Some(hashlock);
        transfer.timelock = Some(now_secs() + terms.target_lock_secs);
        transfer.source_pubkey = target_operator.pubkey; // refund: operator
        transfer.target_pubkey = terms.target_claimant_pubkey;

        order.amount_out = amount_out;
        self.save_order(&order).await?;

        let outcome = htlc
            .lock_for_order(
                &mut transfer,
                OrderLock {
                    order_id: order.id.clone(),
                    source: SourceLockDetails {
                        chain: terms.from.id.chain,
                        address: verified.sender,
                        lock_tx_id: verified.lock_tx_id,
                        amount: u64::try_from(verified.amount.0).unwrap_or(u64::MAX),
                        expires_at,
                        refund_pubkey: terms.source_refund_pubkey,
                        claimant_pubkey: source_operator.pubkey,
                    },
                },
            )
            .await?;

        order.status = DexOrderStatus::HtlcLocked;
        order.tx_hash = Some(outcome.lock_tx_id);
        self.save_order(&order).await?;
        Ok(order)
    }

    /// Claim the user's source lock with the revealed preimage. Operator only;
    /// asset, amount and recipient come from the order and the adapter.
    pub async fn claim_htlc_swap(
        &self,
        caller: &OrderCaller,
        order_id: &str,
        secret: &[u8],
    ) -> MultichainResult<DexOrder> {
        let htlc = self.htlc_coordinator()?;
        if !matches!(caller, OrderCaller::Operator) {
            return Err(MultichainError::Forbidden(
                "only the operator claims the source lock".to_string(),
            ));
        }
        // Not under `htlc_guard`: a claim is time-critical, and the record's
        // Claiming marker already stops a second broadcast.

        let mut order = self.load_owned_order(caller, order_id).await?;
        if order.status != DexOrderStatus::HtlcLocked {
            return Err(invalid(format!(
                "order {order_id} is not in htlc_locked state"
            )));
        }
        let hash_hex = order
            .htlc_hash
            .clone()
            .ok_or_else(|| invalid("order missing htlc_hash"))?;
        let record = htlc
            .find_record(&hash_hex)
            .await?
            .ok_or_else(|| MultichainError::TransferNotFound(hash_hex.clone()))?;
        if record.order_id.as_deref() != Some(order_id) {
            return Err(invalid("HTLC record does not belong to this order"));
        }

        let terms = self.load_terms(order_id).await?;
        let (_, operator) = self.htlc_chain(&terms.from)?;
        let endpoint = TransferEndpoint {
            address: operator.address.clone(),
            asset: terms.from.clone(),
            amount: order.amount_in,
        };
        let mut transfer = Transfer::new(
            format!("htlc-claim-{hash_hex}"),
            TransferDirection::Htlc,
            endpoint.clone(),
            endpoint,
        );
        transfer.hashlock = Hash::from_hex(&hash_hex);

        htlc.claim_source(secret, &operator.address.encoded, &mut transfer)
            .await?;

        order.status = DexOrderStatus::HtlcSettled;
        order.tx_hash = htlc
            .get_record(&hash_hex)
            .await
            .and_then(|r| r.release_tx_id);
        order.executed_at = Some(chrono::Utc::now());
        self.save_order(&order).await?;
        Ok(order)
    }
}

/// Recording HTLC adapter shared by the flow and HTTP tests.
#[cfg(test)]
pub(crate) mod testing {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex as StdMutex};

    use async_trait::async_trait;
    use zion_l1_types::{Address, Amount, ChainFamily, ChainId, Hash};

    use crate::chain::adapter::{
        ChainAdapter, DepositEvent, HtlcOperator, SourceLockExpectation, VerifiedSourceLock,
    };
    use crate::error::{MultichainError, MultichainResult};
    use crate::types::Transfer;

    #[derive(Default)]
    pub(crate) struct MockState {
        /// Every `execute_outbound` call.
        pub sent: StdMutex<Vec<Transfer>>,
        /// Every source lock the executor asked to verify.
        pub checked: StdMutex<Vec<SourceLockExpectation>>,
        /// Make verification fail.
        pub reject_source: AtomicBool,
        /// Make the broadcast fail.
        pub fail_send: AtomicBool,
    }

    pub(crate) struct MockHtlcAdapter {
        pub chain: ChainId,
        pub htlc: bool,
        pub state: Arc<MockState>,
    }

    impl MockHtlcAdapter {
        pub(crate) fn new(chain: ChainId) -> (Box<Self>, Arc<MockState>) {
            let state = Arc::new(MockState::default());
            let adapter = Box::new(Self {
                chain,
                htlc: true,
                state: Arc::clone(&state),
            });
            (adapter, state)
        }
    }

    pub(crate) fn operator_pubkey() -> [u8; 32] {
        ed25519_dalek::SigningKey::from_bytes(&[7u8; 32])
            .verifying_key()
            .to_bytes()
    }

    pub(crate) fn operator_address(chain: ChainId) -> Address {
        let (bytes, encoded) = if chain == ChainId::ZionL1 {
            let address = zion_core::crypto::derive_address(&operator_pubkey());
            (address.as_bytes().to_vec(), address)
        } else {
            (vec![0xaa; 20], format!("0x{}", "aa".repeat(20)))
        };
        Address::new(chain, bytes, encoded).unwrap()
    }

    #[async_trait]
    impl ChainAdapter for MockHtlcAdapter {
        fn name(&self) -> &str {
            "mock-htlc"
        }
        fn family(&self) -> ChainFamily {
            self.chain.family()
        }
        async fn health_check(&self) -> MultichainResult<bool> {
            Ok(true)
        }
        async fn watch_events(&self) -> MultichainResult<Vec<DepositEvent>> {
            Ok(Vec::new())
        }
        async fn current_height(&self) -> MultichainResult<u64> {
            Ok(100)
        }
        async fn confirmations(&self, _tx: &Hash) -> MultichainResult<u64> {
            // A just-broadcast lock is not mined yet.
            Ok(0)
        }
        async fn send_payment(&self, _to: &Address, _amount: Amount) -> MultichainResult<Hash> {
            panic!("HTLC flow must never send a plain payment")
        }
        async fn balance(&self, _address: &Address) -> MultichainResult<Amount> {
            Ok(Amount::ZERO)
        }
        fn supports_htlc(&self) -> bool {
            self.htlc
        }
        fn htlc_operator(&self) -> MultichainResult<HtlcOperator> {
            let zion = self.chain == ChainId::ZionL1;
            Ok(HtlcOperator {
                address: operator_address(self.chain),
                pubkey: zion.then(operator_pubkey),
                contract: (!zion).then(|| format!("0x{}", "cc".repeat(20))),
            })
        }
        async fn verify_source_lock(
            &self,
            expected: &SourceLockExpectation,
        ) -> MultichainResult<VerifiedSourceLock> {
            self.state.checked.lock().unwrap().push(expected.clone());
            if self.state.reject_source.load(Ordering::SeqCst) {
                return Err(MultichainError::Validation(
                    "source lock not verified: mock".to_string(),
                ));
            }
            Ok(VerifiedSourceLock {
                lock_tx_id: "ab".repeat(32),
                amount: expected.min_amount,
                expires_at: expected.expires_at.unwrap_or(expected.min_expires_at + 60),
                sender: "user".to_string(),
            })
        }
        async fn execute_outbound(&self, transfer: &Transfer) -> MultichainResult<Hash> {
            tokio::task::yield_now().await;
            if self.state.fail_send.load(Ordering::SeqCst) {
                return Err(MultichainError::Internal("rpc read failed".to_string()));
            }
            self.state.sent.lock().unwrap().push(transfer.clone());
            Ok(Hash([7u8; 32]))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;
    use std::sync::Arc;

    use sha2::{Digest, Sha256};
    use tokio::sync::{Mutex, RwLock};

    use super::testing::*;
    use super::*;
    use crate::chain::ChainAdapterRegistry;
    use crate::db::Db;
    use crate::multichain_wallet::ledger::WalletLedger;
    use crate::swap::dex::{DexRouter, Pool};
    use crate::swap::htlc::SwapState;

    const SECRET: [u8; 32] = [0xAB; 32];
    const USER_PK: [u8; 32] = [9u8; 32];

    struct Harness {
        exec: SwapExecutor,
        htlc: HtlcSwap,
        router: Arc<RwLock<DexRouter>>,
        base: Arc<MockState>,
        zion: Arc<MockState>,
    }

    fn eth() -> Asset {
        Asset::native(ChainId::Base, "ETH", 18, "Ether")
    }

    fn zion() -> Asset {
        Asset::native(ChainId::ZionL1, "ZION", 6, "ZION")
    }

    fn pool(reserve_eth: u128, reserve_zion: u128) -> Pool {
        Pool {
            id: 1,
            asset_a: eth(),
            asset_b: zion(),
            reserve_a: Amount::new(reserve_eth),
            reserve_b: Amount::new(reserve_zion),
            fee_bps: 30,
            amm_pair: None,
            amm_factory: None,
        }
    }

    fn harness_with(policy: HtlcPolicy) -> Harness {
        let db = Arc::new(Mutex::new(Db::open_in_memory().unwrap()));
        let (base_adapter, base) = MockHtlcAdapter::new(ChainId::Base);
        let (zion_adapter, zion_state) = MockHtlcAdapter::new(ChainId::ZionL1);
        let mut registry = ChainAdapterRegistry::new();
        registry.register(ChainId::Base, base_adapter);
        registry.register(ChainId::ZionL1, zion_adapter);
        let (btc, _) = MockHtlcAdapter::new(ChainId::Bitcoin);
        registry.register(
            ChainId::Bitcoin,
            Box::new(MockHtlcAdapter {
                htlc: false,
                ..*btc
            }),
        );
        let registry = Arc::new(registry);

        let mut dex = DexRouter::new();
        dex.add_pool(pool(100_000_000_000_000_000_000, 1_000_000_000_000));
        dex.add_bridge_edge(
            Asset::native(ChainId::Bitcoin, "BTC", 8, "Bitcoin"),
            zion(),
            0,
        );
        let router = Arc::new(RwLock::new(dex));

        let htlc = HtlcSwap::with_db(Arc::clone(&registry), Arc::clone(&db));
        let exec = SwapExecutor::new(
            Arc::clone(&db),
            registry,
            WalletLedger::new(db),
            Arc::clone(&router),
        )
        .with_htlc(htlc.clone())
        .with_htlc_policy(policy);
        Harness {
            exec,
            htlc,
            router,
            base,
            zion: zion_state,
        }
    }

    fn harness() -> Harness {
        harness_with(HtlcPolicy::default())
    }

    fn hashlock(secret: [u8; 32]) -> Hash {
        Hash::new(Sha256::digest(secret).into())
    }

    /// ETH on Base → ZION on L1.
    fn eth_to_zion(secret: [u8; 32]) -> HtlcSwapRequest {
        let recipient = zion_core::crypto::derive_address(&USER_PK);
        HtlcSwapRequest {
            amount_in: Amount::new(1_000_000_000_000_000_000),
            min_amount_out: Amount::new(1),
            hashlock: hashlock(secret),
            target_lock_secs: None,
            target_recipient: Address::new(
                ChainId::ZionL1,
                recipient.as_bytes().to_vec(),
                recipient,
            )
            .unwrap(),
            target_claimant_pubkey: Some(USER_PK),
            source_refund_pubkey: None,
        }
    }

    async fn order(h: &Harness, user: &str, secret: [u8; 32]) -> DexOrder {
        h.exec
            .create_htlc_order(user, &eth(), &zion(), &eth_to_zion(secret))
            .await
            .unwrap()
            .0
    }

    fn user(id: &str) -> OrderCaller {
        OrderCaller::User(id.to_string())
    }

    async fn confirm(h: &Harness, caller: &OrderCaller, id: &str) -> MultichainResult<DexOrder> {
        h.exec.confirm_source_lock(caller, id, None, None).await
    }

    fn sent(state: &MockState) -> usize {
        state.sent.lock().unwrap().len()
    }

    #[tokio::test]
    async fn creating_an_order_sends_nothing() {
        let h = harness();
        let (order, lock) = h
            .exec
            .create_htlc_order("owner", &eth(), &zion(), &eth_to_zion(SECRET))
            .await
            .unwrap();
        assert_eq!(order.status, DexOrderStatus::HtlcAwaitingSource);
        assert_eq!(sent(&h.base) + sent(&h.zion), 0);
        assert_eq!(lock.recipient, operator_address(ChainId::Base).encoded);
        assert_eq!(lock.lock_id, hashlock(SECRET).to_hex());
        assert!(h
            .htlc
            .get_record(&hashlock(SECRET).to_hex())
            .await
            .is_none());
    }

    #[tokio::test]
    async fn unverified_source_lock_locks_nothing() {
        let h = harness();
        let order = order(&h, "owner", SECRET).await;
        h.base.reject_source.store(true, Ordering::SeqCst);

        assert!(confirm(&h, &user("owner"), &order.id).await.is_err());
        // Neither can the operator skip the check.
        assert!(confirm(&h, &OrderCaller::Operator, &order.id)
            .await
            .is_err());

        assert_eq!(sent(&h.zion), 0);
        let stored = h.exec.get_order(&order.id).await.unwrap().unwrap();
        assert_eq!(stored.status, DexOrderStatus::HtlcAwaitingSource);
        assert!(h
            .htlc
            .get_record(&hashlock(SECRET).to_hex())
            .await
            .is_none());
    }

    #[tokio::test]
    async fn verified_source_lock_locks_target_once_with_operator_refund_key() {
        let h = harness();
        let order = order(&h, "owner", SECRET).await;
        let locked = confirm(&h, &user("owner"), &order.id).await.unwrap();
        assert_eq!(locked.status, DexOrderStatus::HtlcLocked);

        let expected = h.base.checked.lock().unwrap()[0].clone();
        assert_eq!(expected.min_amount, order.amount_in);
        assert_eq!(expected.hashlock, hashlock(SECRET));
        assert_eq!(expected.min_confirmations, 30);
        let now = now_secs();
        assert!(expected.min_expires_at >= now + 8 * 3_600 - 5);

        {
            let transfers = h.zion.sent.lock().unwrap();
            assert_eq!(transfers.len(), 1);
            assert_eq!(transfers[0].source_pubkey, Some(operator_pubkey()));
            assert_eq!(transfers[0].target_pubkey, Some(USER_PK));
            assert_eq!(transfers[0].source.amount, locked.amount_out);
            assert!(transfers[0].timelock.unwrap() + 6 * 3_600 <= expected.min_expires_at + 5);
        }

        // Repeating is a no-op even though the lock is still unconfirmed.
        let again = confirm(&h, &user("owner"), &order.id).await.unwrap();
        assert_eq!(again.tx_hash, locked.tx_hash);
        assert_eq!(sent(&h.zion), 1);
    }

    #[tokio::test]
    async fn concurrent_confirmations_send_one_lock() {
        let h = harness();
        let order = order(&h, "owner", SECRET).await;
        let caller = user("owner");
        let (a, b) = tokio::join!(
            confirm(&h, &caller, &order.id),
            confirm(&h, &caller, &order.id)
        );
        assert!(a.is_ok() && b.is_ok());
        assert_eq!(sent(&h.zion), 1);
    }

    #[tokio::test]
    async fn coordinator_reserves_the_hashlock_before_broadcasting() {
        let h = harness();
        let lock = || {
            let end = TransferEndpoint {
                address: operator_address(ChainId::ZionL1),
                asset: zion(),
                amount: Amount::new(5),
            };
            let mut t = Transfer::new(
                format!("htlc-lock-{}", hashlock(SECRET).to_hex()),
                TransferDirection::Htlc,
                end.clone(),
                end,
            );
            t.hashlock = Some(hashlock(SECRET));
            t.timelock = Some(now_secs() + 3_600);
            t.source_pubkey = Some(operator_pubkey());
            t.target_pubkey = Some(USER_PK);
            t
        };
        let details = || OrderLock {
            order_id: "o".to_string(),
            source: SourceLockDetails {
                chain: ChainId::Base,
                address: "user".to_string(),
                lock_tx_id: "tx".to_string(),
                amount: 1,
                expires_at: 4_000_000_000,
                refund_pubkey: None,
                claimant_pubkey: None,
            },
        };
        let (mut a, mut b) = (lock(), lock());
        let (ra, rb) = tokio::join!(
            h.htlc.lock_for_order(&mut a, details()),
            h.htlc.lock_for_order(&mut b, details())
        );
        assert!(ra.is_ok() != rb.is_ok());
        assert_eq!(sent(&h.zion), 1);
    }

    #[tokio::test]
    async fn failed_broadcast_is_never_resent() {
        let h = harness();
        let order = order(&h, "owner", SECRET).await;
        h.zion.fail_send.store(true, Ordering::SeqCst);
        assert!(confirm(&h, &user("owner"), &order.id).await.is_err());
        let hash_hex = hashlock(SECRET).to_hex();
        assert_eq!(
            h.htlc.get_record(&hash_hex).await.unwrap().state,
            SwapState::Locking
        );

        h.zion.fail_send.store(false, Ordering::SeqCst);
        assert!(confirm(&h, &user("owner"), &order.id).await.is_err());
        assert_eq!(sent(&h.zion), 0);
    }

    #[tokio::test]
    async fn foreign_user_cannot_confirm() {
        let h = harness();
        let order = order(&h, "owner", SECRET).await;
        let err = confirm(&h, &user("attacker"), &order.id).await;
        assert!(matches!(err, Err(MultichainError::Forbidden(_))));
        assert!(h.base.checked.lock().unwrap().is_empty());
        assert_eq!(sent(&h.zion), 0);
    }

    #[tokio::test]
    async fn one_source_lock_pays_one_order() {
        let h = harness();
        let first = order(&h, "owner", SECRET).await;
        let second = order(&h, "owner", SECRET).await;
        confirm(&h, &user("owner"), &first.id).await.unwrap();
        let err = confirm(&h, &user("owner"), &second.id).await;
        assert!(matches!(err, Err(MultichainError::Forbidden(_))));
        assert_eq!(sent(&h.zion), 1);

        // And nobody else can open an order on that hashlock.
        let err = h
            .exec
            .create_htlc_order("attacker", &eth(), &zion(), &eth_to_zion(SECRET))
            .await;
        assert!(matches!(err, Err(MultichainError::Forbidden(_))));
    }

    #[tokio::test]
    async fn expired_order_locks_nothing() {
        let h = harness_with(HtlcPolicy {
            order_ttl_secs: 0,
            ..HtlcPolicy::default()
        });
        let order = order(&h, "owner", SECRET).await;
        assert!(confirm(&h, &user("owner"), &order.id).await.is_err());
        assert_eq!(sent(&h.zion), 0);
    }

    #[tokio::test]
    async fn price_below_minimum_at_lock_time_locks_nothing() {
        let h = harness();
        let mut req = eth_to_zion(SECRET);
        let quoted = h
            .exec
            .quote(&eth(), &zion(), req.amount_in)
            .await
            .unwrap()
            .expected_out;
        req.min_amount_out = quoted;
        let (order, _) = h
            .exec
            .create_htlc_order("owner", &eth(), &zion(), &req)
            .await
            .unwrap();
        h.router
            .write()
            .await
            .add_pool(pool(100_000_000_000_000_000_000, 500_000_000_000));

        assert!(confirm(&h, &user("owner"), &order.id).await.is_err());
        assert_eq!(sent(&h.zion), 0);
    }

    #[tokio::test]
    async fn a_better_price_never_raises_the_quoted_amount() {
        let h = harness();
        let order = order(&h, "owner", SECRET).await;
        h.router
            .write()
            .await
            .add_pool(pool(100_000_000_000_000_000_000, 2_000_000_000_000));
        let locked = confirm(&h, &user("owner"), &order.id).await.unwrap();
        assert_eq!(locked.amount_out, order.amount_out);
    }

    #[tokio::test]
    async fn unsupported_requests_are_refused_at_creation() {
        let h = harness();
        let btc = Asset::native(ChainId::Bitcoin, "BTC", 8, "Bitcoin");
        let err = h
            .exec
            .create_htlc_order("owner", &btc, &zion(), &eth_to_zion(SECRET))
            .await;
        assert!(matches!(err, Err(MultichainError::Unsupported(_))));

        let err = h
            .exec
            .create_htlc_order("owner", &zion(), &zion(), &eth_to_zion(SECRET))
            .await;
        assert!(err.is_err(), "same chain");

        let mut req = eth_to_zion(SECRET);
        req.target_claimant_pubkey = Some([8u8; 32]);
        assert!(h
            .exec
            .create_htlc_order("owner", &eth(), &zion(), &req)
            .await
            .is_err());

        for secs in [60, 100 * 3_600] {
            let mut req = eth_to_zion(SECRET);
            req.target_lock_secs = Some(secs);
            assert!(h
                .exec
                .create_htlc_order("owner", &eth(), &zion(), &req)
                .await
                .is_err());
        }
    }

    /// ZION source: the user's refund key is required and may not be ours.
    #[tokio::test]
    async fn zion_source_passes_the_lock_reference_to_verification() {
        let h = harness();
        let recipient = format!("0x{}", "22".repeat(20));
        let mut req = HtlcSwapRequest {
            amount_in: Amount::new(1_000_000),
            min_amount_out: Amount::new(1),
            hashlock: hashlock(SECRET),
            target_lock_secs: None,
            target_recipient: Address::new(ChainId::Base, vec![0x22; 20], recipient).unwrap(),
            target_claimant_pubkey: None,
            source_refund_pubkey: None,
        };
        for bad in [None, Some(operator_pubkey())] {
            req.source_refund_pubkey = bad;
            assert!(h
                .exec
                .create_htlc_order("owner", &zion(), &eth(), &req)
                .await
                .is_err());
        }
        req.source_refund_pubkey = Some(USER_PK);
        let (order, lock) = h
            .exec
            .create_htlc_order("owner", &zion(), &eth(), &req)
            .await
            .unwrap();
        assert_eq!(
            lock.claimant_pubkey_hex,
            Some(hex::encode(operator_pubkey()))
        );

        h.exec
            .confirm_source_lock(
                &user("owner"),
                &order.id,
                Some("lock-tx"),
                Some(4_000_000_000),
            )
            .await
            .unwrap();
        let expected = h.zion.checked.lock().unwrap()[0].clone();
        assert_eq!(expected.refund_pubkey, Some(USER_PK));
        assert_eq!(expected.lock_tx_id.as_deref(), Some("lock-tx"));
        assert_eq!(expected.expires_at, Some(4_000_000_000));
        assert_eq!(expected.min_confirmations, 10);
        assert_eq!(sent(&h.base), 1);
    }

    #[tokio::test]
    async fn only_the_operator_claims_the_source_to_its_own_address() {
        let h = harness();
        let order = order(&h, "owner", SECRET).await;
        // Nothing to claim before the source is verified.
        assert!(h
            .exec
            .claim_htlc_swap(&OrderCaller::Operator, &order.id, &SECRET)
            .await
            .is_err());
        confirm(&h, &user("owner"), &order.id).await.unwrap();

        for caller in [user("owner"), user("attacker")] {
            let err = h.exec.claim_htlc_swap(&caller, &order.id, &SECRET).await;
            assert!(matches!(err, Err(MultichainError::Forbidden(_))));
        }
        assert!(h
            .exec
            .claim_htlc_swap(&OrderCaller::Operator, &order.id, &[0u8; 32])
            .await
            .is_err());
        assert_eq!(sent(&h.base), 0);

        let settled = h
            .exec
            .claim_htlc_swap(&OrderCaller::Operator, &order.id, &SECRET)
            .await
            .unwrap();
        assert_eq!(settled.status, DexOrderStatus::HtlcSettled);
        let transfers = h.base.sent.lock().unwrap();
        assert_eq!(transfers.len(), 1);
        assert!(transfers[0].id.starts_with("htlc-claim-"));
        assert_eq!(transfers[0].target.address, operator_address(ChainId::Base));
    }

    /// A target claim through the coordinator would lock the operator out of
    /// its own source claim.
    #[tokio::test]
    async fn target_of_an_order_cannot_be_claimed_through_the_coordinator() {
        let h = harness();
        let order = order(&h, "owner", SECRET).await;
        confirm(&h, &user("owner"), &order.id).await.unwrap();
        let mut transfer = h.zion.sent.lock().unwrap()[0].clone();
        let recipient = zion_core::crypto::derive_address(&USER_PK);
        assert!(h
            .htlc
            .claim(&SECRET, &recipient, &mut transfer)
            .await
            .is_err());
        assert_eq!(
            h.htlc
                .get_record(&hashlock(SECRET).to_hex())
                .await
                .unwrap()
                .state,
            SwapState::Pending
        );
        assert_eq!(sent(&h.zion), 1);
    }

    #[tokio::test]
    async fn refunded_target_still_lets_the_operator_claim_the_source() {
        let h = harness();
        let order = order(&h, "owner", SECRET).await;
        confirm(&h, &user("owner"), &order.id).await.unwrap();
        let hash_hex = hashlock(SECRET).to_hex();
        let mut record = h.htlc.get_record(&hash_hex).await.unwrap();
        record.expires_at = 0;
        h.htlc.replace_record_for_test(record).await;
        let mut refund = h.zion.sent.lock().unwrap()[0].clone();
        refund.id = format!("htlc-refund-{hash_hex}");
        refund.timelock = Some(0);
        h.htlc.refund(&mut refund).await.unwrap();

        h.exec
            .claim_htlc_swap(&OrderCaller::Operator, &order.id, &SECRET)
            .await
            .unwrap();
        assert_eq!(sent(&h.base), 1);
    }
}
