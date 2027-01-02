//! Offline QZION migration transaction builder (admin unlock + legacy→hybrid sweep).
//!
//! Safety:
//!   - Reads key material ONLY from the canonical `V31_PREMINE_V2_KEYS_*.json`
//!     file passed via `--keys`; never prints mnemonic/secret material.
//!   - Builds and signs locally, writes the signed transaction JSON to
//!     `--out` (created mode 0600); does NOT broadcast.
//!   - Verifies that each signing key derives the expected canonical address.
//!
//! Examples:
//!   qzion-ops unlock --keys <canonical.json> --utxos <admin-utxos.json> \
//!     --target <premine_zion1_addr> --ref <tag> --refund <zion1_addr> \
//!     --fee 10000 --out <unlock-tx.json>
//!
//!   qzion-ops sweep --keys <canonical.json> --utxos <premine-utxos.json> \
//!     --from <premine_zion1_addr> --to <zpq1m65_target> --fee 10000 \
//!     --out <sweep-tx.json>

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

use ed25519_dalek::SigningKey;
use serde::Deserialize;
use serde_json::Value;
use zion_core::crypto;
use zion_core::pqc::Network;
use zion_core::pqc::{HybridKeypair, Scheme};
use zion_core::v31_wallet::{
    build_admin_unlock_tx, build_batch_payout, build_hybrid_send_with_memo, build_send_for_network,
    BatchRecipient, SpendableUtxo,
};

#[derive(Deserialize)]
struct KeyFile {
    #[serde(default)]
    premine_wallets: Vec<WalletKey>,
    /// Čte se jen kvůli kontrole tvaru souboru.
    #[allow(dead_code)]
    #[serde(default)]
    canonical_wallets: Vec<WalletKey>,
    admin_keys: Vec<WalletKey>,
}

#[derive(Deserialize)]
struct WalletKey {
    #[serde(default)]
    name: String,
    ed25519_address: String,
    ed25519_secret_key_hex: String,
}

struct LoadedKey {
    address: String,
    signing_key: SigningKey,
}

fn load_key(rec: &WalletKey, role: &str) -> Result<LoadedKey, String> {
    let sk_bytes = hex::decode(rec.ed25519_secret_key_hex.trim())
        .map_err(|e| format!("{role}: bad ed25519_secret_key_hex: {e}"))?;
    let sk_arr: [u8; 32] = sk_bytes
        .try_into()
        .map_err(|_| format!("{role}: ed25519 secret key must be 32 bytes"))?;
    let signing_key = SigningKey::from_bytes(&sk_arr);
    let derived = crypto::derive_address(signing_key.verifying_key().as_bytes());
    if derived != rec.ed25519_address {
        return Err(format!(
            "{role}: secret key derives {derived}, expected {}",
            rec.ed25519_address
        ));
    }
    Ok(LoadedKey {
        address: rec.ed25519_address.clone(),
        signing_key,
    })
}

/// Load a legacy wallet JSON (`address` + `secret_key` / `secret_key_hex`).
fn load_wallet_file(path: &str) -> Result<LoadedKey, String> {
    let raw = fs::read_to_string(path).map_err(|e| format!("cannot read wallet {path}: {e}"))?;
    let w: Value = serde_json::from_str(&raw).map_err(|e| format!("bad wallet JSON: {e}"))?;
    let address = w
        .get("address")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "wallet missing address".to_string())?
        .to_string();
    let sk_hex = w
        .get("secret_key")
        .and_then(|v| v.as_str())
        .or_else(|| w.get("secret_key_hex").and_then(|v| v.as_str()))
        .ok_or_else(|| "wallet missing secret_key".to_string())?;
    let sk_bytes = hex::decode(sk_hex.trim()).map_err(|e| format!("bad secret_key hex: {e}"))?;
    let sk_arr: [u8; 32] = sk_bytes
        .try_into()
        .map_err(|_| "secret_key must be 32 bytes".to_string())?;
    let signing_key = SigningKey::from_bytes(&sk_arr);
    let derived = crypto::derive_address(signing_key.verifying_key().as_bytes());
    if derived != address {
        return Err(format!(
            "wallet secret derives {derived}, expected {address}"
        ));
    }
    Ok(LoadedKey {
        address,
        signing_key,
    })
}

