//! On-chain verification of a user's HTLC source lock (money path): the EVM
//! `getLock` read and the ZION L1 UTXO/script match, against mock nodes.

// Pomocné typy mock uzlu, jen v testu.
#![allow(clippy::type_complexity)]

mod support;

use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use zion_core::v31_wallet::htlc_output_script;
use zion_l1_types::{Amount, Asset, ChainId, Hash};
use zion_multichain::chain::adapter::SourceLockExpectation;
use zion_multichain::chain::adapters::{EvmAdapter, ZionL1Adapter};
use zion_multichain::chain::ChainAdapter;
use zion_multichain::contracts::ZionContracts;
use zion_multichain::types::{Transfer, TransferDirection, TransferEndpoint};
use zion_multichain::wallet::Keyring;

// ── EVM ────────────────────────────────────────────────────────────────────

const RELAY_KEY: &str = "ac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";
const HASHLOCK: [u8; 32] = [0x5a; 32];
const ONE_ETH: u128 = 1_000_000_000_000_000_000;
const MIN_EXPIRY: u64 = 2_000_000_000;

#[derive(Clone)]
struct Lock {
    recipient: [u8; 20],
    token: [u8; 20],
    amount: u128,
    hashlock: [u8; 32],
    timelock: u64,
    claimed: bool,
    refunded: bool,
}

fn word(bytes: &[u8]) -> String {
    format!("{:0>64}", hex::encode(bytes))
}

fn number(n: u128) -> String {
    word(&n.to_be_bytes())
}

/// ABI return data of `getLock(bytes32)`: one struct holding two strings.
fn encode_lock(lock: &Lock) -> String {
    let words = [
        number(0x20),
        word(&[0x11; 20]), // initiator
        word(&lock.recipient),
        word(&lock.token),
        number(lock.amount),
        hex::encode(lock.hashlock),
        number(lock.timelock.into()),
        number(lock.claimed.into()),
        number(lock.refunded.into()),
        number(10 * 32),
        number(12 * 32),
        number(0),
        number(0),
        number(0),
        number(0),
    ];
    format!("0x{}", words.concat())
}

fn evm_adapter(url: &str) -> EvmAdapter {
    let key = hex::decode(RELAY_KEY).unwrap();
    EvmAdapter::new(
        "base",
        ChainId::Base,
        url,
        Some(alloy_signer_local::PrivateKeySigner::from_slice(&key).unwrap()),
        Some(ZionContracts::base_mainnet()),
    )
    .unwrap()
}

fn evm_operator() -> [u8; 20] {
    let operator = evm_adapter("http://127.0.0.1:1").htlc_operator().unwrap();
    hex::decode(&operator.address.encoded[2..])
        .unwrap()
        .try_into()
        .unwrap()
}

fn good_lock() -> Lock {
    Lock {
        recipient: evm_operator(),
        token: [0; 20],
        amount: ONE_ETH,
        hashlock: HASHLOCK,
        timelock: MIN_EXPIRY,
        claimed: false,
        refunded: false,
    }
}

fn evm_expectation() -> SourceLockExpectation {
    SourceLockExpectation {
        hashlock: Hash::new(HASHLOCK),
        asset: Asset::native(ChainId::Base, "ETH", 18, "Ether"),
        min_amount: Amount::new(ONE_ETH),
        min_expires_at: MIN_EXPIRY,
        min_confirmations: 30,
        refund_pubkey: None,
        lock_tx_id: None,
        expires_at: None,
    }
}

/// Node at height 100 answering `old` for the historic read and `now` for latest.
async fn verify_evm(
    old: Option<Lock>,
    now: Lock,
    expected: SourceLockExpectation,
) -> (bool, Vec<Value>) {
    let empty = Lock {
        recipient: [0; 20],
        token: [0; 20],
        amount: 0,
        hashlock: [0; 32],
        timelock: 0,
        claimed: false,
        refunded: false,
    };
    let old = encode_lock(old.as_ref().unwrap_or(&empty));
    let now = encode_lock(&now);
    let rpc = support::spawn_rpc(move |method, params| match method {
        "eth_blockNumber" => json!("0x64"),
        "eth_call" if params[1] == json!("latest") => json!(now),
        "eth_call" => json!(old),
        _ => Value::Null,
    })
    .await;
    let ok = evm_adapter(rpc.url())
        .verify_source_lock(&expected)
        .await
        .is_ok();
    (ok, rpc.recorded())
}

#[tokio::test]
async fn evm_accepts_a_matching_confirmed_lock() {
    let (ok, calls) = verify_evm(Some(good_lock()), good_lock(), evm_expectation()).await;
    assert!(ok);
    let blocks: Vec<&Value> = calls
        .iter()
        .filter(|c| c["method"] == "eth_call")
        .map(|c| &c["params"][1])
        .collect();
    // 30 confirmations at height 100 = the state of block 71, then now.
    assert_eq!(blocks, [&json!("0x47"), &json!("latest")]);
}

