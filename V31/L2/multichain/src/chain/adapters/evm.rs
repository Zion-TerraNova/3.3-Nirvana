//! EVM adapter — alloy provider with optional local signer.
//!
//! Mainnet Alpha capabilities:
//! - read chain height, native balance, tx confirmations,
//! - watch `BridgeBurn` events on wZION,
//! - send native payments when a wallet is configured,
//! - call `ZIONBridge.submitLockProof` when the configured wallet is a validator.

use alloy_consensus::{SignableTransaction, Signed, TxEnvelope, TxLegacy};
use alloy_dyn_abi::{DynSolType, DynSolValue};
use alloy_eips::eip2718::Encodable2718;
use alloy_primitives::{keccak256, Address as EthAddress, TxKind, B256, U256};
use alloy_provider::network::Ethereum;
use alloy_provider::transport::layers::RetryBackoffLayer;
use alloy_provider::{DynProvider, Provider, RootProvider};
use alloy_rpc_client::ClientBuilder;
use alloy_rpc_types_eth::{BlockId, Filter, Log, TransactionRequest};
use alloy_signer::SignerSync;
use alloy_signer_local::PrivateKeySigner;
use async_trait::async_trait;
use std::collections::HashMap;
use std::str::FromStr;

use zion_l1_types::{Address, Amount, Asset, ChainFamily, ChainId, Hash};

use crate::chain::adapter::{
    ChainAdapter, DepositEvent, HtlcOperator, SourceLockExpectation, VerifiedSourceLock,
};
use crate::contracts::ZionContracts;
use crate::error::{MultichainError, MultichainResult};
use crate::types::{Transfer, TransferDirection};

// ─────────────────────────────────────────────────────────────────────────────
// ABI shims over `alloy-dyn-abi`
//
// The adapter's encode/decode call sites used to go through `ethers::abi`.
// These thin helpers keep the call sites readable (`encode(&[..])`,
// `decode(&[..], data)`) while the actual work is done by alloy's dynamic ABI.
// `Token`/`ParamType` are aliases to alloy's value/type enums, whose variant
// names match the ethers ones (Uint, Address, FixedBytes, String, Bool, ...).
// ─────────────────────────────────────────────────────────────────────────────

type Token = DynSolValue;
type ParamType = DynSolType;
/// Kept as an alias so the rest of the module keeps using `H256` for topics.
type H256 = B256;

fn encode(tokens: &[Token]) -> Vec<u8> {
    DynSolValue::Tuple(tokens.to_vec()).abi_encode_params()
}

fn decode(types: &[ParamType], data: &[u8]) -> Result<Vec<Token>, alloy_dyn_abi::Error> {
    match DynSolType::Tuple(types.to_vec()).abi_decode(data)? {
        DynSolValue::Tuple(items) => Ok(items),
        // A single non-tuple value decodes as itself; keep the Vec shape.
        other => Ok(vec![other]),
    }
}

/// `bytes32` argument. ethers' `fx32(Vec<u8>)` carried its own
/// length; alloy requires the declared size, and every use here is 32 bytes.
fn fx32(bytes: impl AsRef<[u8]>) -> Token {
    Token::FixedBytes(B256::from_slice(bytes.as_ref()), 32)
}

fn token_bool(token: &Token) -> bool {
    token.as_bool().unwrap_or_default()
}

fn token_string(token: &Token) -> Option<String> {
    token.as_str().map(ToString::to_string)
}

fn token_uint_at(tokens: &[Token], index: usize) -> Option<U256> {
    tokens.get(index).and_then(|t| t.as_uint()).map(|(v, _)| v)
}

fn token_string_at(tokens: &[Token], index: usize) -> Option<String> {
    tokens.get(index).and_then(token_string)
}

/// Read-only `eth_call` request against `to` with ABI `data`.
fn call_request(to: EthAddress, data: Vec<u8>) -> TransactionRequest {
    TransactionRequest {
        to: Some(TxKind::Call(to)),
        input: data.into(),
        ..Default::default()
    }
}

const BRIDGE_BURN_SIG: &str = "BridgeBurn(address,uint256,string,bytes32,uint256)";
const BRIDGE_MINT_SIG: &str = "BridgeMint(address,uint256,bytes32,uint256)";
const SUBMIT_LOCK_PROOF_SIG: &str = "submitLockProof(bytes32,address,uint256,uint256,string)";
const CONFIRM_BURN_RELEASE_SIG: &str = "confirmBurnRelease(bytes32,address,uint256,string)";
const HAS_ROLE_SIG: &str = "hasRole(bytes32,address)";
const ERC20_BALANCE_OF_SIG: &str = "balanceOf(address)";
const ERC20_TRANSFER_SIG: &str = "transfer(address,uint256)";
const ERC20_TRANSFER_EVENT_SIG: &str = "Transfer(address,address,uint256)";
const AMM_SWAP_SIG: &str = "swap(uint256,uint256,address)";
const AMM_GET_RESERVES_SIG: &str = "getReserves()";
const AMM_TOKEN0_SIG: &str = "token0()";
const AMM_GET_AMOUNT_OUT_SIG: &str = "getAmountOut(uint256,uint256,uint256)";
const AMM_ROUTER_SWAP_SIG: &str =
    "swapExactTokensForTokens(uint256,uint256,address[],address,uint256)";
const AMM_ROUTER_ADD_LIQ_SIG: &str =
    "addLiquidity(address,address,uint256,uint256,uint256,uint256,address,uint256)";
const AMM_ROUTER_REMOVE_LIQ_SIG: &str =
    "removeLiquidity(address,address,uint256,uint256,uint256,uint256,address,uint256)";
const AMM_ROUTER_GET_AMOUNTS_OUT_SIG: &str = "getAmountsOut(uint256,address[])";
const AMM_FACTORY_PAIR_FOR_SIG: &str = "pairFor(address,address)";
const ERC20_APPROVE_SIG: &str = "approve(address,uint256)";
const HTLC_LOCK_SIG: &str = "lock(bytes32,bytes32,uint256,address,uint256,address,string,string)";
const HTLC_CLAIM_SIG: &str = "claim(bytes32,bytes32)";
const HTLC_REFUND_SIG: &str = "refund(bytes32)";
const HTLC_GET_LOCK_SIG: &str = "getLock(bytes32)";

// Uniswap V3 function signatures
const V3_QUOTE_EXACT_INPUT_SINGLE_SIG: &str =
    "quoteExactInputSingle((address,address,uint256,uint24,uint160))";
const V3_EXACT_INPUT_SINGLE_SIG: &str =
    "exactInputSingle((address,address,uint24,address,uint256,uint256,uint160))";
const V3_QUOTE_EXACT_INPUT_SINGLE_LEGACY_SIG: &str =
    "quoteExactInputSingle(address,address,uint256,uint24,uint160)";

/// `ZIONAtomicSwap.HTLCLock`, without the two informational strings.
struct OnChainLock {
    initiator: EthAddress,
    recipient: EthAddress,
    token: EthAddress,
    amount: U256,
    hashlock: B256,
    timelock: U256,
    claimed: bool,
    refunded: bool,
}

/// Decode the `getLock(bytes32)` return value (one dynamic struct).
fn decode_htlc_lock(data: &[u8]) -> Option<OnChainLock> {
    let fields = DynSolType::Tuple(vec![
        ParamType::Address,
        ParamType::Address,
        ParamType::Address,
        ParamType::Uint(256),
        ParamType::FixedBytes(32),
        ParamType::Uint(256),
        ParamType::Bool,
        ParamType::Bool,
        ParamType::String,
        ParamType::String,
    ]);
    let decoded = DynSolType::Tuple(vec![fields])
        .abi_decode_params(data)
        .ok()?;
    let lock = decoded.as_tuple()?.first()?.as_tuple()?;
    Some(OnChainLock {
        initiator: lock.first()?.as_address()?,
        recipient: lock.get(1)?.as_address()?,
        token: lock.get(2)?.as_address()?,
        amount: token_uint_at(lock, 3)?,
        hashlock: B256::from_slice(lock.get(4)?.as_fixed_bytes()?.0),
        timelock: token_uint_at(lock, 5)?,
        claimed: lock.get(6)?.as_bool()?,
        refunded: lock.get(7)?.as_bool()?,
    })
}

/// EVM adapter configured for a specific RPC, optional signer and contracts.
pub struct EvmAdapter {
    name: String,
    chain: ChainId,
    provider: DynProvider,
    wallet: Option<PrivateKeySigner>,
    contracts: Option<ZionContracts>,
    token_registry: HashMap<EthAddress, Asset>,
}