/// Load one legacy key from a canonical key JSON (premine/canonical/admin sets).
fn load_canonical_key(path: &str, address: &str) -> Result<LoadedKey, String> {
    let raw = fs::read_to_string(path).map_err(|e| format!("cannot read keys {path}: {e}"))?;
    let v: Value = serde_json::from_str(&raw).map_err(|e| format!("bad keys JSON: {e}"))?;
    for section in ["premine_wallets", "canonical_wallets", "admin_keys"] {
        if let Some(entries) = v.get(section).and_then(|x| x.as_array()) {
            for rec in entries {
                if rec.get("ed25519_address").and_then(|x| x.as_str()) == Some(address) {
                    let wk: WalletKey = serde_json::from_value(rec.clone())
                        .map_err(|e| format!("bad {section} entry: {e}"))?;
                    return load_key(&wk, &format!("{section}[{}]", wk.name));
                }
            }
        }
    }
    Err(format!("no key for {address} in {path}"))
}

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn req_arg(args: &[String], name: &str) -> Result<String, String> {
    arg(args, name).ok_or_else(|| format!("missing required argument {name}"))
}

fn parse_utxos(path: &str, owner_override: Option<&str>) -> Result<Vec<SpendableUtxo>, String> {
    let raw = fs::read_to_string(path).map_err(|e| format!("cannot read {path}: {e}"))?;
    let v: Value = serde_json::from_str(&raw).map_err(|e| format!("bad utxos JSON: {e}"))?;
    let arr = v
        .get("utxos")
        .and_then(|u| u.as_array())
        .or_else(|| v.as_array())
        .ok_or_else(|| "utxos JSON has no `utxos` array".to_string())?;
    let mut out = Vec::with_capacity(arr.len());
    for u in arr {
        let tx_hash_hex = u
            .get("tx_hash")
            .and_then(|x| x.as_str())
            .ok_or_else(|| "utxo missing tx_hash".to_string())?;
        let tx_hash_vec = hex::decode(tx_hash_hex).map_err(|e| format!("bad tx_hash hex: {e}"))?;
        let tx_hash: [u8; 32] = tx_hash_vec
            .try_into()
            .map_err(|_| "tx_hash must be 32 bytes".to_string())?;
        let output_index =
            u.get("output_index")
                .and_then(|x| x.as_u64())
                .ok_or_else(|| "utxo missing output_index".to_string())? as u32;
        let amount = u
            .get("amount")
            .and_then(|x| x.as_u64())
            .ok_or_else(|| "utxo missing amount".to_string())?;
        let address = owner_override
            .map(|s| s.to_string())
            .or_else(|| {
                u.get("address")
                    .and_then(|x| x.as_str())
                    .map(|s| s.to_string())
            })
            .ok_or_else(|| "utxo missing address".to_string())?;
        let script = match u.get("script_hex").and_then(|x| x.as_str()) {
            Some(s) if !s.is_empty() => {
                hex::decode(s).map_err(|e| format!("bad script_hex: {e}"))?
            }
            _ => Vec::new(),
        };
        let block_height = u.get("block_height").and_then(|x| x.as_u64()).unwrap_or(0);
        let is_coinbase = u
            .get("is_coinbase")
            .and_then(|x| x.as_bool())
            .unwrap_or(false);
        out.push(SpendableUtxo {
            tx_hash,
            output_index,
            amount,
            address,
            script,
            block_height,
            is_coinbase,
        });
    }
    Ok(out)
}

fn write_tx(path: &str, tx: &Value) -> Result<(), String> {
    let body = serde_json::to_vec_pretty(tx).map_err(|e| e.to_string())?;
    let mut f = fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(Path::new(path))
        .map_err(|e| format!("cannot create {path}: {e}"))?;
    use std::io::Write;
    f.write_all(&body).map_err(|e| e.to_string())?;
    Ok(())
}

