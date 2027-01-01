//! Custodial swap executor that debits/credits the internal ledger and
//! optionally settles the output token on-chain.
//!
//! This is the E2E layer for ZionDex: it runs the local `DexRouter` to price a
//! swap, updates pool reserves, moves the user's internal balances, and — when
//! a `recipient` is supplied — sends the output token from the L2 hot wallet
//! using the chain's adapter.
//!
//! Non-custodial HTLC swap methods are also provided for two-sided atomic
//! cross-chain swaps where the user locks funds on the source chain and the L2
//! operator locks the target output on the target chain.

use std::sync::Arc;

use tokio::sync::{Mutex, RwLock};

pub(crate) mod htlc_flow;
pub use htlc_flow::{HtlcPolicy, HtlcSwapRequest, SourceLockInstructions};
use zion_l1_types::{Address, Amount, Asset, ChainFamily};

use crate::chain::ChainAdapterRegistry;
use crate::contracts::ZionContracts;
use crate::db::Db;
use crate::error::{MultichainError, MultichainResult};
use crate::multichain_wallet::journal::JournalLedger;
use crate::multichain_wallet::ledger::WalletLedger;
use crate::multichain_wallet::types::{DexOrder, DexOrderStatus};
use crate::solvency::SolvencyGuard;
use crate::swap::dex::{DexRouter, Quote};
use crate::swap::htlc::HtlcSwap;

/// Executor for user-facing DEX swaps against the custodial multichain wallet.
#[derive(Clone)]
pub struct SwapExecutor {
    db: Arc<Mutex<Db>>,
    adapters: Arc<ChainAdapterRegistry>,
    ledger: WalletLedger,
    /// Optional journal ledger for atomic credit/debit with audit trail.
    /// When set, all swap-related balance changes use atomic journal entries
    /// instead of the plain `WalletLedger`.
    journal: Option<JournalLedger>,
    router: Arc<RwLock<DexRouter>>,
    htlc: Option<HtlcSwap>,
    htlc_policy: HtlcPolicy,
    /// Serialises HTLC order creation and source confirmation.
    htlc_guard: Arc<Mutex<()>>,
    /// Optional solvency guard — when set, swap output settlement is blocked
    /// if the hot wallet has insufficient on-chain balance.
    solvency: Option<SolvencyGuard>,
    /// When `false`, swaps may not execute against the in-memory `DexRouter`
    /// AMM (virtual reserves). Only on-chain settlement paths (Uniswap V3,
    /// solver intents) are allowed. Defaults to `true` for dev/test compat;
    /// production wires `config.dex.inmemory_amm` (default `false`).
    inmemory_amm: bool,
}

/// Who is acting on an existing swap order. Must come from server-side
/// authentication, never from the request body.
#[derive(Clone, Debug)]
pub enum OrderCaller {
    /// An authenticated end user — may act only on their own orders.
    User(String),
    /// Admin session or static operator key — may act on any order.
    Operator,
}

impl OrderCaller {
    fn authorize(&self, order: &DexOrder) -> MultichainResult<()> {
        match self {
            Self::Operator => Ok(()),
            Self::User(id) if *id == order.user_id => Ok(()),
            Self::User(_) => Err(MultichainError::Forbidden(format!(
                "order {} belongs to another user",
                order.id
            ))),
        }
    }
}

impl SwapExecutor {
    pub fn new(
        db: Arc<Mutex<Db>>,
        adapters: Arc<ChainAdapterRegistry>,
        ledger: WalletLedger,
        router: Arc<RwLock<DexRouter>>,
    ) -> Self {
        Self {
            db,
            adapters,
            ledger,
            journal: None,
            router,
            htlc: None,
            htlc_policy: HtlcPolicy::from_env(),
            htlc_guard: Arc::new(Mutex::new(())),
            solvency: None,
            inmemory_amm: true,
        }
    }

    /// Attach a `JournalLedger` for atomic credit/debit with audit trail.
    pub fn with_journal(mut self, journal: JournalLedger) -> Self {
        self.journal = Some(journal);
        self
    }

    /// Attach an `HtlcSwap` coordinator to enable non-custodial HTLC swaps.
    pub fn with_htlc(mut self, htlc: HtlcSwap) -> Self {
        self.htlc = Some(htlc);
        self
    }

    /// Replace the HTLC time limits and confirmation depths.
    pub fn with_htlc_policy(mut self, policy: HtlcPolicy) -> Self {
        self.htlc_policy = policy;
        self
    }

    /// Attach a `SolvencyGuard` to block on-chain settlement when the hot
    /// wallet has insufficient balance.
    pub fn with_solvency(mut self, guard: SolvencyGuard) -> Self {
        self.solvency = Some(guard);
        self
    }

    /// Enable/disable execution through the in-memory `DexRouter` AMM.
    /// Production sets `config.dex.inmemory_amm = false` (the default) so
    /// only on-chain settlement paths can execute.
    pub fn with_inmemory_amm(mut self, enabled: bool) -> Self {
        self.inmemory_amm = enabled;
        self
    }

    /// Error used when a swap can only be served by the disabled in-memory
    /// AMM. The swap fails closed: the input is refunded and the order is
    /// recorded as `Failed`.
    fn inmemory_amm_disabled_err() -> MultichainError {
        MultichainError::Unsupported(
            "in-memory AMM disabled (set dex.inmemory_amm=true for dev/test); \
             no on-chain route for this pair"
                .to_string(),
        )
    }