fn build_token_registry(
    chain: ChainId,
    contracts: Option<&ZionContracts>,
) -> HashMap<EthAddress, Asset> {
    let mut registry = HashMap::new();
    let Some(contracts) = contracts else {
        return registry;
    };

    if let Ok(addr) = EthAddress::from_str(&contracts.wzion) {
        registry.insert(
            addr,
            Asset::with_contract(chain, "wZION", contracts.wzion.clone(), 18, "Wrapped ZION"),
        );
    }

    for (ticker, info) in &contracts.tokens {
        if let Ok(addr) = EthAddress::from_str(&info.contract) {
            registry.insert(
                addr,
                Asset::with_contract(
                    chain,
                    ticker.clone(),
                    info.contract.clone(),
                    info.decimals,
                    ticker.clone(),
                ),
            );
        }
    }

    registry
}

impl EvmAdapter {
    pub fn new(
        name: impl Into<String>,
        chain: ChainId,
        rpc_url: &str,
        wallet: Option<PrivateKeySigner>,
        contracts: Option<ZionContracts>,
    ) -> MultichainResult<Self> {
        // Retry layer for public-RPC rate limits (HTTP 429 / `over rate limit`
        // JSON-RPC errors) — mirrors the previous RetryClient config: 10
        // rate-limit retries, 400 ms initial backoff. The compute-unit budget is
        // effectively unlimited (`100k CU/s ÷ 20 CU/req`), because the old
        // client did not throttle requests either.
        let url = reqwest::Url::from_str(rpc_url)
            .map_err(|e| MultichainError::Config(format!("invalid EVM RPC {rpc_url}: {e}")))?;
        let client = ClientBuilder::default()
            .layer(RetryBackoffLayer::new(10, 400, 100_000))
            .http(url);
        let provider = RootProvider::<Ethereum>::new(client).erased();

        let token_registry = build_token_registry(chain, contracts.as_ref());

        Ok(Self {
            name: name.into(),
            chain,
            provider,
            wallet,
            contracts,
            token_registry,
        })
    }

    fn to_eth_address(&self, addr: &Address) -> MultichainResult<EthAddress> {
        if addr.chain != self.chain {
            return Err(MultichainError::Validation(format!(
                "expected {} EVM address, got {}",
                self.name,
                addr.chain.as_str()
            )));
        }
        EthAddress::from_str(&addr.encoded)
            .map_err(|e| MultichainError::Validation(format!("invalid EVM address: {e}")))
    }

    fn wzion_address(&self) -> Option<EthAddress> {
        self.contracts.as_ref()?.wzion.parse().ok()
    }

    fn bridge_address(&self) -> Option<EthAddress> {
        self.contracts.as_ref()?.bridge.parse().ok()
    }

    fn wzion_asset(&self) -> Option<Asset> {
        let contract = self.contracts.as_ref()?.wzion.clone();
        Some(Asset::with_contract(
            self.chain,
            "wZION",
            contract,
            18,
            "Wrapped ZION",
        ))
    }

    fn atomic_swap_address(&self) -> Option<EthAddress> {
        self.contracts.as_ref()?.atomic_swap.parse().ok()
    }

    /// Check one view of the lock at `block` against what the swap requires.
    async fn check_htlc_lock(
        &self,
        swap: EthAddress,
        operator: EthAddress,
        token: EthAddress,
        min_amount: U256,
        expected: &SourceLockExpectation,
        block: BlockId,
    ) -> MultichainResult<OnChainLock> {
        let refuse =
            |why: &str| MultichainError::Validation(format!("source lock not verified: {why}"));
        // The operator claims with id = hashlock, so that is the only id read.
        let mut call = Self::function_selector(HTLC_GET_LOCK_SIG).to_vec();
        call.extend_from_slice(&encode(&[fx32(expected.hashlock.0)]));
        let bytes = self
            .provider
            .call(call_request(swap, call))
            .block(block)
            .await
            .map_err(|e| MultichainError::Internal(format!("getLock call failed: {e}")))?;
        let lock = decode_htlc_lock(&bytes)
            .ok_or_else(|| MultichainError::Internal("cannot decode getLock".to_string()))?;

        if lock.timelock.is_zero() {
            return Err(refuse(
                "no lock with id = hashlock (or not enough confirmations)",
            ));
        }
        if lock.claimed || lock.refunded {
            return Err(refuse("lock is already settled"));
        }
        if lock.recipient != operator {
            return Err(refuse("recipient is not the operator"));
        }
        if lock.token != token {
            return Err(refuse("wrong token"));
        }
        if lock.amount < min_amount {
            return Err(refuse("locked amount is too low"));
        }
        if lock.hashlock != B256::from(expected.hashlock.0) {
            return Err(refuse("hashlock mismatch"));
        }
        if lock.timelock < U256::from(expected.min_expires_at) {
            return Err(refuse("timelock expires too early"));
        }
        Ok(lock)
    }

    fn topic0(signature: &str) -> H256 {
        keccak256(signature.as_bytes())
    }

    fn function_selector(sig: &str) -> [u8; 4] {
        let hash = keccak256(sig.as_bytes());
        [hash[0], hash[1], hash[2], hash[3]]
    }

    fn make_filter(address: EthAddress, from_block: u64, to_block: u64, topic0: H256) -> Filter {
        Filter::new()
            .address(address)
            .from_block(from_block)
            .to_block(to_block)
            .event_signature(topic0)
    }

    async fn is_validator(
        &self,
        bridge: EthAddress,
        account: EthAddress,
    ) -> MultichainResult<bool> {
        let role = keccak256("VALIDATOR_ROLE".as_bytes());
        let mut call = Self::function_selector(HAS_ROLE_SIG).to_vec();
        let args = encode(&[fx32(role.as_slice()), Token::Address(account)]);
        call.extend_from_slice(&args);

        let bytes = self
            .provider
            .call(call_request(bridge, call))
            .block(BlockId::latest())
            .block(BlockId::latest())
            .await
            .map_err(|e| MultichainError::Internal(format!("hasRole call failed: {e}")))?;

        let tokens = decode(&[ParamType::Bool], &bytes)
            .map_err(|e| MultichainError::Internal(format!("decode hasRole: {e}")))?;
        Ok(tokens.first().map(token_bool).unwrap_or(false))
    }

    fn evm_chain_id(&self) -> u64 {
        match self.chain {
            ChainId::Ethereum => 1,
            ChainId::Base => 8453,
            ChainId::Arbitrum => 42161,
            ChainId::Optimism => 10,
            ChainId::Bsc => 56,
            ChainId::Polygon => 137,
            ChainId::Avalanche => 43_114,
            ChainId::Zksync => 324,
            ChainId::Linea => 59_144,
            ChainId::Robinhood => 4_663,
            _ => 1,
        }
    }

    async fn send_transaction(
        &self,
        to: EthAddress,
        data: Vec<u8>,
        value: U256,
    ) -> MultichainResult<Hash> {
        let wallet = self
            .wallet
            .as_ref()
            .ok_or_else(|| MultichainError::Unsupported("EVM wallet not configured".to_string()))?;

        // Legacy (type-0) transaction with an explicit gas price. The adapter
        // has always signed this shape (ethers' signer middleware filled nonce
        // and `eth_gasPrice`); the parity harness pins the resulting bytes, so
        // switching to EIP-1559 fillers would be a visible, reviewed change.
        let chain_id = self.evm_chain_id();
        let nonce = self
            .provider
            .get_transaction_count(wallet.address())
            .await
            .map_err(|e| MultichainError::Internal(format!("nonce fetch failed: {e}")))?;
        let gas_price = self
            .provider
            .get_gas_price()
            .await
            .map_err(|e| MultichainError::Internal(format!("gas price fetch failed: {e}")))?;

        let tx = TxLegacy {
            chain_id: Some(chain_id),
            nonce,
            gas_price,
            gas_limit: 300_000,
            to: TxKind::Call(to),
            value,
            input: data.into(),
        };
        let signature = wallet
            .sign_hash_sync(&tx.signature_hash())
            .map_err(|e| MultichainError::Internal(format!("sign transaction failed: {e}")))?;
        let envelope = TxEnvelope::Legacy(Signed::new_unchecked(tx, signature, B256::ZERO));
        let raw = envelope.encoded_2718();

        let pending = self
            .provider
            .send_raw_transaction(&raw)
            .await
            .map_err(|e| MultichainError::Internal(format!("send_transaction failed: {e}")))?;
        let receipt = pending.get_receipt().await.map_err(|e| {
            MultichainError::Internal(format!("transaction confirmation failed: {e}"))
        })?;

        if !receipt.status() {
            return Err(MultichainError::Internal(format!(
                "transaction {} reverted on-chain",
                receipt.transaction_hash
            )));
        }

        Ok(Hash::new(receipt.transaction_hash.0))
    }

