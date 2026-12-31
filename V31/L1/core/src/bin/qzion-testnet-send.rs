//! Dev/testnet helper: send legacy testnet funds to a `zpq1…` address.
//!
//! Reads UTXOs via RPC `getUtxos`, builds a signed transaction with
//! `v31_wallet::build_send_for_network`, and submits it via
//! `submitUtxoTransaction`. Testnet only; no production keys.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;

use serde_json::{json, Value};
use zion_core::pqc::Network;
use zion_core::v31_wallet::{build_send_for_network, SpendableUtxo};

fn rpc_call(node: &str, method: &str, params: Value) -> Result<Value, String> {
    let mut stream = TcpStream::connect(node).map_err(|e| e.to_string())?;
    let req = json!({"jsonrpc":"2.0","method":method,"params":params,"id":1});
    stream
        .write_all((serde_json::to_string(&req).unwrap() + "\n").as_bytes())
        .map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(stream);
    let mut buf = String::new();
    reader.read_line(&mut buf).map_err(|e| e.to_string())?;
    let resp: Value = serde_json::from_str(&buf).map_err(|e| e.to_string())?;
    if let Some(err) = resp.get("error").filter(|e| !e.is_null()) {
        return Err(err.to_string());
    }
    Ok(resp.get("result").cloned().unwrap_or(Value::Null))
}

fn main() {
    let node = std::env::var("ZION_NODE_RPC").unwrap_or_else(|_| "127.0.0.1:18445".into());
    let label = std::env::var("ZION_TESTNET_WALLET_LABEL")
        .unwrap_or_else(|_| "qzion-testnet-wallet".into());
    let to = std::env::var("ZION_TESTNET_TO").expect("set ZION_TESTNET_TO to a zpq1t… address");
    let amount: u64 = std::env::var("ZION_TESTNET_AMOUNT_FLOWERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1_000_000_000);
    let fee: u64 = std::env::var("ZION_TESTNET_FEE_FLOWERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(10_000);

    let (signing_key, verifying_key) = zion_core::crypto::keypair_from_canonical_label(&label);
    let from = zion_core::crypto::derive_address(verifying_key.as_bytes());

    let utxos_json = rpc_call(&node, "getUtxos", json!({"address": from})).expect("getUtxos");
    let mut utxos = Vec::new();
    for u in utxos_json["utxos"].as_array().into_iter().flatten() {
        let tx_hex = u["tx_hash"].as_str().expect("tx_hash");
        let mut tx_hash = [0u8; 32];
        hex::decode_to_slice(tx_hex, &mut tx_hash).expect("tx_hash hex");
        let script = u["script_hex"]
            .as_str()
            .map(|s| hex::decode(s).expect("script hex"))
            .unwrap_or_default();
        utxos.push(SpendableUtxo {
            tx_hash,
            output_index: u["output_index"].as_u64().expect("output_index") as u32,
            amount: u["amount"].as_u64().expect("amount"),
            address: from.clone(),
            script,
            block_height: u["block_height"].as_u64().unwrap_or(0),
            is_coinbase: u["is_coinbase"].as_bool().unwrap_or(false),
        });
    }
    if utxos.is_empty() {
        eprintln!("no UTXOs for {from} ({label})");
        std::process::exit(2);
    }

    let build = build_send_for_network(
        &signing_key,
        &from,
        &to,
        amount,
        fee,
        &utxos,
        Network::Testnet,
    )
    .expect("build_send_for_network");
    let tx_value = serde_json::to_value(&build.transaction).expect("tx json");
    let result = rpc_call(
        &node,
        "submitUtxoTransaction",
        json!({"transaction": tx_value}),
    )
    .expect("submitUtxoTransaction");
    println!(
        "from={from} to={to} amount={amount} fee={fee} change={} tx_id={}",
        build.change_amount,
        result["tx_id"].as_str().unwrap_or("?")
    );
}