    /// Return the best quote for a swap, falling back to an on-chain Uniswap V3
    /// quote for same-chain EVM pairs when no in-memory AMM route exists.
    pub async fn quote(&self, from: &Asset, to: &Asset, amount: Amount) -> MultichainResult<Quote> {
        {
            let router = self.router.read().await;
            if let Ok(mut quotes) = router.quote_multi(from, to, amount, 1, 4) {
                if let Some(q) = quotes.pop() {
                    return Ok(q);
                }
            }
        }

        // No AMM route: try a direct Uniswap V3 quote for same-chain EVM pairs.
        if from.id.chain == to.id.chain && from.id.chain.family() == ChainFamily::Evm {
            let contracts = ZionContracts::for_chain(from.id.chain.as_str()).ok_or_else(|| {
                MultichainError::Unsupported(format!("no contracts for {}", from.id.chain.as_str()))
            })?;
            let v3 = contracts.v3_dex.get("uniswap").ok_or_else(|| {
                MultichainError::Unsupported("uniswap config missing".to_string())
            })?;
            let adapter = self.adapters.get(from.id.chain).ok_or_else(|| {
                MultichainError::AdapterNotFound(from.id.chain.as_str().to_string())
            })?;
            let fee = contracts.v3_fee_for_pair(&from.id.ticker, &to.id.ticker);
            let expected_out = adapter.v3_quote(&v3.quoter, from, to, amount, fee).await?;
            if expected_out.0 > 0 {
                return Ok(Quote {
                    route: vec![from.id.clone(), to.id.clone()],
                    expected_out,
                    slippage_bps: 0,
                    total_fee_bps: fee as u16,
                });
            }
        }

        Err(MultichainError::Unsupported(format!(
            "no route from {} to {}",
            from.id, to.id
        )))
    }