fn run_unlock(args: &[String]) -> Result<(), String> {
    let keys_path = req_arg(args, "--keys")?;
    let utxos_path = req_arg(args, "--utxos")?;
    let target = req_arg(args, "--target")?;
    let refund = req_arg(args, "--refund")?;
    let fee: u64 = req_arg(args, "--fee")?
        .parse()
        .map_err(|e| format!("bad fee: {e}"))?;
    let reference = arg(args, "--ref");
    let out = req_arg(args, "--out")?;

    let raw = fs::read_to_string(&keys_path).map_err(|e| format!("cannot read keys: {e}"))?;
    let kf: KeyFile = serde_json::from_str(&raw).map_err(|e| format!("bad keys JSON: {e}"))?;
    let mut admin_keys: HashMap<String, LoadedKey> = HashMap::new();
    for rec in &kf.admin_keys {
        let role = format!("admin[{}]", rec.name);
        let lk = load_key(rec, &role)?;
        admin_keys.insert(lk.address.clone(), lk);
    }
    // Require exactly the three canonical admin addresses.
    for a in zion_core::v3_compat::ADMIN_L1_ADDRESSES {
        if !admin_keys.contains_key(a) {
            return Err(format!("canonical admin key missing for {a}"));
        }
    }
    if admin_keys.len() != zion_core::v3_compat::ADMIN_L1_ADDRESSES.len() {
        return Err("admin_keys does not match canonical admin set".to_string());
    }

    let utxos = parse_utxos(&utxos_path, None)?;
    let mut chosen: Vec<(SigningKey, SpendableUtxo)> = Vec::new();
    let mut total: u64 = 0;
    for admin_addr in zion_core::v3_compat::ADMIN_L1_ADDRESSES {
        let u = utxos
            .iter()
            .find(|u| u.address == admin_addr && u.script.is_empty())
            .ok_or_else(|| format!("no spendable UTXO for admin {admin_addr}"))?;
        total = total
            .checked_add(u.amount)
            .ok_or_else(|| "amount overflow".to_string())?;
        chosen.push((admin_keys[admin_addr].signing_key.clone(), u.clone()));
    }

    let build = build_admin_unlock_tx(&chosen, &refund, &target, reference.as_deref(), fee)
        .map_err(|e| format!("build_admin_unlock_tx failed: {e:?}"))?;

    let tx_json = serde_json::to_value(&build.transaction).map_err(|e| e.to_string())?;
    write_tx(&out, &tx_json)?;
    println!(
        "unlock tx written {out}: target={target} ref={:?} admin_inputs=3 total_in={total} fee={fee} refund={} refund_amount={} inputs={} outputs={}",
        reference,
        refund,
        build.change_amount,
        build.transaction.inputs.len(),
        build.transaction.outputs.len()
    );
    println!("memo: {}", String::from_utf8_lossy(&build.transaction.memo));
    for (i, u) in chosen.iter().enumerate() {
        println!(
            " input[{i}] {}:{} {} flowers owner={}",
            hex::encode(u.1.tx_hash),
            u.1.output_index,
            u.1.amount,
            u.1.address
        );
    }
    Ok(())
}

fn run_sweep(args: &[String]) -> Result<(), String> {
    let keys_path = req_arg(args, "--keys")?;
    let utxos_path = req_arg(args, "--utxos")?;
    let from = req_arg(args, "--from")?;
    let to = req_arg(args, "--to")?;
    let fee: u64 = req_arg(args, "--fee")?
        .parse()
        .map_err(|e| format!("bad fee: {e}"))?;
    let out = req_arg(args, "--out")?;

    let raw = fs::read_to_string(&keys_path).map_err(|e| format!("cannot read keys: {e}"))?;
    let kf: KeyFile = serde_json::from_str(&raw).map_err(|e| format!("bad keys JSON: {e}"))?;
    let rec = kf
        .premine_wallets
        .iter()
        .find(|w| w.ed25519_address == from)
        .ok_or_else(|| format!("premine key for {from} not found in canonical JSON"))?;
    let lk = load_key(rec, &format!("premine[{}]", rec.name))?;

    let utxos = parse_utxos(&utxos_path, Some(&from))?;
    if utxos.is_empty() {
        return Err(format!("no UTXOs supplied for {from}"));
    }
    let total: u64 = utxos
        .iter()
        .try_fold(0u64, |acc, u| acc.checked_add(u.amount))
        .ok_or_else(|| "amount overflow".to_string())?;
    if fee >= total {
        return Err(format!("fee {fee} >= total {total}"));
    }
    let amount = match arg(args, "--amount") {
        Some(a) => a.parse::<u64>().map_err(|e| format!("bad amount: {e}"))?,
        None => total - fee,
    };

    let build = build_send_for_network(
        &lk.signing_key,
        &from,
        &to,
        amount,
        fee,
        &utxos,
        Network::Mainnet,
    )
    .map_err(|e| format!("build_send_for_network failed: {e:?}"))?;

    let tx_json = serde_json::to_value(&build.transaction).map_err(|e| e.to_string())?;
    write_tx(&out, &tx_json)?;
    println!(
        "sweep tx written {out}: from={from} to={to} amount={amount} fee={fee} inputs={} outputs={} change={}",
        build.transaction.inputs.len(),
        build.transaction.outputs.len(),
        build.change_amount
    );
    for (i, u) in utxos.iter().enumerate() {
        println!(
            " utxo[{i}] {}:{} {} flowers",
            hex::encode(u.tx_hash),
            u.output_index,
            u.amount
        );
    }
    Ok(())
}

