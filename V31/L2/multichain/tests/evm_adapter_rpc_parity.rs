//! Parity harness for the EVM chain adapter (`chain/adapters/evm.rs`).
//!
//! The adapter is money-path code (bridge lock/mint, HTLC, AMM, ERC-20) and had
//! no tests, so the `ethers` → `alloy` migration is proven at the wire level:
//! every JSON-RPC request the adapter makes is recorded and compared against a
//! golden file captured **before** the migration.
//!
//! Record mode (writes `tests/golden/evm_adapter_*.json`):
//!
//! ```text
//! PARITY_RECORD=1 cargo test -p zion-multichain --test evm_adapter_rpc_parity
//! ```
//!
//! Compare mode (default, what CI/verify runs) asserts equality and fails on
//! any drift. Intentional drift must be captured by re-recording **and**
//! explained in the commit message; the reviewer sees the golden diff.
//!
//! Note on the write path: the golden contains the exact
//! `eth_sendRawTransaction` bytes. Because secp256k1 signing is deterministic
//! (RFC 6979), a byte-identical payload proves both the transaction fields
//! (nonce/gas/value/data/chain-id) and the signing path are unchanged.

mod support;

use serde_json::{json, Value};

use support::spawn_rpc;
use zion_l1_types::{Address, Amount, Asset, ChainId, Hash};
use zion_multichain::chain::adapters::EvmAdapter;
use zion_multichain::chain::ChainAdapter;
use zion_multichain::contracts::ZionContracts;

const WZION: &str = "0x0c493763d107ab0ABb0aee1Ca3999292d8202bb6";

/// Fixed relay key (Hardhat account #0) so the signed payload is reproducible.
const RELAY_KEY: &str = "ac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";