    /// Execute a swap for `user_id`.
    ///
    /// 1. Debit `from` from the user's ledger.
    /// 2. Quote and execute against the in-memory `DexRouter`.
    /// 3. If `recipient` is `Some`, send the output token from the L2 hot
    ///    wallet to that address (on-chain settlement).
    /// 4. Otherwise credit the output token to the user's internal ledger.
    pub async fn execute_swap(
        &self,
        user_id: &str,
        from: &Asset,
        to: &Asset,
        amount: Amount,
        min_amount_out: Amount,
        recipient: Option<Address>,
    ) -> MultichainResult<DexOrder> {
        let order_id = uuid::Uuid::new_v4().to_string();
        let mut order = DexOrder {
            id: order_id.clone(),
            user_id: user_id.to_string(),
            from_asset_key: from.id.to_string(),
            to_asset_key: to.id.to_string(),
            amount_in: amount,
            amount_out: Amount::ZERO,
            min_amount_out,
            recipient_address: recipient.as_ref().map(|r| r.encoded.clone()),
            route: Vec::new(),
            tx_hash: None,
            htlc_hash: None,
            status: DexOrderStatus::Pending,
            created_at: chrono::Utc::now(),
            executed_at: None,
        };

        // 0. Pre-flight solvency check: if the swap output will be settled
        // on-chain (recipient is Some), verify the hot wallet has enough of
        // the output token before debiting the user. Uses `self.quote()` —
        // the same read-only quote the execution path uses — so V3-only
        // pairs (no in-memory route) are checked too instead of silently
        // skipping the guard.
        if let Some(ref guard) = self.solvency {
            if recipient.is_some() {
                if let Ok(quote) = self.quote(from, to, amount).await {
                    if let Err(e) = guard.verify_swap_output(to, quote.expected_out).await {
                        order.status = DexOrderStatus::Failed;
                        self.save_order(&order).await?;
                        return Err(e);
                    }
                }
            }
        }

        // 1. Debit input from the user's ledger (atomic journal if available).
        self.debit(user_id, from, amount, "swap", Some(&order_id))
            .await?;

        // 2. Quote and execute against the router or Uniswap V3.
        let quote = match self.quote(from, to, amount).await {
            Ok(q) => q,
            Err(e) => {
                self.credit(user_id, from, amount, "swap_refund", Some(&order.id))
                    .await?;
                order.status = DexOrderStatus::Failed;
                self.save_order(&order).await?;
                return Err(e);
            }
        };

        if quote.expected_out < min_amount_out {
            self.credit(user_id, from, amount, "swap_refund", Some(&order.id))
                .await?;
            order.status = DexOrderStatus::Failed;
            self.save_order(&order).await?;
            return Err(MultichainError::Validation(format!(
                "slippage: expected {} but min was {}",
                quote.expected_out.0, min_amount_out.0
            )));
        }

        // Phase 5: execute the full route hop-by-hop (AMM or 1:1 bridge pools).
        //
        // For same-chain EVM swaps, try Uniswap V3 first (exactInputSingle).
        // If no V3 pool is configured, fall back to the in-memory AMM execution.
        // The deprecated V2 `amm_swap` path is no longer used.
        let same_chain_evm =
            from.id.chain == to.id.chain && from.id.chain.family() == ChainFamily::Evm;

        let chain_contracts = ZionContracts::for_chain(from.id.chain.as_str());
        let v3_config = chain_contracts
            .as_ref()
            .and_then(|c| c.v3_dex.get("uniswap").cloned());

        let amount_out = if let Some(v3) = v3_config
            .as_ref()
            .filter(|_| same_chain_evm && quote.route.len() == 2)
        {
            // Uniswap V3 on-chain swap.
            let adapter = self.adapters.get(to.id.chain).ok_or_else(|| {
                MultichainError::AdapterNotFound(to.id.chain.as_str().to_string())
            })?;

            let swap_recipient = match &recipient {
                Some(r) => r.clone(),
                None => Address {
                    chain: to.id.chain,
                    bytes: Vec::new(),
                    encoded: String::new(),
                },
            };

            // Select canonical Uniswap V3 fee tier for this pair.
            let fee = chain_contracts
                .as_ref()
                .map(|c| c.v3_fee_for_pair(&from.id.ticker, &to.id.ticker))
                .unwrap_or(3000);

            // Quote via V3 quoter for min_amount_out check.
            let v3_quote_out = adapter
                .v3_quote(&v3.quoter, from, to, amount, fee)
                .await
                .unwrap_or(Amount::ZERO);

            if v3_quote_out.0 > 0 && v3_quote_out < min_amount_out {
                self.credit(user_id, from, amount, "swap_refund", Some(&order.id))
                    .await?;
                order.status = DexOrderStatus::Failed;
                self.save_order(&order).await?;
                return Err(MultichainError::Validation(format!(
                    "v3 slippage: expected {} but min was {}",
                    v3_quote_out.0, min_amount_out.0
                )));
            }

            match adapter
                .v3_swap(
                    &v3.swap_router,
                    from,
                    to,
                    amount,
                    min_amount_out,
                    &swap_recipient,
                    fee,
                    0, // deadline = 0 → auto (now + 600s)
                )
                .await
            {
                Ok((tx_hash, out)) => {
                    order.tx_hash = Some(tx_hash.to_hex());
                    out
                }
                Err(MultichainError::Unsupported(_)) if self.inmemory_amm => {
                    // V3 not supported by this adapter (e.g. MockAdapter in tests).
                    // Fall back to in-memory AMM execution.
                    let mut router = self.router.write().await;
                    let mut current = amount;
                    for window in quote.route.windows(2) {
                        let from_id = &window[0];
                        let to_id = &window[1];
                        let hop_from = router.find_asset(from_id).ok_or_else(|| {
                            MultichainError::Unsupported(format!("unknown hop asset {from_id}"))
                        })?;
                        let hop_to = router.find_asset(to_id).ok_or_else(|| {
                            MultichainError::Unsupported(format!("unknown hop asset {to_id}"))
                        })?;
                        current = router.execute(&hop_from, &hop_to, current)?;
                    }
                    current
                }
                Err(e) => {
                    self.credit(user_id, from, amount, "swap_refund", Some(&order.id))
                        .await?;
                    order.status = DexOrderStatus::Failed;
                    self.save_order(&order).await?;
                    return Err(e);
                }
            }
        } else if !self.inmemory_amm {
            // In-memory AMM is a dev/test engine — disabled in production.
            // Fail closed: refund the input and record the order as failed.
            self.credit(user_id, from, amount, "swap_refund", Some(&order.id))
                .await?;
            order.status = DexOrderStatus::Failed;
            self.save_order(&order).await?;
            return Err(Self::inmemory_amm_disabled_err());
        } else {
            // In-memory AMM execution (custodial, for non-EVM or multi-hop).
            let mut router = self.router.write().await;
            let mut current = amount;
            for window in quote.route.windows(2) {
                let from_id = &window[0];
                let to_id = &window[1];
                let hop_from = router.find_asset(from_id).ok_or_else(|| {
                    MultichainError::Unsupported(format!("unknown hop asset {from_id}"))
                })?;
                let hop_to = router.find_asset(to_id).ok_or_else(|| {
                    MultichainError::Unsupported(format!("unknown hop asset {to_id}"))
                })?;
                current = match router.execute(&hop_from, &hop_to, current) {
                    Ok(out) => out,
                    Err(e) => {
                        self.credit(user_id, from, amount, "swap_refund", Some(&order.id))
                            .await?;
                        order.status = DexOrderStatus::Failed;
                        self.save_order(&order).await?;
                        return Err(e);
                    }
                };
            }
            current
        };

        if amount_out < min_amount_out {
            // This should not happen after the quote check, but keep the user safe.
            self.credit(user_id, from, amount, "swap_refund", Some(&order.id))
                .await?;
            order.status = DexOrderStatus::Failed;
            self.save_order(&order).await?;
            return Err(MultichainError::Validation(
                "executed amount below minimum".to_string(),
            ));
        }

        order.amount_out = amount_out;
        order.route = quote.route.iter().map(|a| a.to_string()).collect();
        order.status = DexOrderStatus::Executed;
        order.executed_at = Some(chrono::Utc::now());

        // 3. On-chain settlement if a recipient was supplied.
        if let Some(recipient) = recipient {
            if recipient.chain != to.id.chain {
                self.credit(user_id, from, amount, "swap_refund", Some(&order.id))
                    .await?;
                order.status = DexOrderStatus::Failed;
                self.save_order(&order).await?;
                return Err(MultichainError::Validation(format!(
                    "recipient chain {} does not match output chain {}",
                    recipient.chain.as_str(),
                    to.id.chain.as_str()
                )));
            }

            // If the swap was already executed on-chain via Uniswap V3, the
            // output was sent directly to the recipient — no additional
            // transfer needed. We detect this by checking if tx_hash was set
            // during the V3 swap (not the fallback in-memory path).
            if order.tx_hash.is_some()
                && same_chain_evm
                && v3_config.is_some()
                && quote.route.len() == 2
            {
                // Verify the tx_hash was set by V3 (not by transfer_token below).
                // In the V3 path, tx_hash is set before settlement. In the
                // fallback in-memory path, tx_hash is None at this point.
                // This check is safe because transfer_token hasn't run yet.
                order.status = DexOrderStatus::Settled;
            } else {
                let adapter = self.adapters.get(to.id.chain).ok_or_else(|| {
                    MultichainError::AdapterNotFound(to.id.chain.as_str().to_string())
                })?;

                match adapter.transfer_token(to, &recipient, amount_out).await {
                    Ok(tx_hash) => {
                        order.tx_hash = Some(tx_hash.to_hex());
                        order.status = DexOrderStatus::Settled;
                    }
                    Err(e) => {
                        // Credit the output token to the user's internal ledger so
                        // the swap is not lost; the operator can retry withdrawal.
                        self.credit(user_id, to, amount_out, "swap_output", Some(&order.id))
                            .await?;
                        order.status = DexOrderStatus::Failed;
                        self.save_order(&order).await?;
                        return Err(e);
                    }
                }
            }
        } else {
            // 4. Keep the output on the internal ledger.
            self.credit(user_id, to, amount_out, "swap_output", Some(&order.id))
                .await?;
        }

        self.save_order(&order).await?;
        Ok(order)
    }