fn run_send(args: &[String]) -> Result<(), String> {
    let wallet_path = req_arg(args, "--wallet")?;
    let utxos_path = req_arg(args, "--utxos")?;
    let to = req_arg(args, "--to")?;
    let amount: u64 = req_arg(args, "--amount")?
        .parse()
        .map_err(|e| format!("bad amount: {e}"))?;
    let fee: u64 = req_arg(args, "--fee")?
        .parse()
        .map_err(|e| format!("bad fee: {e}"))?;
    let out = req_arg(args, "--out")?;

    let raw = fs::read_to_string(&wallet_path).map_err(|e| format!("cannot read wallet: {e}"))?;
    let w: Value = serde_json::from_str(&raw).map_err(|e| format!("bad wallet JSON: {e}"))?;
    let address = w
        .get("address")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "wallet missing address".to_string())?
        .to_string();
    let sk_hex = w
        .get("secret_key")
        .and_then(|v| v.as_str())
        .or_else(|| w.get("secret_key_hex").and_then(|v| v.as_str()))
        .ok_or_else(|| "wallet missing secret_key".to_string())?;
    let sk_bytes = hex::decode(sk_hex.trim()).map_err(|e| format!("bad secret_key hex: {e}"))?;
    let sk_arr: [u8; 32] = sk_bytes
        .try_into()
        .map_err(|_| "secret_key must be 32 bytes".to_string())?;
    let signing_key = SigningKey::from_bytes(&sk_arr);
    let derived = crypto::derive_address(signing_key.verifying_key().as_bytes());
    if derived != address {
        return Err(format!(
            "wallet secret derives {derived}, expected {address}"
        ));
    }

    let utxos = parse_utxos(&utxos_path, Some(&address))?;
    let build = build_send_for_network(
        &signing_key,
        &address,
        &to,
        amount,
        fee,
        &utxos,
        Network::Mainnet,
    )
    .map_err(|e| format!("build_send_for_network failed: {e:?}"))?;

    let tx_json = serde_json::to_value(&build.transaction).map_err(|e| e.to_string())?;
    write_tx(&out, &tx_json)?;
    println!(
        "send tx written {out}: from={address} to={to} amount={amount} fee={fee} inputs={} outputs={} change={}",
        build.transaction.inputs.len(),
        build.transaction.outputs.len(),
        build.change_amount
    );
    Ok(())
}

/// Load a hybrid QZION wallet JSON (`address` + `mnemonic`; optional metadata).
/// Never prints the mnemonic or any secret material.
fn load_hybrid_wallet(path: &str) -> Result<(HybridKeypair, String), String> {
    let raw = fs::read_to_string(path).map_err(|e| format!("cannot read wallet: {e}"))?;
    let w: Value = serde_json::from_str(&raw).map_err(|e| format!("bad wallet JSON: {e}"))?;
    let address = w
        .get("address")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "wallet missing address".to_string())?
        .to_string();
    if !address.starts_with("zpq1m65") {
        return Err("hybrid-send requires a mainnet zpq1m65 wallet address".to_string());
    }
    let mnemonic = w
        .get("mnemonic")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "wallet missing mnemonic".to_string())?;
    let normalized = mnemonic.split_whitespace().collect::<Vec<_>>().join(" ");
    let keypair = HybridKeypair::from_mnemonic(&normalized, Scheme::MlDsa65)
        .map_err(|e| format!("invalid wallet mnemonic: {e}"))?;
    let derived = keypair.address(Network::Mainnet);
    if derived != address {
        return Err(format!(
            "wallet mnemonic derives {derived}, expected {address}"
        ));
    }
    Ok((keypair, address))
}