    fn address_from_topic(topic: H256) -> EthAddress {
        let bytes = topic.as_slice();
        EthAddress::from_slice(&bytes[12..])
    }

    fn decode_burn_log(&self, log: &Log) -> Option<DepositEvent> {
        let from = Self::address_from_topic(log.topics().get(1).copied()?);
        let _burn_id = log.topics().get(2).copied()?;
        let tokens = decode(
            &[
                ParamType::Uint(256),
                ParamType::String,
                ParamType::Uint(256),
            ],
            log.inner.data.data.as_ref(),
        )
        .ok()?;
        let amount = token_uint_at(&tokens, 0)?;
        let l1_recipient = token_string_at(&tokens, 1)?;

        let from_addr = Address::new(
            self.chain,
            from.as_slice().to_vec(),
            format!("0x{}", hex::encode(from.as_slice())),
        )
        .ok()?;

        let asset = self.wzion_asset()?;

        Some(DepositEvent {
            chain: self.chain,
            tx_hash: log
                .transaction_hash
                .map(|h| Hash::new(h.0))
                .unwrap_or_default(),
            recipient: from_addr,
            amount: Amount::new(amount.to::<u128>()),
            memo: Some(format!("BRIDGE:zion-l1:{}", l1_recipient)),
            confirmations: 1,
            asset: Some(asset),
        })
    }

    fn decode_mint_log(&self, log: &Log) -> Option<DepositEvent> {
        let recipient = Self::address_from_topic(log.topics().get(1).copied()?);
        let _l1_tx_hash = log.topics().get(2).copied()?;
        let tokens = decode(
            &[ParamType::Uint(256), ParamType::Uint(256)],
            log.inner.data.data.as_ref(),
        )
        .ok()?;
        let amount = token_uint_at(&tokens, 0)?;

        let recipient_addr = Address::new(
            self.chain,
            recipient.as_slice().to_vec(),
            format!("0x{}", hex::encode(recipient.as_slice())),
        )
        .ok()?;

        let asset = self.wzion_asset()?;

        Some(DepositEvent {
            chain: self.chain,
            tx_hash: log
                .transaction_hash
                .map(|h| Hash::new(h.0))
                .unwrap_or_default(),
            recipient: recipient_addr,
            amount: Amount::new(amount.to::<u128>()),
            memo: None,
            confirmations: 1,
            asset: Some(asset),
        })
    }

    fn decode_erc20_transfer_log(
        &self,
        log: &Log,
        asset: &Asset,
        tip: u64,
    ) -> Option<DepositEvent> {
        if log.topics().len() != 3 {
            return None;
        }
        let _from = Self::address_from_topic(log.topics().get(1).copied()?);
        let to = Self::address_from_topic(log.topics().get(2).copied()?);

        let tokens = decode(&[ParamType::Uint(256)], log.inner.data.data.as_ref()).ok()?;
        let amount = token_uint_at(&tokens, 0)?;

        let recipient_addr = Address::new(
            self.chain,
            to.as_slice().to_vec(),
            format!("0x{}", hex::encode(to.as_slice())),
        )
        .ok()?;

        let confirmations = log.block_number.map_or(1, |bn| tip.saturating_sub(bn) + 1);

        Some(DepositEvent {
            chain: self.chain,
            tx_hash: log
                .transaction_hash
                .map(|h| Hash::new(h.0))
                .unwrap_or_default(),
            recipient: recipient_addr,
            amount: Amount::new(amount.to::<u128>()),
            memo: None,
            confirmations,
            asset: Some(asset.clone()),
        })
    }
}

impl EvmAdapter {
    async fn submit_lock_proof(
        &self,
        transfer: &Transfer,
        bridge: EthAddress,
    ) -> MultichainResult<Hash> {
        let l1_tx_hash = Self::parse_tx_hash(&transfer.id);
        let recipient = self.to_eth_address(&transfer.target.address)?;
        // Zion L1 flowers (6 decimals) -> wZION wei (18 decimals).
        let amount_flowers = transfer.target.amount.0;
        let amount_wei = if transfer.source.address.chain == ChainId::ZionL1 {
            amount_flowers.saturating_mul(1_000_000_000_000u128)
        } else {
            amount_flowers
        };
        let amount = U256::from(amount_wei);
        let l1_block_height = U256::from(0u64);
        let l1_sender = transfer.source.address.encoded.clone();

        let mut data = Self::function_selector(SUBMIT_LOCK_PROOF_SIG).to_vec();
        let args = encode(&[
            fx32(l1_tx_hash.as_slice()),
            Token::Address(recipient),
            Token::Uint(amount, 256),
            Token::Uint(l1_block_height, 256),
            Token::String(l1_sender),
        ]);
        data.extend_from_slice(&args);

        self.send_transaction(bridge, data, U256::ZERO).await
    }

    async fn confirm_burn_release(
        &self,
        transfer: &Transfer,
        bridge: EthAddress,
    ) -> MultichainResult<Hash> {
        let burn_id = Self::parse_tx_hash(&transfer.id);
        let evm_burner = self.to_eth_address(&transfer.source.address)?;
        // wZION amount is already in 18-decimal wei on the EVM side.
        let amount = U256::from(transfer.source.amount.0);
        let l1_recipient = transfer.target.address.encoded.clone();

        let mut data = Self::function_selector(CONFIRM_BURN_RELEASE_SIG).to_vec();
        let args = encode(&[
            fx32(burn_id.as_slice()),
            Token::Address(evm_burner),
            Token::Uint(amount, 256),
            Token::String(l1_recipient),
        ]);
        data.extend_from_slice(&args);

        self.send_transaction(bridge, data, U256::ZERO).await
    }

    fn parse_htlc_hash(transfer: &Transfer) -> MultichainResult<H256> {
        let id = transfer.id.as_str();
        let hash_hex = id
            .rsplit_once('-')
            .map(|(_, h)| h)
            .filter(|h| h.len() == 64)
            .ok_or_else(|| {
                MultichainError::Validation(format!("invalid HTLC transfer id: {id}"))
            })?;
        let bytes = hex::decode(hash_hex).map_err(|_| {
            MultichainError::Validation(format!("invalid HTLC hash hex: {hash_hex}"))
        })?;
        if bytes.len() != 32 {
            return Err(MultichainError::Validation(
                "HTLC hash must be 32 bytes".to_string(),
            ));
        }
        Ok(H256::from_slice(&bytes))
    }

    fn htlc_token_address(
        &self,
        asset: &crate::types::TransferEndpoint,
    ) -> MultichainResult<EthAddress> {
        match asset.asset.id.ticker.as_str() {
            "ETH" => Ok(EthAddress::ZERO),
            "wZION" => self.wzion_address().ok_or_else(|| {
                MultichainError::Config("wZION contract not configured".to_string())
            }),
            _ => Err(MultichainError::Unsupported(format!(
                "HTLC token {} not supported",
                asset.asset.id.ticker
            ))),
        }
    }

    fn scale_to_18_decimals(amount: u128, from_decimals: u8) -> u128 {
        if from_decimals >= 18 {
            amount
        } else {
            amount.saturating_mul(10u128.pow(u32::from(18 - from_decimals)))
        }
    }

    async fn htlc_lock(&self, transfer: &Transfer, swap: EthAddress) -> MultichainResult<Hash> {
        let id = Self::parse_htlc_hash(transfer)?;
        let hashlock = transfer
            .hashlock
            .ok_or_else(|| MultichainError::Validation("HTLC lock missing hashlock".to_string()))?;
        let timelock = transfer
            .timelock
            .ok_or_else(|| MultichainError::Validation("HTLC lock missing timelock".to_string()))?;

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        if timelock <= now {
            return Err(MultichainError::Validation(format!(
                "HTLC timelock must be in the future (now={now}, timelock={timelock})"
            )));
        }
        let duration = timelock - now;

        let token = self.htlc_token_address(&transfer.source)?;
        let amount = U256::from(Self::scale_to_18_decimals(
            transfer.source.amount.0,
            transfer.source.asset.decimals,
        ));
        let recipient = self.to_eth_address(&transfer.target.address)?;

        let counterparty_chain = transfer.source.address.chain.as_str().to_string();
        let counterparty_addr = transfer.source.address.encoded.clone();

        let mut data = Self::function_selector(HTLC_LOCK_SIG).to_vec();
        let args = encode(&[
            fx32(id.as_slice()),
            fx32(hashlock.0),
            Token::Uint(U256::from(duration), 256),
            Token::Address(token),
            Token::Uint(amount, 256),
            Token::Address(recipient),
            Token::String(counterparty_chain),
            Token::String(counterparty_addr),
        ]);
        data.extend_from_slice(&args);

        let value = if token == EthAddress::ZERO {
            amount
        } else {
            U256::ZERO
        };
        self.send_transaction(swap, data, value).await
    }