#[tokio::test]
async fn evm_rejects_every_mismatch() {
    let cases: Vec<(&str, Box<dyn Fn(&mut Lock)>)> = vec![
        ("recipient", Box::new(|l| l.recipient = [0x22; 20])),
        ("open recipient", Box::new(|l| l.recipient = [0; 20])),
        ("token", Box::new(|l| l.token = [0x33; 20])),
        ("amount", Box::new(|l| l.amount = ONE_ETH - 1)),
        ("hashlock", Box::new(|l| l.hashlock = [0x44; 32])),
        ("timelock", Box::new(|l| l.timelock = MIN_EXPIRY - 1)),
        ("claimed", Box::new(|l| l.claimed = true)),
        ("refunded", Box::new(|l| l.refunded = true)),
        ("missing", Box::new(|l| l.timelock = 0)),
    ];
    for (name, change) in cases {
        let mut lock = good_lock();
        change(&mut lock);
        let (ok, _) = verify_evm(Some(lock.clone()), lock, evm_expectation()).await;
        assert!(!ok, "{name} must be rejected");
    }
}

#[tokio::test]
async fn evm_rejects_a_lock_that_is_too_young_or_since_settled() {
    let (ok, _) = verify_evm(None, good_lock(), evm_expectation()).await;
    assert!(!ok, "not there 30 blocks ago");

    let mut claimed = good_lock();
    claimed.claimed = true;
    let (ok, _) = verify_evm(Some(good_lock()), claimed, evm_expectation()).await;
    assert!(!ok, "claimed since");
}

// ── ZION L1 ────────────────────────────────────────────────────────────────

const USER_PK: [u8; 32] = [9; 32];
const LOCK_TX: [u8; 32] = [0xcd; 32];
const FLOWERS: u64 = 5_000_000;
const TIP: u64 = 100;

/// Line-delimited JSON-RPC node serving `utxos`; records submitted requests.
async fn zion_node(utxos: Vec<Value>) -> (String, Arc<Mutex<Vec<Value>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = listener.local_addr().unwrap().to_string();
    let submitted = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&submitted);
    tokio::spawn(async move {
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                break;
            };
            let mut reader = BufReader::new(socket);
            let mut line = String::new();
            if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                continue;
            }
            let request: Value = serde_json::from_str(&line).unwrap();
            let result = match request["method"].as_str().unwrap() {
                "getUtxos" => json!({ "utxos": utxos }),
                "getChainInfo" => json!({ "chain_height": TIP }),
                "submitUtxoTransaction" => {
                    log.lock().unwrap().push(request["params"].clone());
                    json!({ "accepted": true, "tx_id": "ef".repeat(32) })
                }
                _ => Value::Null,
            };
            let reply = format!("{}\n", json!({ "result": result }));
            let _ = reader.get_mut().write_all(reply.as_bytes()).await;
        }
    });
    (url, submitted)
}

fn zion_adapter(url: &str) -> ZionL1Adapter {
    let keyring = Keyring::from_mnemonic(
        "abandon abandon abandon abandon abandon abandon abandon abandon \
         abandon abandon abandon about",
    )
    .unwrap();
    ZionL1Adapter::new(url, keyring)
}

fn zion_operator_pk() -> [u8; 32] {
    zion_adapter("127.0.0.1:1")
        .htlc_operator()
        .unwrap()
        .pubkey
        .unwrap()
}

fn utxo(index: u32, amount: u64, height: u64, script: &[u8]) -> Value {
    json!({
        "tx_hash": hex::encode(LOCK_TX),
        "output_index": index,
        "amount": amount,
        "block_height": height,
        "is_coinbase": false,
        "script_hex": hex::encode(script),
    })
}

fn good_script() -> Vec<u8> {
    htlc_output_script(&HASHLOCK, MIN_EXPIRY, &zion_operator_pk(), &USER_PK)
}

fn zion_expectation() -> SourceLockExpectation {
    SourceLockExpectation {
        hashlock: Hash::new(HASHLOCK),
        asset: Asset::native(ChainId::ZionL1, "ZION", 6, "ZION"),
        min_amount: Amount::new(FLOWERS.into()),
        min_expires_at: MIN_EXPIRY,
        min_confirmations: 10,
        refund_pubkey: Some(USER_PK),
        lock_tx_id: Some(hex::encode(LOCK_TX)),
        expires_at: Some(MIN_EXPIRY),
    }
}

async fn verify_zion(utxos: Vec<Value>, expected: SourceLockExpectation) -> bool {
    let (url, _) = zion_node(utxos).await;
    zion_adapter(&url)
        .verify_source_lock(&expected)
        .await
        .is_ok()
}

#[tokio::test]
async fn zion_accepts_a_matching_confirmed_lock() {
    // Block 91 at tip 100 is exactly 10 confirmations.
    let utxos = vec![utxo(0, FLOWERS, 91, &good_script())];
    assert!(verify_zion(utxos, zion_expectation()).await);
}