fn run_hybrid_send(args: &[String]) -> Result<(), String> {
    let wallet_path = req_arg(args, "--wallet")?;
    let utxos_path = req_arg(args, "--utxos")?;
    let to = req_arg(args, "--to")?;
    let amount: u64 = req_arg(args, "--amount")?
        .parse()
        .map_err(|e| format!("bad amount (flowers): {e}"))?;
    if amount == 0 {
        return Err("amount must be positive".to_string());
    }
    let fee_arg = req_arg(args, "--fee")?;
    let out = req_arg(args, "--out")?;
    let memo = arg(args, "--memo").unwrap_or_default().into_bytes();
    if memo.len() > zion_core::fee::MAX_TX_MEMO_BYTES {
        return Err(format!(
            "memo too long: {} bytes (max {})",
            memo.len(),
            zion_core::fee::MAX_TX_MEMO_BYTES
        ));
    }

    let (keypair, address) = load_hybrid_wallet(&wallet_path)?;
    let utxos = parse_utxos(&utxos_path, Some(&address))?;
    if utxos.is_empty() {
        return Err(format!("no UTXOs supplied for {address}"));
    }

    let parsed_fee = if fee_arg == "auto" {
        None
    } else {
        Some(
            fee_arg
                .parse::<u64>()
                .map_err(|e| format!("bad fee (flowers or auto): {e}"))?,
        )
    };

    let (build, fee) = match parsed_fee {
        Some(fee) => {
            let build = build_hybrid_send_with_memo(
                &keypair,
                Network::Mainnet,
                &to,
                amount,
                fee,
                &utxos,
                &memo,
            )
            .map_err(|e| format!("build_hybrid_send_with_memo failed: {e:?}"))?;
            (build, fee)
        }
        None => {
            // Converge on the witness-aware minimum fee for the selected
            // input count: a FeeTooLow error from the builder carries the
            // exact minimum for the current selection.
            let mut fee = 1u64;
            let mut attempts = 0usize;
            loop {
                attempts += 1;
                match build_hybrid_send_with_memo(
                    &keypair,
                    Network::Mainnet,
                    &to,
                    amount,
                    fee,
                    &utxos,
                    &memo,
                ) {
                    Ok(build) => break (build, fee),
                    Err(zion_core::v31_wallet::WalletError::FeeTooLow { minimum, .. })
                        if minimum > fee && attempts < 20 =>
                    {
                        fee = minimum;
                    }
                    Err(e) => return Err(format!("build_hybrid_send_with_memo failed: {e:?}")),
                }
            }
        }
    };

    let txid = hex::encode(build.transaction.hash().0);
    let tx_json = serde_json::to_value(&build.transaction).map_err(|e| e.to_string())?;
    write_tx(&out, &tx_json)?;
    println!(
        "hybrid-send tx written {out}: from={address} to={to} amount={amount} fee={fee} inputs={} outputs={} change={} txid={txid}",
        build.transaction.inputs.len(),
        build.transaction.outputs.len(),
        build.change_amount
    );
    Ok(())
}