    async fn htlc_claim(&self, transfer: &Transfer, swap: EthAddress) -> MultichainResult<Hash> {
        let id = Self::parse_htlc_hash(transfer)?;
        let preimage = transfer.preimage.ok_or_else(|| {
            MultichainError::Validation("HTLC claim missing preimage".to_string())
        })?;

        let mut data = Self::function_selector(HTLC_CLAIM_SIG).to_vec();
        let args = encode(&[fx32(id.as_slice()), fx32(preimage.0)]);
        data.extend_from_slice(&args);

        self.send_transaction(swap, data, U256::ZERO).await
    }

    async fn htlc_refund(&self, transfer: &Transfer, swap: EthAddress) -> MultichainResult<Hash> {
        let id = Self::parse_htlc_hash(transfer)?;

        let mut data = Self::function_selector(HTLC_REFUND_SIG).to_vec();
        let args = encode(&[fx32(id.as_slice())]);
        data.extend_from_slice(&args);

        self.send_transaction(swap, data, U256::ZERO).await
    }

    fn parse_tx_hash(id: &str) -> H256 {
        match hex::decode(id) {
            Ok(v) if v.len() == 32 => H256::from_slice(&v),
            _ => keccak256(id.as_bytes()),
        }
    }

    pub async fn wzion_balance(&self, owner: &Address) -> MultichainResult<Amount> {
        let wzion = self
            .wzion_address()
            .ok_or_else(|| MultichainError::Config("wZION contract not configured".to_string()))?;
        let owner_eth = self.to_eth_address(owner)?;

        let mut call = Self::function_selector(ERC20_BALANCE_OF_SIG).to_vec();
        let args = encode(&[Token::Address(owner_eth)]);
        call.extend_from_slice(&args);

        let bytes = self
            .provider
            .call(call_request(wzion, call))
            .block(BlockId::latest())
            .block(BlockId::latest())
            .await
            .map_err(|e| MultichainError::Internal(format!("wZION balanceOf failed: {e}")))?;
        let tokens = decode(&[ParamType::Uint(256)], &bytes)
            .map_err(|e| MultichainError::Internal(format!("decode wZION balance: {e}")))?;
        let raw = token_uint_at(&tokens, 0).unwrap_or_default();
        Ok(Amount::new(raw.to::<u128>()))
    }

    pub async fn transfer_wzion(&self, to: &Address, amount: Amount) -> MultichainResult<Hash> {
        let wzion = self
            .wzion_address()
            .ok_or_else(|| MultichainError::Config("wZION contract not configured".to_string()))?;
        let to_eth = self.to_eth_address(to)?;

        let mut data = Self::function_selector(ERC20_TRANSFER_SIG).to_vec();
        let args = encode(&[
            Token::Address(to_eth),
            Token::Uint(U256::from(amount.0), 256),
        ]);
        data.extend_from_slice(&args);

        self.send_transaction(wzion, data, U256::ZERO).await
    }
}

#[async_trait]
impl ChainAdapter for EvmAdapter {
    fn name(&self) -> &str {
        &self.name
    }

    fn family(&self) -> ChainFamily {
        ChainFamily::Evm
    }

    async fn health_check(&self) -> MultichainResult<bool> {
        match self.provider.get_block_number().await {
            Ok(_) => Ok(true),
            Err(_) => Ok(false),
        }
    }

    async fn watch_events(&self) -> MultichainResult<Vec<DepositEvent>> {
        let wzion = match self.wzion_address() {
            Some(a) => a,
            None => return Ok(vec![]),
        };

        let tip = self.current_height().await?;
        let from = tip.saturating_sub(100);

        let mut events = Vec::new();

        let burn_filter = Self::make_filter(wzion, from, tip, Self::topic0(BRIDGE_BURN_SIG));
        for log in self
            .provider
            .get_logs(&burn_filter)
            .await
            .unwrap_or_default()
        {
            if let Some(e) = self.decode_burn_log(&log) {
                events.push(e);
            }
        }

        let mint_filter = Self::make_filter(wzion, from, tip, Self::topic0(BRIDGE_MINT_SIG));
        for log in self
            .provider
            .get_logs(&mint_filter)
            .await
            .unwrap_or_default()
        {
            if let Some(e) = self.decode_mint_log(&log) {
                events.push(e);
            }
        }

        Ok(events)
    }

    async fn watch_addresses(&self, addresses: &[Address]) -> MultichainResult<Vec<DepositEvent>> {
        if self.token_registry.is_empty() {
            return Ok(vec![]);
        }

        let tip = self.current_height().await?;
        let from = tip.saturating_sub(10_000);

        let transfer_topic = Self::topic0(ERC20_TRANSFER_EVENT_SIG);
        let token_addresses: Vec<EthAddress> = self.token_registry.keys().copied().collect();
        let topic_addresses: Vec<H256> = addresses
            .iter()
            .filter_map(|addr| self.to_eth_address(addr).ok().map(|a| a.into_word()))
            .collect();

        if topic_addresses.is_empty() || token_addresses.is_empty() {
            return Ok(vec![]);
        }

        let filter = Filter::new()
            .address(token_addresses)
            .from_block(from)
            .to_block(tip)
            .event_signature(transfer_topic)
            .topic2(topic_addresses);

        let mut events = Vec::new();
        for log in self.provider.get_logs(&filter).await.unwrap_or_default() {
            let log_token = log.address();
            let Some(asset) = self.token_registry.get(&log_token) else {
                continue;
            };
            if let Some(e) = self.decode_erc20_transfer_log(&log, asset, tip) {
                events.push(e);
            }
        }

        Ok(events)
    }

    fn supports_htlc(&self) -> bool {
        self.wallet.is_some()
            && self.bridge_address().is_some()
            && self.atomic_swap_address().is_some()
    }

    /// `ZIONAtomicSwap` locks here are native ETH or wZION only.
    fn supports_htlc_asset(&self, asset: &Asset) -> bool {
        self.supports_htlc()
            && asset.id.chain == self.chain
            && match (asset.id.ticker.as_str(), asset.id.contract.as_deref()) {
                ("ETH", None) => true,
                ("wZION", None) => self.wzion_address().is_some(),
                ("wZION", Some(c)) => EthAddress::from_str(c).ok() == self.wzion_address(),
                _ => false,
            }
    }

    fn htlc_operator(&self) -> MultichainResult<HtlcOperator> {
        let wallet = self
            .wallet
            .as_ref()
            .ok_or_else(|| MultichainError::Unsupported("EVM wallet not configured".to_string()))?;
        let swap = self.atomic_swap_address().ok_or_else(|| {
            MultichainError::Config("atomic swap contract not configured".to_string())
        })?;
        let address = wallet.address();
        Ok(HtlcOperator {
            address: Address::new(
                self.chain,
                address.as_slice().to_vec(),
                address.to_checksum(None),
            )?,
            pubkey: None,
            contract: Some(swap.to_checksum(None)),
        })
    }

    async fn verify_source_lock(
        &self,
        expected: &SourceLockExpectation,
    ) -> MultichainResult<VerifiedSourceLock> {
        let refuse =
            |why: &str| MultichainError::Validation(format!("source lock not verified: {why}"));
        let operator = self
            .wallet
            .as_ref()
            .ok_or_else(|| refuse("EVM wallet not configured"))?
            .address();
        let swap = self
            .atomic_swap_address()
            .ok_or_else(|| refuse("atomic swap contract not configured"))?;
        if expected.asset.id.chain != self.chain {
            return Err(refuse("asset is on another chain"));
        }
        let token = match expected.asset.id.ticker.as_str() {
            "ETH" if expected.asset.id.contract.is_none() => EthAddress::ZERO,
            "wZION" => {
                let wzion = self
                    .wzion_address()
                    .ok_or_else(|| refuse("wZION contract not configured"))?;
                if let Some(contract) = expected.asset.id.contract.as_deref() {
                    if EthAddress::from_str(contract).ok() != Some(wzion) {
                        return Err(refuse("unknown wZION contract"));
                    }
                }
                wzion
            }
            _ => return Err(refuse("token not supported by HTLC")),
        };
        // Same scaling as `htlc_lock`.
        let min_amount = U256::from(Self::scale_to_18_decimals(
            expected.min_amount.0,
            expected.asset.decimals,
        ));

        // The lock must hold both `confirmations` blocks deep (it existed) and
        // now (nobody has settled it since).
        let tip = self.current_height().await?;
        let depth = expected.min_confirmations.max(1) - 1;
        let old = tip
            .checked_sub(depth)
            .ok_or_else(|| refuse("chain is shorter than the confirmation depth"))?;
        self.check_htlc_lock(
            swap,
            operator,
            token,
            min_amount,
            expected,
            BlockId::number(old),
        )
        .await?;
        let lock = self
            .check_htlc_lock(
                swap,
                operator,
                token,
                min_amount,
                expected,
                BlockId::latest(),
            )
            .await?;

        Ok(VerifiedSourceLock {
            lock_tx_id: hex::encode(expected.hashlock.0),
            amount: Amount::new(u128::try_from(lock.amount).unwrap_or(u128::MAX)),
            expires_at: u64::try_from(lock.timelock).unwrap_or(u64::MAX),
            sender: lock.initiator.to_checksum(None),
        })
    }