#[tokio::test]
async fn zion_rejects_every_mismatch() {
    let operator = zion_operator_pk();
    let script = |hash: [u8; 32], timeout, claimant: [u8; 32], refund: [u8; 32]| {
        htlc_output_script(&hash, timeout, &claimant, &refund)
    };
    let cases = [
        (
            "claimant is not the operator",
            utxo(
                0,
                FLOWERS,
                50,
                &script(HASHLOCK, MIN_EXPIRY, USER_PK, USER_PK),
            ),
        ),
        (
            "other hashlock",
            utxo(
                0,
                FLOWERS,
                50,
                &script([1; 32], MIN_EXPIRY, operator, USER_PK),
            ),
        ),
        (
            "other timeout than stated",
            utxo(
                0,
                FLOWERS,
                50,
                &script(HASHLOCK, MIN_EXPIRY - 1, operator, USER_PK),
            ),
        ),
        (
            "other refund key",
            utxo(
                0,
                FLOWERS,
                50,
                &script(HASHLOCK, MIN_EXPIRY, operator, [3; 32]),
            ),
        ),
        ("plain payment", utxo(0, FLOWERS, 50, &[])),
        ("amount", utxo(0, FLOWERS - 1, 50, &good_script())),
        ("9 confirmations", utxo(0, FLOWERS, 92, &good_script())),
        ("unconfirmed", utxo(0, FLOWERS, 0, &good_script())),
    ];
    for (name, output) in cases {
        assert!(
            !verify_zion(vec![output], zion_expectation()).await,
            "{name} must be rejected"
        );
    }
    assert!(!verify_zion(Vec::new(), zion_expectation()).await, "spent");
}

#[tokio::test]
async fn zion_rejects_bad_terms() {
    let utxos = || vec![utxo(0, FLOWERS, 50, &good_script())];

    let mut early = zion_expectation();
    early.min_expires_at = MIN_EXPIRY + 1;
    assert!(!verify_zion(utxos(), early).await, "expires too early");

    let mut other_tx = zion_expectation();
    other_tx.lock_tx_id = Some("12".repeat(32));
    assert!(!verify_zion(utxos(), other_tx).await, "other lock tx");

    let mut no_tx = zion_expectation();
    no_tx.lock_tx_id = None;
    assert!(!verify_zion(utxos(), no_tx).await, "no lock tx");

    // A lock whose refund key is the operator's is not the user's money.
    let mut ours = zion_expectation();
    ours.refund_pubkey = Some(zion_operator_pk());
    let script = htlc_output_script(
        &HASHLOCK,
        MIN_EXPIRY,
        &zion_operator_pk(),
        &zion_operator_pk(),
    );
    assert!(
        !verify_zion(vec![utxo(0, FLOWERS, 50, &script)], ours).await,
        "operator refund key"
    );
}

/// The claim must spend the output that was verified, not the first one.
#[tokio::test]
async fn zion_claim_spends_the_verified_htlc_output() {
    let utxos = vec![
        utxo(0, FLOWERS, 50, &[]),
        utxo(1, FLOWERS, 50, &good_script()),
    ];
    let (url, submitted) = zion_node(utxos).await;
    let adapter = zion_adapter(&url);
    adapter
        .verify_source_lock(&zion_expectation())
        .await
        .unwrap();

    let operator = adapter.htlc_operator().unwrap();
    let end = TransferEndpoint {
        address: operator.address,
        asset: zion_expectation().asset,
        amount: Amount::new(FLOWERS.into()),
    };
    let mut claim = Transfer::new(
        format!("htlc-claim-{}", hex::encode(HASHLOCK)),
        TransferDirection::Htlc,
        end.clone(),
        end,
    );
    claim.hashlock = Some(Hash::new(HASHLOCK));
    claim.preimage = Some(Hash::new([7; 32]));
    claim.timelock = Some(MIN_EXPIRY);
    claim.lock_tx_id = Some(hex::encode(LOCK_TX));
    claim.source_pubkey = Some(USER_PK);
    claim.target_pubkey = operator.pubkey;
    adapter.execute_outbound(&claim).await.unwrap();

    let sent = submitted.lock().unwrap();
    assert_eq!(sent[0]["transaction"]["inputs"][0]["index"], json!(1));
}

/// A token the contract path cannot lock must be refused before an order
/// exists, not when the operator tries to broadcast.
#[test]
fn only_lockable_assets_are_offered() {
    let evm = evm_adapter("http://127.0.0.1:1");
    let contracts = ZionContracts::base_mainnet();
    let eth = Asset::native(ChainId::Base, "ETH", 18, "Ether");
    let wzion = Asset::with_contract(ChainId::Base, "wZION", contracts.wzion, 18, "Wrapped ZION");
    let usdc = Asset::with_contract(
        ChainId::Base,
        "USDC",
        contracts.tokens["USDC"].contract.clone(),
        6,
        "USD Coin",
    );
    let other_chain = Asset::native(ChainId::Ethereum, "ETH", 18, "Ether");
    assert!(evm.supports_htlc_asset(&eth));
    assert!(evm.supports_htlc_asset(&wzion));
    assert!(!evm.supports_htlc_asset(&usdc));
    assert!(!evm.supports_htlc_asset(&other_chain));
    assert!(
        !zion_adapter("127.0.0.1:1").supports_htlc_asset(&Asset::with_contract(
            ChainId::ZionL1,
            "USDC",
            "x",
            6,
            "USD Coin",
        ))
    );
}