fn run_batch_send(args: &[String]) -> Result<(), String> {
    let wallet_path = req_arg(args, "--wallet")?;
    let utxos_path = req_arg(args, "--utxos")?;
    let recipients_path = req_arg(args, "--recipients")?;
    let fee: u64 = req_arg(args, "--fee")?
        .parse()
        .map_err(|e| format!("bad fee: {e}"))?;
    let out = req_arg(args, "--out")?;

    let raw = fs::read_to_string(&wallet_path).map_err(|e| format!("cannot read wallet: {e}"))?;
    let w: Value = serde_json::from_str(&raw).map_err(|e| format!("bad wallet JSON: {e}"))?;
    let address = w
        .get("address")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "wallet missing address".to_string())?
        .to_string();
    let sk_hex = w
        .get("secret_key")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "wallet missing secret_key".to_string())?;
    let sk_bytes = hex::decode(sk_hex.trim()).map_err(|e| format!("bad secret_key hex: {e}"))?;
    let sk_arr: [u8; 32] = sk_bytes
        .try_into()
        .map_err(|_| "secret_key must be 32 bytes".to_string())?;
    let signing_key = SigningKey::from_bytes(&sk_arr);
    let derived = crypto::derive_address(signing_key.verifying_key().as_bytes());
    if derived != address {
        return Err(format!(
            "wallet secret derives {derived}, expected {address}"
        ));
    }

    let utxos = parse_utxos(&utxos_path, Some(&address))?;
    let raw_r =
        fs::read_to_string(&recipients_path).map_err(|e| format!("cannot read recipients: {e}"))?;
    let rv: Value =
        serde_json::from_str(&raw_r).map_err(|e| format!("bad recipients JSON: {e}"))?;
    let arr = rv
        .as_array()
        .ok_or_else(|| "recipients JSON must be an array".to_string())?;
    let mut recipients = Vec::with_capacity(arr.len());
    for r in arr {
        let address = r
            .get("address")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "recipient missing address".to_string())?
            .to_string();
        let amount = r
            .get("amount")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| "recipient missing amount".to_string())?;
        recipients.push(BatchRecipient { address, amount });
    }
    let total_out: u64 = recipients.iter().map(|r| r.amount).sum();
    let build = build_batch_payout(&signing_key, &address, &recipients, fee, &utxos)
        .map_err(|e| format!("build_batch_payout failed: {e:?}"))?;
    let tx_json = serde_json::to_value(&build.transaction).map_err(|e| e.to_string())?;
    write_tx(&out, &tx_json)?;
    println!(
        "batch-send tx written {out}: from={address} recipients={} total_out={total_out} fee={fee} inputs={} outputs={} change={}",
        recipients.len(),
        build.transaction.inputs.len(),
        build.transaction.outputs.len(),
        build.change_amount
    );
    Ok(())
}