    async fn execute_outbound(&self, transfer: &Transfer) -> MultichainResult<Hash> {
        let bridge = self
            .bridge_address()
            .ok_or_else(|| MultichainError::Config("bridge contract not configured".to_string()))?;
        let wallet = self
            .wallet
            .as_ref()
            .ok_or_else(|| MultichainError::Unsupported("EVM wallet not configured".to_string()))?
            .clone();

        if !self.is_validator(bridge, wallet.address()).await? {
            return Err(MultichainError::Unsupported(
                "configured EVM wallet is not a ZIONBridge validator".to_string(),
            ));
        }

        match transfer.direction {
            TransferDirection::LockMint => self.submit_lock_proof(transfer, bridge).await,
            TransferDirection::BurnRelease => self.confirm_burn_release(transfer, bridge).await,
            TransferDirection::Htlc => {
                let swap = self.atomic_swap_address().ok_or_else(|| {
                    MultichainError::Config("atomic swap contract not configured".to_string())
                })?;
                if transfer.id.starts_with("htlc-lock-") {
                    self.htlc_lock(transfer, swap).await
                } else if transfer.id.starts_with("htlc-claim-") {
                    self.htlc_claim(transfer, swap).await
                } else if transfer.id.starts_with("htlc-refund-") {
                    self.htlc_refund(transfer, swap).await
                } else {
                    Err(MultichainError::Validation(format!(
                        "unknown HTLC transfer id prefix: {}",
                        transfer.id
                    )))
                }
            }
            _ => Err(MultichainError::Unsupported(format!(
                "EVM adapter cannot handle transfer direction {:?}",
                transfer.direction
            ))),
        }
    }

    async fn current_height(&self) -> MultichainResult<u64> {
        let block = self
            .provider
            .get_block_number()
            .await
            .map_err(|e| MultichainError::Internal(e.to_string()))?;
        Ok(block)
    }

    async fn confirmations(&self, tx_hash: &Hash) -> MultichainResult<u64> {
        let h256 = H256::from_slice(tx_hash.as_bytes());
        let receipt = self
            .provider
            .get_transaction_receipt(h256)
            .await
            .map_err(|e| MultichainError::Internal(e.to_string()))?;

        let receipt = match receipt {
            Some(r) => r,
            None => return Ok(0),
        };

        let tx_block = receipt
            .block_number
            .ok_or_else(|| MultichainError::Internal("receipt missing block_number".to_string()))?;
        let tip = self.current_height().await?;
        Ok(tip.saturating_sub(tx_block) + 1)
    }

    async fn send_payment(&self, to: &Address, amount: Amount) -> MultichainResult<Hash> {
        let eth_addr = self.to_eth_address(to)?;
        self.send_transaction(eth_addr, vec![], U256::from(amount.0))
            .await
    }

    async fn transfer_token(
        &self,
        token: &zion_l1_types::Asset,
        to: &Address,
        amount: Amount,
    ) -> MultichainResult<Hash> {
        let token_addr = match token.id.contract.as_deref() {
            Some(addr) => EthAddress::from_str(addr)
                .map_err(|e| MultichainError::Validation(format!("invalid token contract: {e}")))?,
            None if token.id.ticker == "wZION" => self.wzion_address().ok_or_else(|| {
                MultichainError::Config("wZION contract not configured".to_string())
            })?,
            None => {
                return Err(MultichainError::Validation(format!(
                    "token contract address required for {}",
                    token.id
                )))
            }
        };

        let to_eth = self.to_eth_address(to)?;
        let mut data = Self::function_selector(ERC20_TRANSFER_SIG).to_vec();
        let args = encode(&[
            Token::Address(to_eth),
            Token::Uint(U256::from(amount.0), 256),
        ]);
        data.extend_from_slice(&args);

        self.send_transaction(token_addr, data, U256::ZERO).await
    }

    /// Execute an on-chain AMM swap through a ZIONAMM pair contract.
    ///
    /// This performs a single-hop swap: `amount_in` of `token_in` is sent to the
    /// pair contract, then `swap()` is called to send the output to `recipient`.
    /// Returns the tx hash and the actual output amount.
    async fn amm_swap(
        &self,
        pair_address: &str,
        token_in: &Asset,
        token_out: &Asset,
        amount_in: Amount,
        recipient: &Address,
    ) -> MultichainResult<(Hash, Amount)> {
        let pair = EthAddress::from_str(pair_address)
            .map_err(|e| MultichainError::Validation(format!("invalid pair address: {e}")))?;

        let token_in_addr = match token_in.id.contract.as_deref() {
            Some(addr) => EthAddress::from_str(addr).map_err(|e| {
                MultichainError::Validation(format!("invalid token_in contract: {e}"))
            })?,
            None => {
                return Err(MultichainError::Validation(format!(
                    "token_in contract address required for {}",
                    token_in.id
                )))
            }
        };

        let _token_out_addr = match token_out.id.contract.as_deref() {
            Some(addr) => EthAddress::from_str(addr).map_err(|e| {
                MultichainError::Validation(format!("invalid token_out contract: {e}"))
            })?,
            None => {
                return Err(MultichainError::Validation(format!(
                    "token_out contract address required for {}",
                    token_out.id
                )))
            }
        };

        let recipient_eth = if recipient.encoded.is_empty() {
            // Custodial swap: send output back to the hot wallet itself.
            self.wallet.as_ref().map(|w| w.address()).ok_or_else(|| {
                MultichainError::Unsupported(
                    "amm_swap: no wallet configured for custodial recipient".to_string(),
                )
            })?
        } else {
            self.to_eth_address(recipient)?
        };

        // 1. Query token0 to determine swap direction
        let token0_data = Self::function_selector(AMM_TOKEN0_SIG).to_vec();
        let token0_result = self
            .provider
            .call(call_request(pair, token0_data.clone()))
            .block(BlockId::latest())
            .await
            .map_err(|e| MultichainError::Internal(format!("token0() call failed: {e}")))?;
        let token0 = decode(&[ParamType::Address], &token0_result)
            .map_err(|e| MultichainError::Internal(format!("token0() decode failed: {e}")))?
            .into_iter()
            .next()
            .and_then(|t| t.as_address())
            .ok_or_else(|| MultichainError::Internal("token0() returned no address".to_string()))?;

        let token_in_is_token0 = token0 == token_in_addr;

        // 2. Query reserves to calculate expected output
        let reserves_data = Self::function_selector(AMM_GET_RESERVES_SIG).to_vec();
        let reserves_result = self
            .provider
            .call(call_request(pair, reserves_data.clone()))
            .block(BlockId::latest())
            .await
            .map_err(|e| MultichainError::Internal(format!("getReserves() call failed: {e}")))?;
        let reserves_tokens = decode(
            &[
                ParamType::Uint(112),
                ParamType::Uint(112),
                ParamType::Uint(32),
            ],
            &reserves_result,
        )
        .map_err(|e| MultichainError::Internal(format!("getReserves() decode failed: {e}")))?;
        let reserve0: U256 = reserves_tokens
            .first()
            .and_then(|t| t.as_uint().map(|(v, _)| v))
            .unwrap_or_default();
        let reserve1: U256 = reserves_tokens
            .get(1)
            .and_then(|t| t.as_uint().map(|(v, _)| v))
            .unwrap_or_default();

        let reserve_in = if token_in_is_token0 {
            reserve0
        } else {
            reserve1
        };
        let reserve_out = if token_in_is_token0 {
            reserve1
        } else {
            reserve0
        };

        // 3. Calculate expected output via getAmountOut
        let amount_out = {
            let mut data = Self::function_selector(AMM_GET_AMOUNT_OUT_SIG).to_vec();
            data.extend_from_slice(&encode(&[
                Token::Uint(U256::from(amount_in.0), 256),
                Token::Uint(reserve_in, 256),
                Token::Uint(reserve_out, 256),
            ]));
            let result = self
                .provider
                .call(call_request(pair, data.clone()))
                .block(BlockId::latest())
                .await
                .map_err(|e| {
                    MultichainError::Internal(format!("getAmountOut() call failed: {e}"))
                })?;
            let tokens = decode(&[ParamType::Uint(256)], &result).map_err(|e| {
                MultichainError::Internal(format!("getAmountOut() decode failed: {e}"))
            })?;
            let out: U256 = tokens
                .first()
                .and_then(|t| t.as_uint().map(|(v, _)| v))
                .unwrap_or_default();
            Amount(out.to::<u128>())
        };

        if amount_out.0 == 0 {
            return Err(MultichainError::Validation(
                "AMM swap: zero output".to_string(),
            ));
        }

        // 4. Transfer input token to the pair contract
        {
            let mut transfer_data = Self::function_selector(ERC20_TRANSFER_SIG).to_vec();
            transfer_data.extend_from_slice(&encode(&[
                Token::Address(pair),
                Token::Uint(U256::from(amount_in.0), 256),
            ]));
            self.send_transaction(token_in_addr, transfer_data, U256::ZERO)
                .await?;
        }

        // 5. Call swap on the pair contract
        let (amount0_out, amount1_out) = if token_in_is_token0 {
            (U256::ZERO, U256::from(amount_out.0))
        } else {
            (U256::from(amount_out.0), U256::ZERO)
        };

        let mut swap_data = Self::function_selector(AMM_SWAP_SIG).to_vec();
        swap_data.extend_from_slice(&encode(&[
            Token::Uint(amount0_out, 256),
            Token::Uint(amount1_out, 256),
            Token::Address(recipient_eth),
        ]));

        let tx_hash = self.send_transaction(pair, swap_data, U256::ZERO).await?;

        Ok((tx_hash, amount_out))
    }