    async fn save_order(&self, order: &DexOrder) -> MultichainResult<()> {
        let db = self.db.lock().await;
        db.save_dex_order(order)
    }

    /// Debit using journal ledger (atomic + audit trail) if available,
    /// otherwise fall back to the plain WalletLedger.
    async fn debit(
        &self,
        user_id: &str,
        asset: &Asset,
        amount: Amount,
        reason: &str,
        reference_id: Option<&str>,
    ) -> MultichainResult<()> {
        if let Some(ref journal) = self.journal {
            journal
                .debit(user_id, asset, amount, reason, reference_id)
                .await
        } else {
            self.ledger.debit(user_id, asset, amount).await
        }
    }

    /// Credit using journal ledger (atomic + audit trail) if available,
    /// otherwise fall back to the plain WalletLedger.
    async fn credit(
        &self,
        user_id: &str,
        asset: &Asset,
        amount: Amount,
        reason: &str,
        reference_id: Option<&str>,
    ) -> MultichainResult<()> {
        if let Some(ref journal) = self.journal {
            journal
                .credit(user_id, asset, amount, reason, reference_id)
                .await
        } else {
            self.ledger.credit(user_id, asset, amount).await
        }
    }

    /// Load a previously created swap order.
    pub async fn get_order(&self, order_id: &str) -> MultichainResult<Option<DexOrder>> {
        let db = self.db.lock().await;
        db.load_dex_order(order_id)
    }