fn run_sweep_chunks(args: &[String]) -> Result<(), String> {
    let utxos_path = req_arg(args, "--utxos")?;
    let to = req_arg(args, "--to")?;
    let out_dir = req_arg(args, "--out-dir")?;
    let chunk_size: usize = arg(args, "--chunk-size")
        .unwrap_or_else(|| "150".to_string())
        .parse()
        .map_err(|e| format!("bad --chunk-size: {e}"))?;
    let tip_height: Option<u64> = arg(args, "--tip-height")
        .map(|v| {
            v.parse::<u64>()
                .map_err(|e| format!("bad --tip-height: {e}"))
        })
        .transpose()?;

    let (from, signing_key) = if let Some(wallet_path) = arg(args, "--wallet") {
        let lk = load_wallet_file(&wallet_path)?;
        (lk.address, lk.signing_key)
    } else {
        let keys_path = req_arg(args, "--keys")?;
        let from = req_arg(args, "--from")?;
        let lk = load_canonical_key(&keys_path, &from)?;
        (lk.address, lk.signing_key)
    };

    let mut utxos = parse_utxos(&utxos_path, Some(&from))?;
    if let Some(tip) = tip_height {
        let before = utxos.len();
        utxos.retain(|u| {
            !u.is_coinbase
                || u.block_height
                    .saturating_add(zion_core::emission::COINBASE_MATURITY)
                    <= tip
        });
        if utxos.len() != before {
            println!(
                "filtered immature coinbase UTXOs: {} -> {} at tip {tip}",
                before,
                utxos.len()
            );
        }
    }
    if utxos.is_empty() {
        return Err("no spendable UTXOs after filtering".to_string());
    }
    // Plain sweeps can only spend P2PKH outputs; script outputs (HTLC etc.)
    // need their own claim/refund path. Exclude them instead of building a
    // transaction that the node rejects mid-broadcast.
    let script_utxos_skipped = utxos.iter().filter(|u| !u.script.is_empty()).count();
    if script_utxos_skipped > 0 {
        println!("excluding {script_utxos_skipped} script/HTLC UTXO(s) from plain sweep");
        utxos.retain(|u| u.script.is_empty());
    }
    if utxos.is_empty() {
        return Err("no spendable P2PKH UTXOs after filtering".to_string());
    }
    utxos.sort_by(|a, b| {
        a.block_height
            .cmp(&b.block_height)
            .then(a.tx_hash.cmp(&b.tx_hash))
            .then(a.output_index.cmp(&b.output_index))
    });

    // Leave a safety margin below the JSON size cap: 1 destination output +
    // no change output for a sweep.
    let max_inputs = zion_core::v31_wallet::max_tx_inputs_for(1, 0).saturating_sub(4);
    let chunk_size = chunk_size.min(max_inputs).max(1);
    let dir = Path::new(&out_dir);
    fs::create_dir_all(dir).map_err(|e| format!("cannot create {out_dir}: {e}"))?;
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));

    let hybrid_extra = if to.starts_with(zion_core::pqc::ADDRESS_PREFIX) {
        39
    } else {
        0
    };
    let mut manifest = Vec::new();
    let mut total_amount: u64 = 0;
    let mut total_fee: u64 = 0;
    let mut total_inputs: usize = 0;
    let mut tx_index = 0usize;

    for chunk in utxos.chunks(chunk_size) {
        let chunk_sum: u64 = chunk
            .iter()
            .try_fold(0u64, |acc, u| acc.checked_add(u.amount))
            .ok_or_else(|| "amount overflow".to_string())?;
        // Conservative size budget: recipient + possible change output slot
        // plus the 39-byte hybrid output script overhead.
        let fee = zion_core::fee::minimum_fee_for_size(
            zion_core::fee::estimate_tx_size(chunk.len(), 2) + hybrid_extra,
        );
        if chunk_sum <= fee {
            eprintln!(
                "skipping dust chunk: inputs={} sum={} <= fee={}",
                chunk.len(),
                chunk_sum,
                fee
            );
            continue;
        }
        let amount = chunk_sum - fee;
        let build = build_send_for_network(
            &signing_key,
            &from,
            &to,
            amount,
            fee,
            chunk,
            Network::Mainnet,
        )
        .map_err(|e| format!("chunk {tx_index}: build_send_for_network failed: {e:?}"))?;
        if build.transaction.inputs.len() != chunk.len() {
            return Err(format!(
                "chunk {tx_index}: builder selected {} of {} inputs",
                build.transaction.inputs.len(),
                chunk.len()
            ));
        }
        tx_index += 1;
        let file_name = format!("tx-{tx_index:05}.json");
        let tx_json = serde_json::to_value(&build.transaction).map_err(|e| e.to_string())?;
        write_tx(&dir.join(&file_name).to_string_lossy(), &tx_json)?;
        let serialized = serde_json::to_vec(&build.transaction).map_err(|e| e.to_string())?;
        manifest.push(serde_json::json!({
            "file": file_name,
            "txid": hex::encode(build.transaction.hash().0),
            "inputs": chunk.len(),
            "amount": amount,
            "fee": fee,
            "size": serialized.len(),
        }));
        total_amount = total_amount.checked_add(amount).ok_or("amount overflow")?;
        total_fee = total_fee.checked_add(fee).ok_or("fee overflow")?;
        total_inputs += chunk.len();
    }

    let summary = serde_json::json!({
        "schema": "qzion-sweep-chunks/v1",
        "from": from,
        "to": to,
        "utxos_seen": utxos.len(),
        "txs": manifest.len(),
        "inputs": total_inputs,
        "total_amount_flowers": total_amount,
        "total_fee_flowers": total_fee,
        "chunk_size": chunk_size,
        "tip_height": tip_height,
        "script_utxos_skipped": script_utxos_skipped,
        "transactions": manifest,
    });
    write_tx(&dir.join("manifest.json").to_string_lossy(), &summary)?;
    println!(
        "sweep-chunks: from={from} to={to} utxos={} txs={} inputs={total_inputs} amount={total_amount} fee={total_fee} out={out_dir}",
        utxos.len(),
        tx_index
    );
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!("usage: qzion-ops <unlock|sweep|send|batch-send|sweep-chunks|hybrid-send> ...");
        std::process::exit(2);
    }
    let res = match args[1].as_str() {
        "unlock" => run_unlock(&args[2..]),
        "sweep" => run_sweep(&args[2..]),
        "send" => run_send(&args[2..]),
        "batch-send" => run_batch_send(&args[2..]),
        "sweep-chunks" => run_sweep_chunks(&args[2..]),
        "hybrid-send" => run_hybrid_send(&args[2..]),
        other => Err(format!("unknown subcommand {other}")),
    };
    if let Err(e) = res {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