    /// Execute a multi-hop on-chain AMM swap through a ZIONDexRouter contract.
    ///
    /// This uses `swapExactTokensForTokens` which handles token transfer,
    /// approval, and multi-hop routing (up to 3 hops) in a single transaction.
    async fn amm_router_swap(
        &self,
        router_address: &str,
        path: &[Asset],
        amount_in: Amount,
        amount_out_min: Amount,
        recipient: &Address,
        deadline: u64,
    ) -> MultichainResult<(Hash, Amount)> {
        if path.len() < 2 {
            return Err(MultichainError::Validation(
                "amm_router_swap: path must have at least 2 tokens".to_string(),
            ));
        }
        if path.len() > 3 {
            return Err(MultichainError::Validation(
                "amm_router_swap: path must have at most 3 tokens".to_string(),
            ));
        }

        let router = EthAddress::from_str(router_address)
            .map_err(|e| MultichainError::Validation(format!("invalid router address: {e}")))?;

        // Build the token address path.
        let mut path_addrs: Vec<Token> = Vec::with_capacity(path.len());
        for asset in path {
            let addr_str = asset.id.contract.as_deref().ok_or_else(|| {
                MultichainError::Validation(format!(
                    "amm_router_swap: token {} has no contract address",
                    asset.id
                ))
            })?;
            let addr = EthAddress::from_str(addr_str)
                .map_err(|e| MultichainError::Validation(format!("invalid token address: {e}")))?;
            path_addrs.push(Token::Address(addr));
        }

        let recipient_eth = if recipient.encoded.is_empty() {
            self.wallet.as_ref().map(|w| w.address()).ok_or_else(|| {
                MultichainError::Unsupported(
                    "amm_router_swap: no wallet configured for custodial recipient".to_string(),
                )
            })?
        } else {
            self.to_eth_address(recipient)?
        };

        let ts = if deadline == 0 {
            chrono::Utc::now().timestamp() as u64 + 600
        } else {
            deadline
        };

        // 1. Approve the router to spend the input token.
        let token_in_addr = match path[0].id.contract.as_deref() {
            Some(addr) => EthAddress::from_str(addr).map_err(|e| {
                MultichainError::Validation(format!("invalid token_in contract: {e}"))
            })?,
            None => {
                return Err(MultichainError::Validation(
                    "amm_router_swap: input token has no contract address".to_string(),
                ))
            }
        };

        let mut approve_data = Self::function_selector(ERC20_APPROVE_SIG).to_vec();
        approve_data.extend_from_slice(&encode(&[
            Token::Address(router),
            Token::Uint(U256::from(amount_in.0), 256),
        ]));
        self.send_transaction(token_in_addr, approve_data, U256::ZERO)
            .await?;

        // 2. Call swapExactTokensForTokens on the router.
        let mut swap_data = Self::function_selector(AMM_ROUTER_SWAP_SIG).to_vec();
        swap_data.extend_from_slice(&encode(&[
            Token::Uint(U256::from(amount_in.0), 256),
            Token::Uint(U256::from(amount_out_min.0), 256),
            Token::Array(path_addrs),
            Token::Address(recipient_eth),
            Token::Uint(U256::from(ts), 256),
        ]));

        let tx_hash = self.send_transaction(router, swap_data, U256::ZERO).await?;

        // 3. Query getAmountsOut to determine the actual output amount.
        let mut query_path: Vec<Token> = Vec::with_capacity(path.len());
        for asset in path {
            let addr_str = asset.id.contract.as_deref().ok_or_else(|| {
                MultichainError::Validation(format!(
                    "amm_router_swap: token {} has no contract address",
                    asset.id
                ))
            })?;
            let addr = EthAddress::from_str(addr_str)
                .map_err(|e| MultichainError::Validation(format!("invalid token address: {e}")))?;
            query_path.push(Token::Address(addr));
        }

        let mut amounts_data = Self::function_selector(AMM_ROUTER_GET_AMOUNTS_OUT_SIG).to_vec();
        amounts_data.extend_from_slice(&encode(&[
            Token::Uint(U256::from(amount_in.0), 256),
            Token::Array(query_path),
        ]));

        let amounts_result = self
            .provider
            .call(call_request(router, amounts_data.clone()))
            .block(BlockId::latest())
            .await
            .map_err(|e| MultichainError::Internal(format!("getAmountsOut() call failed: {e}")))?;

        let amounts_tokens = decode(
            &[ParamType::Array(Box::new(ParamType::Uint(256)))],
            &amounts_result,
        )
        .map_err(|e| MultichainError::Internal(format!("getAmountsOut() decode failed: {e}")))?;

        let amount_out = amounts_tokens
            .into_iter()
            .next()
            .and_then(|t| t.as_array().map(<[DynSolValue]>::to_vec))
            .and_then(|arr| arr.into_iter().last())
            .and_then(|t| t.as_uint().map(|(v, _)| v))
            .map(|u| Amount(u.to::<u128>()))
            .unwrap_or(Amount::ZERO);

        Ok((tx_hash, amount_out))
    }

    /// Quote a swap through Uniswap V3 QuoterV2.
    ///
    /// Calls `quoteExactInputSingle` with the new struct-encoded signature
    /// (QuoterV2). Falls back to the legacy flat-args signature (QuoterV1).
    async fn v3_quote(
        &self,
        quoter_address: &str,
        token_in: &Asset,
        token_out: &Asset,
        amount_in: Amount,
        fee: u32,
    ) -> MultichainResult<Amount> {
        let quoter = EthAddress::from_str(quoter_address)
            .map_err(|e| MultichainError::Validation(format!("invalid quoter address: {e}")))?;

        let token_in_addr = match token_in.id.contract.as_deref() {
            Some(addr) => EthAddress::from_str(addr).map_err(|e| {
                MultichainError::Validation(format!("invalid token_in contract: {e}"))
            })?,
            None => {
                return Err(MultichainError::Validation(format!(
                    "v3_quote: token_in {} has no contract address",
                    token_in.id
                )))
            }
        };

        let token_out_addr = match token_out.id.contract.as_deref() {
            Some(addr) => EthAddress::from_str(addr).map_err(|e| {
                MultichainError::Validation(format!("invalid token_out contract: {e}"))
            })?,
            None => {
                return Err(MultichainError::Validation(format!(
                    "v3_quote: token_out {} has no contract address",
                    token_out.id
                )))
            }
        };

        // Try QuoterV2 struct-encoded signature first.
        let params = Token::Tuple(vec![
            Token::Address(token_in_addr),
            Token::Address(token_out_addr),
            Token::Uint(U256::from(amount_in.0), 256),
            Token::Uint(U256::from(fee), 256),
            Token::Uint(U256::ZERO, 256), // sqrtPriceLimitX96 = 0 (no limit)
        ]);

        let mut data = Self::function_selector(V3_QUOTE_EXACT_INPUT_SINGLE_SIG).to_vec();
        data.extend_from_slice(&encode(&[params]));

        let result = self
            .provider
            .call(call_request(quoter, data.clone()))
            .block(BlockId::latest())
            .await;

        let bytes = match result {
            Ok(b) => b,
            Err(_) => {
                // Fallback: QuoterV1 flat-args signature.
                let mut legacy_data =
                    Self::function_selector(V3_QUOTE_EXACT_INPUT_SINGLE_LEGACY_SIG).to_vec();
                legacy_data.extend_from_slice(&encode(&[
                    Token::Address(token_in_addr),
                    Token::Address(token_out_addr),
                    Token::Uint(U256::from(amount_in.0), 256),
                    Token::Uint(U256::from(fee), 256),
                    Token::Uint(U256::ZERO, 256),
                ]));
                self.provider
                    .call(call_request(quoter, legacy_data))
                    .block(BlockId::latest())
                    .await
                    .map_err(|e| {
                        MultichainError::Internal(format!(
                            "v3_quote: both quoter signatures failed: {e}"
                        ))
                    })?
            }
        };

        // QuoterV2 returns (uint256 amount_out, uint160 sqrtPriceX96_after, uint32 initializedTicksCrossed, uint256 gasEstimate).
        // QuoterV1 returns (uint256 amount_out, uint160 sqrtPriceX96_after, uint32 initializedTicksCrossed, uint256 gasEstimate).
        // In both cases the first return value is the output amount.
        let tokens = decode(
            &[
                ParamType::Uint(256),
                ParamType::Uint(160),
                ParamType::Uint(32),
                ParamType::Uint(256),
            ],
            &bytes,
        )
        .or_else(|_| decode(&[ParamType::Uint(256)], &bytes))
        .map_err(|e| MultichainError::Internal(format!("v3_quote: decode failed: {e}")))?;

        let amount_out = tokens
            .first()
            .and_then(|t| t.as_uint().map(|(v, _)| v))
            .map(|u| Amount(u.to::<u128>()))
            .unwrap_or(Amount::ZERO);

        Ok(amount_out)
    }