    /// List all swap orders for a user.
    pub async fn list_orders(&self, user_id: &str) -> MultichainResult<Vec<DexOrder>> {
        let db = self.db.lock().await;
        db.load_dex_orders_for_user(user_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use zion_l1_types::{Address, AssetId, ChainFamily, ChainId, Hash};

    use crate::chain::adapter::{ChainAdapter, DepositEvent};
    use crate::chain::ChainAdapterRegistry;
    use crate::multichain_wallet::ledger::WalletLedger;
    use crate::swap::dex::{DexRouter, Pool};

    struct MockAdapter {
        family: ChainFamily,
        transfer_token_calls: std::sync::Arc<std::sync::Mutex<Vec<(String, String, u128)>>>,
    }

    impl Default for MockAdapter {
        fn default() -> Self {
            Self {
                family: ChainFamily::Evm,
                transfer_token_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            }
        }
    }

    impl MockAdapter {
        fn new(family: ChainFamily) -> Self {
            Self {
                family,
                transfer_token_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            }
        }
    }

    #[async_trait]
    impl ChainAdapter for MockAdapter {
        fn name(&self) -> &str {
            "mock"
        }

        fn family(&self) -> ChainFamily {
            self.family
        }

        async fn health_check(&self) -> MultichainResult<bool> {
            Ok(true)
        }

        async fn watch_events(&self) -> MultichainResult<Vec<DepositEvent>> {
            Ok(Vec::new())
        }

        async fn current_height(&self) -> MultichainResult<u64> {
            Ok(1)
        }

        async fn confirmations(&self, _tx_hash: &Hash) -> MultichainResult<u64> {
            Ok(1)
        }

        async fn send_payment(&self, _to: &Address, _amount: Amount) -> MultichainResult<Hash> {
            Ok(Hash([0u8; 32]))
        }

        async fn transfer_token(
            &self,
            token: &Asset,
            to: &Address,
            amount: Amount,
        ) -> MultichainResult<Hash> {
            self.transfer_token_calls.lock().unwrap().push((
                token.id.to_string(),
                to.encoded.clone(),
                amount.0,
            ));
            Ok(Hash([0u8; 32]))
        }

        async fn balance(&self, _address: &Address) -> MultichainResult<Amount> {
            Ok(Amount::ZERO)
        }

        async fn execute_outbound(
            &self,
            _transfer: &crate::types::Transfer,
        ) -> MultichainResult<Hash> {
            Ok(Hash([0u8; 32]))
        }
    }

    fn evm_asset(chain: ChainId, ticker: &str, contract: &str) -> Asset {
        Asset {
            id: AssetId::new(chain, ticker, Some(contract.to_string())),
            decimals: crate::contracts::token_decimals(chain.as_str(), ticker, Some(contract)),
            name: ticker.to_string(),
        }
    }

    #[tokio::test]
    async fn internal_swap_updates_ledger_and_pool_reserves() {
        let db = Arc::new(Mutex::new(Db::open_in_memory().unwrap()));
        let ledger = WalletLedger::new(Arc::clone(&db));
        let mut dex = DexRouter::new();
        let zion = Asset::native(ChainId::ZionL1, "ZION", 6, "ZION");
        let usdc = Asset::native(ChainId::ZionL1, "USDC", 6, "USD Coin");

        dex.add_pool(Pool {
            id: 1,
            asset_a: zion.clone(),
            asset_b: usdc.clone(),
            reserve_a: Amount::new(100_000_000_000),
            reserve_b: Amount::new(1_000_000_000_000),
            fee_bps: 30,
            amm_pair: None,
            amm_factory: None,
        });

        let user_id = "user1";
        ledger
            .credit(user_id, &zion, Amount::new(10_000_000))
            .await
            .unwrap();

        let adapters = ChainAdapterRegistry::new();
        let executor = SwapExecutor::new(
            Arc::clone(&db),
            Arc::new(adapters),
            ledger.clone(),
            Arc::new(RwLock::new(dex)),
        );

        let order = executor
            .execute_swap(
                user_id,
                &zion,
                &usdc,
                Amount::new(1_000_000),
                Amount::ZERO,
                None,
            )
            .await
            .unwrap();

        assert_eq!(order.status, DexOrderStatus::Executed);
        assert!(order.amount_out.0 > 0);

        let zion_balance = ledger.balance(user_id, &zion).await.unwrap();
        assert_eq!(zion_balance.0, 9_000_000);

        let usdc_balance = ledger.balance(user_id, &usdc).await.unwrap();
        assert_eq!(usdc_balance.0, order.amount_out.0);
    }

    /// 4.B6: with `inmemory_amm = false` (the production default), a swap that
    /// has no on-chain route must fail closed — the input is refunded, the
    /// order is recorded as Failed, and pool reserves are untouched.
    #[tokio::test]
    async fn inmemory_amm_disabled_fails_closed() {
        let db = Arc::new(Mutex::new(Db::open_in_memory().unwrap()));
        let ledger = WalletLedger::new(Arc::clone(&db));
        let mut dex = DexRouter::new();
        let zion = Asset::native(ChainId::ZionL1, "ZION", 6, "ZION");
        let usdc = Asset::native(ChainId::ZionL1, "USDC", 6, "USD Coin");

        dex.add_pool(Pool {
            id: 1,
            asset_a: zion.clone(),
            asset_b: usdc.clone(),
            reserve_a: Amount::new(100_000_000_000),
            reserve_b: Amount::new(1_000_000_000_000),
            fee_bps: 30,
            amm_pair: None,
            amm_factory: None,
        });

        let user_id = "user1";
        ledger
            .credit(user_id, &zion, Amount::new(10_000_000))
            .await
            .unwrap();

        let executor = SwapExecutor::new(
            Arc::clone(&db),
            Arc::new(ChainAdapterRegistry::new()),
            ledger.clone(),
            Arc::new(RwLock::new(dex)),
        )
        .with_inmemory_amm(false);

        let err = executor
            .execute_swap(
                user_id,
                &zion,
                &usdc,
                Amount::new(1_000_000),
                Amount::ZERO,
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, MultichainError::Unsupported(_)));

        // Input refunded in full — no partial debit left behind.
        let zion_balance = ledger.balance(user_id, &zion).await.unwrap();
        assert_eq!(zion_balance.0, 10_000_000);
        let usdc_balance = ledger.balance(user_id, &usdc).await.unwrap();
        assert_eq!(usdc_balance.0, 0);
    }

    /// 4.B6: quoting stays read-only — a disabled in-memory AMM may still
    /// answer `quote()` (it only prices against virtual reserves), but the
    /// execution path is gated separately.
    #[tokio::test]
    async fn inmemory_amm_disabled_still_quotes() {
        let db = Arc::new(Mutex::new(Db::open_in_memory().unwrap()));
        let ledger = WalletLedger::new(Arc::clone(&db));
        let mut dex = DexRouter::new();
        let zion = Asset::native(ChainId::ZionL1, "ZION", 6, "ZION");
        let usdc = Asset::native(ChainId::ZionL1, "USDC", 6, "USD Coin");

        dex.add_pool(Pool {
            id: 1,
            asset_a: zion.clone(),
            asset_b: usdc.clone(),
            reserve_a: Amount::new(100_000_000_000),
            reserve_b: Amount::new(1_000_000_000_000),
            fee_bps: 30,
            amm_pair: None,
            amm_factory: None,
        });

        let executor = SwapExecutor::new(
            Arc::clone(&db),
            Arc::new(ChainAdapterRegistry::new()),
            ledger,
            Arc::new(RwLock::new(dex)),
        )
        .with_inmemory_amm(false);

        let quote = executor
            .quote(&zion, &usdc, Amount::new(1_000_000))
            .await
            .unwrap();
        assert!(quote.expected_out.0 > 0);
    }

    #[tokio::test]
    async fn external_settlement_calls_adapter_transfer_token() {
        let db = Arc::new(Mutex::new(Db::open_in_memory().unwrap()));
        let ledger = WalletLedger::new(Arc::clone(&db));
        let mut dex = DexRouter::new();
        let base = ChainId::Base;
        let wzion = evm_asset(base, "wZION", "0x0c493763d107ab0ABb0aee1Ca3999292d8202bb6");
        let usdc = evm_asset(base, "USDC", "0xA0b86a33E6B8");

        dex.add_pool(Pool {
            id: 1,
            asset_a: wzion.clone(),
            asset_b: usdc.clone(),
            reserve_a: Amount::new(100_000_000_000_000_000_000_000u128),
            reserve_b: Amount::new(1_000_000_000_000_000),
            fee_bps: 30,
            amm_pair: None,
            amm_factory: None,
        });

        let user_id = "user1";
        ledger
            .credit(user_id, &wzion, Amount::new(10_000_000_000_000_000_000u128))
            .await
            .unwrap();

        let mut adapters = ChainAdapterRegistry::new();
        let mock = MockAdapter::default();
        let calls = mock.transfer_token_calls.clone();
        adapters.register(base, Box::new(mock));

        let executor = SwapExecutor::new(
            Arc::clone(&db),
            Arc::new(adapters),
            ledger.clone(),
            Arc::new(RwLock::new(dex)),
        );

        let recipient = Address::new(
            base,
            vec![0u8; 20],
            "0x0000000000000000000000000000000000000001",
        )
        .unwrap();

        let order = executor
            .execute_swap(
                user_id,
                &wzion,
                &usdc,
                Amount::new(1_000_000_000_000_000_000u128),
                Amount::ZERO,
                Some(recipient.clone()),
            )
            .await
            .unwrap();

        assert_eq!(order.status, DexOrderStatus::Settled);
        assert!(order.tx_hash.is_some());

        let recorded = calls.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].0, usdc.id.to_string());
        assert_eq!(recorded[0].1, recipient.encoded);
        assert_eq!(recorded[0].2, order.amount_out.0);
    }

    #[tokio::test]
    async fn zion_to_btc_swap_settles_on_bitcoin() {
        let db = Arc::new(Mutex::new(Db::open_in_memory().unwrap()));
        let ledger = WalletLedger::new(Arc::clone(&db));
        let mut dex = DexRouter::new();
        let zion = Asset::native(ChainId::ZionL1, "ZION", 6, "ZION");
        let btc = Asset::native(ChainId::Bitcoin, "BTC", 8, "Bitcoin");

        dex.add_pool(Pool {
            id: 1,
            asset_a: zion.clone(),
            asset_b: btc.clone(),
            reserve_a: Amount::new(100_000_000_000),
            reserve_b: Amount::new(10_000_000_000),
            fee_bps: 30,
            amm_pair: None,
            amm_factory: None,
        });

        let user_id = "user1";
        ledger
            .credit(user_id, &zion, Amount::new(10_000_000))
            .await
            .unwrap();

        let mut adapters = ChainAdapterRegistry::new();
        let mock = MockAdapter::new(ChainFamily::Utxo);
        let calls = mock.transfer_token_calls.clone();
        adapters.register(ChainId::Bitcoin, Box::new(mock));

        let executor = SwapExecutor::new(
            Arc::clone(&db),
            Arc::new(adapters),
            ledger.clone(),
            Arc::new(RwLock::new(dex)),
        );

        let recipient = Address::new(ChainId::Bitcoin, Vec::new(), "bc1qrecipient").unwrap();

        let order = executor
            .execute_swap(
                user_id,
                &zion,
                &btc,
                Amount::new(1_000_000),
                Amount::ZERO,
                Some(recipient.clone()),
            )
            .await
            .unwrap();

        assert_eq!(order.status, DexOrderStatus::Settled);
        assert!(order.amount_out.0 > 0);
        assert_eq!(order.route, vec![zion.id.to_string(), btc.id.to_string()]);

        // Guard must not outlive this block: the ledger await below would
        // otherwise hold the std Mutex across an await point.
        {
            let recorded = calls.lock().unwrap();
            assert_eq!(recorded.len(), 1);
            assert_eq!(recorded[0].0, btc.id.to_string());
            assert_eq!(recorded[0].1, recipient.encoded);
            assert_eq!(recorded[0].2, order.amount_out.0);
        }

        let zion_balance = ledger.balance(user_id, &zion).await.unwrap();
        assert_eq!(zion_balance.0, 9_000_000);
    }

    #[tokio::test]
    async fn btc_to_zion_swap_settles_on_zion_l1() {
        let db = Arc::new(Mutex::new(Db::open_in_memory().unwrap()));
        let ledger = WalletLedger::new(Arc::clone(&db));
        let mut dex = DexRouter::new();
        let zion = Asset::native(ChainId::ZionL1, "ZION", 6, "ZION");
        let btc = Asset::native(ChainId::Bitcoin, "BTC", 8, "Bitcoin");

        dex.add_pool(Pool {
            id: 1,
            asset_a: zion.clone(),
            asset_b: btc.clone(),
            reserve_a: Amount::new(100_000_000_000),
            reserve_b: Amount::new(10_000_000_000),
            fee_bps: 30,
            amm_pair: None,
            amm_factory: None,
        });

        let user_id = "user1";
        ledger
            .credit(user_id, &btc, Amount::new(100_000))
            .await
            .unwrap();

        let mut adapters = ChainAdapterRegistry::new();
        let mock = MockAdapter::new(ChainFamily::Zion);
        let calls = mock.transfer_token_calls.clone();
        adapters.register(ChainId::ZionL1, Box::new(mock));

        let executor = SwapExecutor::new(
            Arc::clone(&db),
            Arc::new(adapters),
            ledger.clone(),
            Arc::new(RwLock::new(dex)),
        );

        let recipient = Address::new(ChainId::ZionL1, Vec::new(), "zion1recipient").unwrap();

        let order = executor
            .execute_swap(
                user_id,
                &btc,
                &zion,
                Amount::new(100_000),
                Amount::ZERO,
                Some(recipient.clone()),
            )
            .await
            .unwrap();

        assert_eq!(order.status, DexOrderStatus::Settled);
        assert!(order.amount_out.0 > 0);
        assert_eq!(order.route, vec![btc.id.to_string(), zion.id.to_string()]);

        let recorded = calls.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].0, zion.id.to_string());
        assert_eq!(recorded[0].1, recipient.encoded);
        assert_eq!(recorded[0].2, order.amount_out.0);
    }

    #[tokio::test]
    async fn cross_chain_bridge_hop_then_amm_settles_on_target_chain() {
        let db = Arc::new(Mutex::new(Db::open_in_memory().unwrap()));
        let ledger = WalletLedger::new(Arc::clone(&db));
        let mut dex = DexRouter::new();

        let zion = Asset::native(ChainId::ZionL1, "ZION", 6, "ZION");
        let wzion = Asset::with_contract(
            ChainId::Base,
            "wZION",
            "0x0c493763d107ab0ABb0aee1Ca3999292d8202bb6",
            18,
            "Wrapped ZION",
        );
        let usdc = Asset::with_contract(ChainId::Base, "USDC", "0xA0b86a33E6B8", 6, "USD Coin");

        // Bridge edge: ZION (ZionL1) <-> wZION (Base)
        dex.add_bridge_edge(zion.clone(), wzion.clone(), 10);

        // AMM pool on Base: wZION / USDC
        dex.add_pool(Pool {
            id: 2,
            asset_a: wzion.clone(),
            asset_b: usdc.clone(),
            reserve_a: Amount::new(100_000_000_000_000_000_000_000u128),
            reserve_b: Amount::new(1_000_000_000_000),
            fee_bps: 30,
            amm_pair: None,
            amm_factory: None,
        });

        let user_id = "user1";
        ledger
            .credit(user_id, &zion, Amount::new(10_000_000))
            .await
            .unwrap();

        let mut adapters = ChainAdapterRegistry::new();
        let mock = MockAdapter::new(ChainFamily::Evm);
        let calls = mock.transfer_token_calls.clone();
        adapters.register(ChainId::Base, Box::new(mock));

        let executor = SwapExecutor::new(
            Arc::clone(&db),
            Arc::new(adapters),
            ledger.clone(),
            Arc::new(RwLock::new(dex)),
        );

        let recipient = Address::new(
            ChainId::Base,
            vec![0u8; 20],
            "0x0000000000000000000000000000000000000002",
        )
        .unwrap();

        let order = executor
            .execute_swap(
                user_id,
                &zion,
                &usdc,
                Amount::new(10_000_000),
                Amount::ZERO,
                Some(recipient.clone()),
            )
            .await
            .unwrap();

        assert_eq!(order.status, DexOrderStatus::Settled);
        assert!(order.amount_out.0 > 0);
        assert_eq!(order.route.len(), 3);

        {
            let recorded = calls.lock().unwrap();
            assert_eq!(recorded.len(), 1);
            assert_eq!(recorded[0].0, usdc.id.to_string());
            assert_eq!(recorded[0].1, recipient.encoded);
            assert_eq!(recorded[0].2, order.amount_out.0);
        }

        let zion_balance = ledger.balance(user_id, &zion).await.unwrap();
        assert_eq!(zion_balance.0, 0);
    }

    // ─── E2E: deposit → swap → withdraw ───────────────────────────────────

    /// Mock adapter that simulates on-chain deposits for a specific address
    /// and records outbound transfers. Used for the E2E deposit→swap→withdraw
    /// test.
    struct EvmDepositMockAdapter {
        family: ChainFamily,
        /// Deposits to emit when `watch_addresses` is called.
        pending_deposits: std::sync::Arc<std::sync::Mutex<Vec<DepositEvent>>>,
        /// Recorded outbound `transfer_token` calls.
        transfer_calls: std::sync::Arc<std::sync::Mutex<Vec<(String, String, u128)>>>,
    }

    impl EvmDepositMockAdapter {
        fn new() -> Self {
            Self {
                family: ChainFamily::Evm,
                pending_deposits: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                transfer_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            }
        }

        fn deposits_handle(&self) -> std::sync::Arc<std::sync::Mutex<Vec<DepositEvent>>> {
            self.pending_deposits.clone()
        }

        fn transfers_handle(
            &self,
        ) -> std::sync::Arc<std::sync::Mutex<Vec<(String, String, u128)>>> {
            self.transfer_calls.clone()
        }
    }

    #[async_trait]
    impl ChainAdapter for EvmDepositMockAdapter {
        fn name(&self) -> &str {
            "evm-deposit-mock"
        }

        fn family(&self) -> ChainFamily {
            self.family
        }

        async fn health_check(&self) -> MultichainResult<bool> {
            Ok(true)
        }

        async fn watch_events(&self) -> MultichainResult<Vec<DepositEvent>> {
            Ok(Vec::new())
        }

        async fn watch_addresses(
            &self,
            _addresses: &[Address],
        ) -> MultichainResult<Vec<DepositEvent>> {
            let mut deps = self.pending_deposits.lock().unwrap();
            let drained = deps.drain(..).collect::<Vec<_>>();
            Ok(drained)
        }

        async fn current_height(&self) -> MultichainResult<u64> {
            Ok(10_000)
        }

        async fn confirmations(&self, _tx_hash: &Hash) -> MultichainResult<u64> {
            Ok(100)
        }

        async fn send_payment(&self, _to: &Address, _amount: Amount) -> MultichainResult<Hash> {
            Ok(Hash([0xAA; 32]))
        }

        async fn transfer_token(
            &self,
            token: &Asset,
            to: &Address,
            amount: Amount,
        ) -> MultichainResult<Hash> {
            self.transfer_calls.lock().unwrap().push((
                token.id.to_string(),
                to.encoded.clone(),
                amount.0,
            ));
            Ok(Hash([0xBB; 32]))
        }

        async fn balance(&self, _address: &Address) -> MultichainResult<Amount> {
            Ok(Amount::ZERO)
        }

        async fn execute_outbound(
            &self,
            _transfer: &crate::types::Transfer,
        ) -> MultichainResult<Hash> {
            Ok(Hash([0xCC; 32]))
        }
    }

    /// Full E2E flow:
    /// 1. User gets a deposit address on Base.
    /// 2. A deposit of tZION arrives → DepositWatcher credits the ledger.
    /// 3. User swaps tZION → tUSDT via SwapExecutor (in-memory AMM).
    /// 4. User requests a withdrawal of tUSDT to an external address.
    /// 5. WithdrawalProcessor processes the pending withdrawal → adapter
    ///    `transfer_token` is called.
    #[tokio::test]
    async fn e2e_deposit_swap_withdraw_flow() {
        let db = Arc::new(Mutex::new(Db::open_in_memory().unwrap()));
        let ledger = WalletLedger::new(Arc::clone(&db));

        // --- Setup DEX with tZION/tUSDT AMM pool ---
        let base = ChainId::Base;
        let tzion = evm_asset(base, "tZION", "0xC5E79b8C6475137aC3a982651097a219B63b0c33");
        let tusdt = evm_asset(base, "tUSDT", "0x677693fbFDe6a9EeA655033fffF93054B559552C");

        let mut dex = DexRouter::new();
        dex.add_pool(Pool {
            id: 1,
            asset_a: tzion.clone(),
            asset_b: tusdt.clone(),
            reserve_a: Amount::new(1_000_000_000_000_000_000_000), // 1000 tZION
            reserve_b: Amount::new(1_000_000_000_000_000_000_000), // 1000 tUSDT
            fee_bps: 30,
            amm_pair: None, // in-memory AMM for this test
            amm_factory: None,
        });

        // --- Setup mock adapter with deposit simulation ---
        let mut adapters = ChainAdapterRegistry::new();
        let mock = EvmDepositMockAdapter::new();
        let deposits_handle = mock.deposits_handle();
        let transfers_handle = mock.transfers_handle();
        adapters.register(base, Box::new(mock));
        let adapters = Arc::new(adapters);

        // --- Setup SwapExecutor ---
        let executor = SwapExecutor::new(
            Arc::clone(&db),
            Arc::clone(&adapters),
            ledger.clone(),
            Arc::new(RwLock::new(dex)),
        );

        // --- Setup DepositWatcher ---
        let deposit_watcher = crate::multichain_wallet::deposits::DepositWatcher::new(
            Arc::clone(&db),
            Arc::clone(&adapters),
            ledger.clone(),
        );

        // --- Setup WithdrawalProcessor ---
        let withdrawal_processor = crate::multichain_wallet::withdrawals::WithdrawalProcessor::new(
            Arc::clone(&db),
            Arc::clone(&adapters),
            ledger.clone(),
        );

        let user_id = "e2e_user";

        // --- Step 1: Register a deposit address for the user ---
        let deposit_address = Address::new(
            base,
            vec![0x11u8; 20],
            "0x1111111111111111111111111111111111111111",
        )
        .unwrap();
        {
            let db_lock = db.lock().await;
            db_lock
                .save_wallet_address(&crate::multichain_wallet::types::WalletAddress {
                    address: deposit_address.clone(),
                    user_id: user_id.to_string(),
                    chain: base,
                    chain_id: None,
                    purpose: crate::multichain_wallet::types::AddressPurpose::Deposit,
                    public_key: None,
                    derivation_path: "m/44'/60'/0'/0/0".to_string(),
                    is_external: false,
                    created_at: chrono::Utc::now(),
                })
                .unwrap();
        }

        // --- Step 2: Simulate a deposit of 100 tZION (18 decimals) ---
        let deposit_amount = Amount::new(100_000_000_000_000_000_000u128); // 100 tZION
        {
            let mut deps = deposits_handle.lock().unwrap();
            deps.push(DepositEvent {
                chain: base,
                tx_hash: Hash([0x42; 32]),
                recipient: deposit_address.clone(),
                amount: deposit_amount,
                memo: None,
                confirmations: 100, // above finality threshold
                asset: Some(tzion.clone()),
            });
        }

        // Run deposit watcher poll — should credit the ledger.
        deposit_watcher.poll_all().await.unwrap();

        // Verify the user's tZION balance was credited.
        let tzion_balance = ledger.balance(user_id, &tzion).await.unwrap();
        assert_eq!(
            tzion_balance.0, deposit_amount.0,
            "tZION should be credited after deposit"
        );

        // --- Step 3: Swap tZION → tUSDT (custodial, no recipient) ---
        let swap_amount = Amount::new(50_000_000_000_000_000_000u128); // 50 tZION
        let order = executor
            .execute_swap(
                user_id,
                &tzion,
                &tusdt,
                swap_amount,
                Amount::ZERO,
                None, // custodial — output stays on ledger
            )
            .await
            .unwrap();

        assert_eq!(order.status, DexOrderStatus::Executed);
        assert!(order.amount_out.0 > 0, "swap should produce output");

        // Verify ledger: tZION decreased, tUSDT increased.
        let tzion_after_swap = ledger.balance(user_id, &tzion).await.unwrap();
        assert_eq!(
            tzion_after_swap.0,
            deposit_amount.0 - swap_amount.0,
            "tZION should be debited by swap amount"
        );

        let tusdt_after_swap = ledger.balance(user_id, &tusdt).await.unwrap();
        assert_eq!(
            tusdt_after_swap.0, order.amount_out.0,
            "tUSDT should be credited with swap output"
        );

        // --- Step 4: Request withdrawal of tUSDT to an external address ---
        let withdraw_recipient = "0x2222222222222222222222222222222222222222";
        let withdraw_amount = order.amount_out;
        let withdrawal_id = withdrawal_processor
            .request_withdraw(user_id, &tusdt, withdraw_amount, withdraw_recipient)
            .await
            .unwrap();

        assert!(!withdrawal_id.is_empty(), "withdrawal ID should be set");

        // Verify ledger: tUSDT debited immediately (reserved).
        let tusdt_after_withdraw_req = ledger.balance(user_id, &tusdt).await.unwrap();
        assert_eq!(
            tusdt_after_withdraw_req.0, 0,
            "tUSDT should be debited after withdrawal request"
        );

        // --- Step 5: Process pending withdrawals → adapter transfer_token ---
        withdrawal_processor.process_pending().await.unwrap();

        // Verify the adapter was called with the right parameters.
        {
            let transfers = transfers_handle.lock().unwrap();
            assert_eq!(transfers.len(), 1, "one outbound transfer should occur");
            assert_eq!(transfers[0].0, tusdt.id.to_string());
            assert_eq!(transfers[0].1, withdraw_recipient);
            assert_eq!(transfers[0].2, withdraw_amount.0);
        }

        // Verify the withdrawal record is now marked as sent.
        let withdrawals = {
            let db_lock = db.lock().await;
            db_lock.load_withdrawals_for_user(user_id).unwrap()
        };
        assert_eq!(withdrawals.len(), 1);
        assert_eq!(
            withdrawals[0].status,
            crate::multichain_wallet::types::WithdrawalStatus::Sent
        );
        assert!(withdrawals[0].tx_hash.is_some());
    }
}