/// Canned answers for every RPC the adapter can call during these tests.
fn rpc_result(method: &str, _params: &Value) -> Value {
    match method {
        "eth_blockNumber" => json!("0x64"),
        "eth_chainId" => json!("0x2105"),
        "net_version" => json!("8453"),
        "eth_getTransactionCount" => json!("0x7"),
        "eth_gasPrice" => json!("0x3b9aca00"),
        "eth_maxPriorityFeePerGas" => json!("0x3b9aca00"),
        "eth_estimateGas" => json!("0x5208"),
        "eth_getBalance" => json!("0xde0b6b3a7640000"),
        // 32-byte word `0x…01` — decodes as `true` / uint 1 depending on caller.
        "eth_call" => json!("0x0000000000000000000000000000000000000000000000000000000000000001"),
        "eth_getLogs" => json!([]),
        "eth_feeHistory" => json!({
            "oldestBlock": "0x1",
            "baseFeePerGas": ["0x3b9aca00", "0x3b9aca00"],
            "gasUsedRatio": [0.5],
            "reward": [["0x3b9aca00"]],
        }),
        "eth_getTransactionByHash" => json!({
            "hash": format!("0x{}", "ab".repeat(32)),
            "nonce": "0x7",
            "blockHash": format!("0x{}", "cd".repeat(32)),
            "blockNumber": "0x5f",
            "transactionIndex": "0x0",
            "from": format!("0x{}", "11".repeat(20)),
            "to": WZION,
            "value": "0x0",
            "gas": "0x5208",
            "gasPrice": "0x3b9aca00",
            "input": "0x",
            "v": "0x1b",
            "r": format!("0x{}", "01".repeat(32)),
            "s": format!("0x{}", "02".repeat(32)),
            "type": "0x0",
            "chainId": "0x2105",
        }),
        "eth_getTransactionReceipt" => json!({
            "transactionHash": format!("0x{}", "ab".repeat(32)),
            "transactionIndex": "0x0",
            "blockHash": format!("0x{}", "cd".repeat(32)),
            "blockNumber": "0x5f",
            "from": format!("0x{}", "11".repeat(20)),
            "to": WZION,
            "cumulativeGasUsed": "0x5208",
            "gasUsed": "0x5208",
            "effectiveGasPrice": "0x3b9aca00",
            "contractAddress": null,
            "logs": [],
            "logsBloom": format!("0x{}", "00".repeat(256)),
            "status": "0x1",
            "type": "0x0",
        }),
        "eth_sendRawTransaction" => json!(format!("0x{}", "ab".repeat(32))),
        _ => Value::Null,
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Helpers
// ─────────────────────────────────────────────────────────────────────────────

fn base_address(byte: u8) -> Address {
    let bytes = vec![byte; 20];
    Address::new(
        ChainId::Base,
        bytes.clone(),
        format!("0x{}", hex::encode(bytes)),
    )
    .unwrap()
}

fn test_hex_hash() -> Hash {
    Hash::new([0xab; 32])
}

fn adapter(rpc_url: &str, with_wallet: bool) -> EvmAdapter {
    let wallet = with_wallet.then(|| {
        let key = hex::decode(RELAY_KEY).unwrap();
        alloy_signer_local::PrivateKeySigner::from_slice(&key).unwrap()
    });
    EvmAdapter::new(
        "base",
        ChainId::Base,
        rpc_url,
        wallet,
        Some(ZionContracts::for_chain("base").unwrap_or_else(ZionContracts::non_base)),
    )
    .unwrap()
}

/// Polling calls are an implementation detail (ethers watches
/// `eth_getTransactionByHash`, alloy polls receipts); they carry no contract
/// semantics, so they are excluded from the golden while every parameter-bearing
/// request stays in.
fn semantic_calls(calls: Vec<Value>) -> Value {
    const POLLING: [&str; 3] = [
        "eth_getTransactionByHash",
        "eth_getTransactionReceipt",
        "net_version",
    ];
    let kept: Vec<Value> = calls
        .into_iter()
        .filter(|c| {
            let m = c["method"].as_str().unwrap_or("");
            !POLLING.contains(&m)
        })
        .map(|mut c| {
            // Two wire-equivalent client differences, normalized so the golden
            // pins semantics rather than serializer quirks:
            // - `type: 0x00` — ethers emits it, alloy omits it;
            // - `data` vs `input` — both are accepted by every node for
            //   `eth_call` (alloy's TransactionInput serializes as `input`).
            if c["method"] == "eth_call" {
                if let Some(obj) = c["params"][0].as_object_mut() {
                    obj.remove("type");
                    if let Some(input) = obj.remove("input") {
                        obj.insert("data".to_string(), input);
                    }
                }
            }
            c
        })
        .collect();
    json!(kept)
}

/// Compares against `tests/golden/<name>.json`, or writes it when
/// `PARITY_RECORD=1`.
fn assert_golden(name: &str, observed: &Value) {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(format!("{name}.json"));
    let rendered = serde_json::to_string_pretty(observed).unwrap();

    if std::env::var("PARITY_RECORD").as_deref() == Ok("1") {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, format!("{rendered}\n")).unwrap();
        return;
    }

    let expected = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "missing golden {}: {e} (run with PARITY_RECORD=1)",
            path.display()
        )
    });
    let expected: Value = serde_json::from_str(&expected).unwrap();
    assert_eq!(
        observed,
        &expected,
        "RPC drift vs {} — intentional changes must be re-recorded and explained",
        path.display()
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// Tests
// ─────────────────────────────────────────────────────────────────────────────

/// Read paths: height, balance, confirmations, event watching.
#[tokio::test]
async fn read_paths_rpc_parity() {
    let mock = spawn_rpc(rpc_result).await;
    let adapter = adapter(mock.url(), false);

    adapter.current_height().await.unwrap();
    adapter.balance(&base_address(0x22)).await.unwrap();
    adapter.confirmations(&test_hex_hash()).await.unwrap();
    adapter.watch_events().await.unwrap();

    assert_golden("evm_adapter_reads", &semantic_calls(mock.recorded()));
}

/// Write path: a native payment. The golden holds the exact signed raw
/// transaction, so nonce/gas/fee/chain-id and the signer are all pinned.
#[tokio::test]
async fn send_payment_signed_tx_parity() {
    let mock = spawn_rpc(rpc_result).await;
    let adapter = adapter(mock.url(), true);

    let hash = match adapter
        .send_payment(&base_address(0x33), Amount(1_000_000_000_000_000))
        .await
    {
        Ok(h) => h,
        Err(e) => {
            eprintln!(
                "RECORDED: {}",
                serde_json::to_string_pretty(&mock.recorded()).unwrap()
            );
            panic!("send_payment failed: {e}");
        }
    };
    assert_eq!(hash.to_hex(), "ab".repeat(32));

    assert_golden("evm_adapter_send_payment", &semantic_calls(mock.recorded()));
}

/// ABI-bearing read: ERC-20 `balanceOf(address)` encode + decode.
/// Pins the `eth_call` calldata and the decoded value, so an ABI rewrite that
/// changes word layout or argument order fails here.
#[tokio::test]
async fn token_balance_abi_parity() {
    let mock = spawn_rpc(rpc_result).await;
    let adapter = adapter(mock.url(), false);
    let asset = Asset::with_contract(ChainId::Base, "wZION", WZION, 18, "Wrapped ZION");

    let balance = adapter
        .token_balance(&asset, &base_address(0x44))
        .await
        .unwrap();
    assert_eq!(balance, Amount::new(1));

    assert_golden(
        "evm_adapter_token_balance",
        &semantic_calls(mock.recorded()),
    );
}

/// ABI-bearing write: ERC-20 `transfer(address,uint256)`. The golden holds the
/// signed raw transaction, i.e. selector + both arguments in the exact layout.
#[tokio::test]
async fn transfer_token_abi_parity() {
    let mock = spawn_rpc(rpc_result).await;
    let adapter = adapter(mock.url(), true);
    let asset = Asset::with_contract(ChainId::Base, "wZION", WZION, 18, "Wrapped ZION");

    adapter
        .transfer_token(&asset, &base_address(0x33), Amount(1_000_000))
        .await
        .unwrap();

    assert_golden(
        "evm_adapter_transfer_token",
        &semantic_calls(mock.recorded()),
    );
}