    /// Execute a swap through Uniswap V3 SwapRouter02 `exactInputSingle`.
    ///
    /// 1. Approve the router to spend `amount_in` of `token_in`.
    /// 2. Call `exactInputSingle` with the given fee tier.
    /// 3. Return the tx hash and quoted output amount.
    async fn v3_swap(
        &self,
        router_address: &str,
        token_in: &Asset,
        token_out: &Asset,
        amount_in: Amount,
        amount_out_min: Amount,
        recipient: &Address,
        fee: u32,
        deadline: u64,
    ) -> MultichainResult<(Hash, Amount)> {
        let router = EthAddress::from_str(router_address)
            .map_err(|e| MultichainError::Validation(format!("invalid V3 router address: {e}")))?;

        let token_in_addr = match token_in.id.contract.as_deref() {
            Some(addr) => EthAddress::from_str(addr).map_err(|e| {
                MultichainError::Validation(format!("invalid token_in contract: {e}"))
            })?,
            None => {
                return Err(MultichainError::Validation(format!(
                    "v3_swap: token_in {} has no contract address",
                    token_in.id
                )))
            }
        };

        let token_out_addr = match token_out.id.contract.as_deref() {
            Some(addr) => EthAddress::from_str(addr).map_err(|e| {
                MultichainError::Validation(format!("invalid token_out contract: {e}"))
            })?,
            None => {
                return Err(MultichainError::Validation(format!(
                    "v3_swap: token_out {} has no contract address",
                    token_out.id
                )))
            }
        };

        let recipient_eth = if recipient.encoded.is_empty() {
            self.wallet.as_ref().map(|w| w.address()).ok_or_else(|| {
                MultichainError::Unsupported(
                    "v3_swap: no wallet configured for custodial recipient".to_string(),
                )
            })?
        } else {
            self.to_eth_address(recipient)?
        };

        let ts = if deadline == 0 {
            chrono::Utc::now().timestamp() as u64 + 600
        } else {
            deadline
        };

        // 1. Approve the router to spend the input token.
        let mut approve_data = Self::function_selector(ERC20_APPROVE_SIG).to_vec();
        approve_data.extend_from_slice(&encode(&[
            Token::Address(router),
            Token::Uint(U256::from(amount_in.0), 256),
        ]));
        self.send_transaction(token_in_addr, approve_data, U256::ZERO)
            .await?;

        // 2. Call exactInputSingle on the router.
        let params = Token::Tuple(vec![
            Token::Address(token_in_addr),
            Token::Address(token_out_addr),
            Token::Uint(U256::from(fee), 256),
            Token::Address(recipient_eth),
            Token::Uint(U256::from(ts), 256),
            Token::Uint(U256::from(amount_in.0), 256),
            Token::Uint(U256::from(amount_out_min.0), 256),
            Token::Uint(U256::ZERO, 256), // sqrtPriceLimitX96 = 0 (no limit)
        ]);

        let mut swap_data = Self::function_selector(V3_EXACT_INPUT_SINGLE_SIG).to_vec();
        swap_data.extend_from_slice(&encode(&[params]));

        let tx_hash = self.send_transaction(router, swap_data, U256::ZERO).await?;

        // 3. Quote the output amount using the quoter (best-effort).
        let amount_out = if let Some(contracts) = &self.contracts {
            if let Some(v3) = contracts.v3_dex.get("uniswap") {
                self.v3_quote(&v3.quoter, token_in, token_out, amount_in, fee)
                    .await
                    .unwrap_or(amount_out_min)
            } else {
                amount_out_min
            }
        } else {
            amount_out_min
        };

        Ok((tx_hash, amount_out))
    }

    /// Add liquidity to an on-chain AMM pair via a ZIONDexRouter contract.
    async fn amm_add_liquidity(
        &self,
        router_address: &str,
        token_a: &Asset,
        token_b: &Asset,
        amount_a_desired: Amount,
        amount_b_desired: Amount,
        amount_a_min: Amount,
        amount_b_min: Amount,
        recipient: &Address,
        deadline: u64,
    ) -> MultichainResult<(Hash, Amount, Amount, Amount)> {
        let router = EthAddress::from_str(router_address)
            .map_err(|e| MultichainError::Validation(format!("invalid router address: {e}")))?;

        let token_a_addr =
            EthAddress::from_str(token_a.id.contract.as_deref().ok_or_else(|| {
                MultichainError::Validation("token_a has no contract address".to_string())
            })?)
            .map_err(|e| MultichainError::Validation(format!("invalid token_a address: {e}")))?;

        let token_b_addr =
            EthAddress::from_str(token_b.id.contract.as_deref().ok_or_else(|| {
                MultichainError::Validation("token_b has no contract address".to_string())
            })?)
            .map_err(|e| MultichainError::Validation(format!("invalid token_b address: {e}")))?;

        let recipient_eth = if recipient.encoded.is_empty() {
            self.wallet.as_ref().map(|w| w.address()).ok_or_else(|| {
                MultichainError::Unsupported("amm_add_liquidity: no wallet configured".to_string())
            })?
        } else {
            self.to_eth_address(recipient)?
        };

        let ts = if deadline == 0 {
            chrono::Utc::now().timestamp() as u64 + 600
        } else {
            deadline
        };

        // 1. Approve the router for both tokens.
        for (token_addr, amount) in [
            (token_a_addr, amount_a_desired),
            (token_b_addr, amount_b_desired),
        ] {
            let mut approve_data = Self::function_selector(ERC20_APPROVE_SIG).to_vec();
            approve_data.extend_from_slice(&encode(&[
                Token::Address(router),
                Token::Uint(U256::from(amount.0), 256),
            ]));
            self.send_transaction(token_addr, approve_data, U256::ZERO)
                .await?;
        }

        // 2. Call addLiquidity on the router.
        let mut liq_data = Self::function_selector(AMM_ROUTER_ADD_LIQ_SIG).to_vec();
        liq_data.extend_from_slice(&encode(&[
            Token::Address(token_a_addr),
            Token::Address(token_b_addr),
            Token::Uint(U256::from(amount_a_desired.0), 256),
            Token::Uint(U256::from(amount_b_desired.0), 256),
            Token::Uint(U256::from(amount_a_min.0), 256),
            Token::Uint(U256::from(amount_b_min.0), 256),
            Token::Address(recipient_eth),
            Token::Uint(U256::from(ts), 256),
        ]));

        let tx_hash = self.send_transaction(router, liq_data, U256::ZERO).await?;

        // Return estimated amounts (actual amounts come from event logs;
        // for now return the desired amounts as upper bounds).
        Ok((tx_hash, amount_a_desired, amount_b_desired, Amount::ZERO))
    }

    /// Remove liquidity from an on-chain AMM pair via a ZIONDexRouter contract.
    async fn amm_remove_liquidity(
        &self,
        router_address: &str,
        token_a: &Asset,
        token_b: &Asset,
        liquidity: Amount,
        amount_a_min: Amount,
        amount_b_min: Amount,
        recipient: &Address,
        deadline: u64,
    ) -> MultichainResult<(Hash, Amount, Amount)> {
        let router = EthAddress::from_str(router_address)
            .map_err(|e| MultichainError::Validation(format!("invalid router address: {e}")))?;

        let token_a_addr =
            EthAddress::from_str(token_a.id.contract.as_deref().ok_or_else(|| {
                MultichainError::Validation("token_a has no contract address".to_string())
            })?)
            .map_err(|e| MultichainError::Validation(format!("invalid token_a address: {e}")))?;

        let token_b_addr =
            EthAddress::from_str(token_b.id.contract.as_deref().ok_or_else(|| {
                MultichainError::Validation("token_b has no contract address".to_string())
            })?)
            .map_err(|e| MultichainError::Validation(format!("invalid token_b address: {e}")))?;

        let recipient_eth = if recipient.encoded.is_empty() {
            self.wallet.as_ref().map(|w| w.address()).ok_or_else(|| {
                MultichainError::Unsupported(
                    "amm_remove_liquidity: no wallet configured".to_string(),
                )
            })?
        } else {
            self.to_eth_address(recipient)?
        };

        let ts = if deadline == 0 {
            chrono::Utc::now().timestamp() as u64 + 600
        } else {
            deadline
        };

        // Get the pair address to approve LP token spending.
        // We need to find the pair contract address first.
        // The Router's removeLiquidity uses transferFrom, so we approve the router
        // for the LP token (which is the pair contract itself).
        // We can get the pair address from the factory via the router.
        // For simplicity, approve the router for max LP tokens.
        // The pair address = factory.pairFor(tokenA, tokenB).
        // We'll approve the pair contract for the router.
        // Actually, the router calls _safeTransferFrom(pair, msg.sender, router, liquidity)
        // so we need to approve the router on the pair (LP) contract.

        // First, get pair address from factory.
        // The router has `factory()` but we can also call factory.pairFor directly.
        // For now, we'll try calling the factory through the router's factory() method.
        // Since we don't have the factory address easily, we'll use the router's
        // removeLiquidity which handles the transferFrom internally.
        // The caller must have approved the router for LP tokens.

        // We need to find the pair address to approve it.
        // Let's call the factory's pairFor through the router.
        // Actually, the ZIONDexRouter has a public `factory` immutable field.
        // We can read it via factory().
        let factory_data = Self::function_selector("factory()").to_vec();
        let factory_result = self
            .provider
            .call(call_request(router, factory_data))
            .block(BlockId::latest())
            .await
            .map_err(|e| MultichainError::Internal(format!("factory() call failed: {e}")))?;

        let factory_addr = decode(&[ParamType::Address], &factory_result)
            .map_err(|e| MultichainError::Internal(format!("factory() decode failed: {e}")))?
            .into_iter()
            .next()
            .and_then(|t| t.as_address())
            .ok_or_else(|| {
                MultichainError::Internal("factory() returned no address".to_string())
            })?;

        // Get pair address.
        let mut pair_for_data = Self::function_selector(AMM_FACTORY_PAIR_FOR_SIG).to_vec();
        pair_for_data.extend_from_slice(&encode(&[
            Token::Address(token_a_addr),
            Token::Address(token_b_addr),
        ]));
        let pair_result = self
            .provider
            .call(call_request(factory_addr, pair_for_data))
            .block(BlockId::latest())
            .await
            .map_err(|e| MultichainError::Internal(format!("pairFor() call failed: {e}")))?;

        let pair_addr = decode(&[ParamType::Address], &pair_result)
            .map_err(|e| MultichainError::Internal(format!("pairFor() decode failed: {e}")))?
            .into_iter()
            .next()
            .and_then(|t| t.as_address())
            .ok_or_else(|| {
                MultichainError::Internal("pairFor() returned no address".to_string())
            })?;

        if pair_addr == EthAddress::ZERO {
            return Err(MultichainError::Validation(
                "amm_remove_liquidity: pair does not exist for this token pair".to_string(),
            ));
        }

        // Approve the router to spend LP tokens.
        let mut approve_data = Self::function_selector(ERC20_APPROVE_SIG).to_vec();
        approve_data.extend_from_slice(&encode(&[
            Token::Address(router),
            Token::Uint(U256::from(liquidity.0), 256),
        ]));
        self.send_transaction(pair_addr, approve_data, U256::ZERO)
            .await?;

        // Call removeLiquidity on the router.
        let mut remove_data = Self::function_selector(AMM_ROUTER_REMOVE_LIQ_SIG).to_vec();
        remove_data.extend_from_slice(&encode(&[
            Token::Address(token_a_addr),
            Token::Address(token_b_addr),
            Token::Uint(U256::from(liquidity.0), 256),
            Token::Uint(U256::from(amount_a_min.0), 256),
            Token::Uint(U256::from(amount_b_min.0), 256),
            Token::Address(recipient_eth),
            Token::Uint(U256::from(ts), 256),
        ]));

        let tx_hash = self
            .send_transaction(router, remove_data, U256::ZERO)
            .await?;

        // Return estimated minimums as actual amounts (real amounts come from events).
        Ok((tx_hash, amount_a_min, amount_b_min))
    }

    /// Get the pair address for two tokens from a ZIONDexFactory contract.
    async fn amm_get_pair(
        &self,
        factory_address: &str,
        token_a: &Asset,
        token_b: &Asset,
    ) -> MultichainResult<Option<String>> {
        let factory = EthAddress::from_str(factory_address)
            .map_err(|e| MultichainError::Validation(format!("invalid factory address: {e}")))?;

        let token_a_addr =
            EthAddress::from_str(token_a.id.contract.as_deref().ok_or_else(|| {
                MultichainError::Validation("token_a has no contract address".to_string())
            })?)
            .map_err(|e| MultichainError::Validation(format!("invalid token_a address: {e}")))?;

        let token_b_addr =
            EthAddress::from_str(token_b.id.contract.as_deref().ok_or_else(|| {
                MultichainError::Validation("token_b has no contract address".to_string())
            })?)
            .map_err(|e| MultichainError::Validation(format!("invalid token_b address: {e}")))?;

        let mut data = Self::function_selector(AMM_FACTORY_PAIR_FOR_SIG).to_vec();
        data.extend_from_slice(&encode(&[
            Token::Address(token_a_addr),
            Token::Address(token_b_addr),
        ]));

        let result = self
            .provider
            .call(call_request(factory, data))
            .block(BlockId::latest())
            .await
            .map_err(|e| MultichainError::Internal(format!("pairFor() call failed: {e}")))?;

        let pair_addr = decode(&[ParamType::Address], &result)
            .map_err(|e| MultichainError::Internal(format!("pairFor() decode failed: {e}")))?
            .into_iter()
            .next()
            .and_then(|t| t.as_address())
            .ok_or_else(|| {
                MultichainError::Internal("pairFor() returned no address".to_string())
            })?;

        if pair_addr == EthAddress::ZERO {
            Ok(None)
        } else {
            Ok(Some(format!("{:?}", pair_addr)))
        }
    }

    async fn balance(&self, address: &Address) -> MultichainResult<Amount> {
        let eth_addr = self.to_eth_address(address)?;
        let wei = self
            .provider
            .get_balance(eth_addr)
            .await
            .map_err(|e| MultichainError::Internal(e.to_string()))?;
        // EVM balances are U256; ZION Amount is u128. Mainnet ETH/ERC-20 totals
        // never exceed u128 in practice, so this cast is safe for Mainnet Alpha.
        Ok(Amount::new(wei.to::<u128>()))
    }

    async fn token_balance(&self, asset: &Asset, address: &Address) -> MultichainResult<Amount> {
        // Native asset (no contract) → fall back to ETH balance.
        let contract_str = match asset.id.contract.as_ref() {
            Some(c) => c.as_str(),
            None => return self.balance(address).await,
        };
        let token: EthAddress = contract_str
            .parse()
            .map_err(|e| MultichainError::Validation(format!("invalid token contract: {e}")))?;
        let owner_eth = self.to_eth_address(address)?;

        let mut call = Self::function_selector(ERC20_BALANCE_OF_SIG).to_vec();
        let args = encode(&[Token::Address(owner_eth)]);
        call.extend_from_slice(&args);

        let bytes = self
            .provider
            .call(call_request(token, call))
            .block(BlockId::latest())
            .await
            .map_err(|e| MultichainError::Internal(format!("ERC20 balanceOf failed: {e}")))?;
        let tokens = decode(&[ParamType::Uint(256)], &bytes)
            .map_err(|e| MultichainError::Internal(format!("decode ERC20 balance: {e}")))?;
        let raw = token_uint_at(&tokens, 0).unwrap_or_default();
        Ok(Amount::new(raw.to::<u128>()))
    }
}
