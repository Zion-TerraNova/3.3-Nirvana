//! N4-4 regtest pilot — OASIS on-chain anchoring end-to-end.
//!
//! Exercises the real node path on an in-memory chain: fund an anchor
//! wallet via coinbase → build the snapshot commitment (`oasis_anchor`)
//! → sign a send carrying `OASIS-ANCHOR:v1:<ver>:<root>` in the tx memo →
//! mempool → mine → read the confirmed tx back → parse the memo →
//! recompute the Merkle root from the off-chain leaf set and assert it
//! matches what is committed on-chain. A tampered leaf set must produce a
//! different root (drift detection).
//!
//! `soft_fork_activation_height` stays at its default (`u64::MAX`), so the
//! premine/coinbase-maturity gates are inactive and the pilot needs only
//! ~3 blocks instead of ~107. Run:
//! `cargo test -p zion-core --test oasis_anchor_regtest -- --ignored`

use std::sync::Arc;

use zion_core::block::{Block, BlockHeader};
use zion_core::crypto::{derive_address, generate_keypair};
use zion_core::node::{Node, NodeConfig};
use zion_core::oasis_anchor::{self, AnchorLeaf};
use zion_core::v31_wallet::{build_send_with_memo, SpendableUtxo};
use zion_l1_types::{Address, ChainId};

/// Mine and submit the next block paying `miner` the coinbase — same
/// helper shape as the in-crate regtest tests in `node.rs`.
async fn mine_next_block(node: &Arc<Node>, miner: &Address) {
    let template = node.block_template(miner.clone()).await.unwrap();
    let mut header: BlockHeader = serde_json::from_str(&template.header_json).unwrap();
    header.difficulty = 1;
    node.consensus
        .mine(&mut header, &[0xff; 32], 0, 1_000)
        .expect("mine block");
    node.submit_block(Block::new(header, template.transactions))
        .await
        .unwrap();
}

fn addr_of(s: &str) -> Address {
    Address::new(ChainId::ZionL1, vec![], s).unwrap()
}

/// The synthetic off-chain state the pilot anchors: two territory
/// overrides, one artifact metadata commitment, one market event — the
/// same leaf kinds the production anchor worker will emit (design §2).
fn pilot_leaves() -> Vec<AnchorLeaf> {
    vec![
        AnchorLeaf::new("terr", &["zion", "mount_zion", "0xcontrollerA"]),
        AnchorLeaf::new("terr", &["zion", "emerald_city", "0xcontrollerB"]),
        AnchorLeaf::new("art", &["0xNFTcontract", "42", "b5:metadatahash"]),
        AnchorLeaf::new("evt", &["sale", "0xtx_deadbeef", "buyer=0xbuyer"]),
    ]
}

#[tokio::test]
#[ignore = "regtest pilot — mines ~3 blocks on in-memory node"]
async fn oasis_anchor_commitment_lifecycle() {
    let node = Arc::new(
        Node::new(NodeConfig {
            db_path: ":memory:".into(),
            ..Default::default()
        })
        .await
        .unwrap(),
    );

    // Dedicated anchor signer — stands in for the service key the design
    // reserves (never treasury/user funds).
    let (sk_anchor, vk_anchor) = generate_keypair();
    let addr_anchor = derive_address(vk_anchor.as_bytes());
    let miner = addr_of("zion1testminer");

    // Block 1: coinbase funds the anchor wallet.
    mine_next_block(&node, &addr_of(&addr_anchor)).await;

    let utxos = node.get_utxos_for_address(&addr_anchor).await;
    assert!(!utxos.is_empty(), "anchor wallet must be funded");
    let spendable: Vec<SpendableUtxo> = utxos
        .iter()
        .map(|(h, i, amt, bh, _ts, cb, script)| SpendableUtxo {
            tx_hash: h.0,
            output_index: *i,
            amount: *amt,
            address: addr_anchor.clone(),
            script: script.clone(),
            block_height: *bh,
            is_coinbase: *cb,
        })
        .collect();

    // Commitment: snapshot root over the synthetic oasis state.
    let leaves = pilot_leaves();
    let root = oasis_anchor::snapshot_root(&leaves).expect("non-empty snapshot");
    let snapshot_version = 7u64;
    let memo = oasis_anchor::anchor_memo(&root, snapshot_version);

    // Anchor tx: small self-send carrying the commitment in `memo`.
    // build_send_with_memo signs over signing_hash (memo included) → the
    // commitment is part of the signed payload and the txid.
    let amount = 1_000_000u64;
    let fee = 1_000_000u64;
    let build = build_send_with_memo(
        &sk_anchor,
        &addr_anchor,
        &addr_anchor,
        amount,
        fee,
        &spendable,
        &memo,
    )
    .expect("anchor wallet can fund the anchor tx");

    let txid = node
        .submit_utxo_transaction(build.transaction.clone())
        .await
        .expect("anchor tx accepted to mempool");
    assert_eq!(txid, build.transaction.hash(), "txid must match");

    // Receiver sees nothing until confirmation; the anchor UTXO chain is
    // visible only after the block is mined.
    mine_next_block(&node, &miner).await; // block 2 confirms the anchor tx

    // Read the confirmed transaction back from the chain — the verifier
    // path: chain data, not the submitter's claim.
    let block2 = node
        .block_by_height(2)
        .await
        .unwrap()
        .expect("block 2 exists");
    let anchor_tx = block2
        .transactions
        .iter()
        .find(|tx| tx.hash() == txid)
        .expect("anchor tx must be mined in block 2");

    // Parse the on-chain memo — exactly what an independent verifier does.
    let (onchain_version, onchain_root) =
        oasis_anchor::parse_anchor_memo(&anchor_tx.memo).expect("memo must parse as anchor");
    assert_eq!(onchain_version, snapshot_version);
    assert_eq!(onchain_root, root, "on-chain root must equal computed root");

    // Independent recomputation from the leaf set — the verifier never
    // trusts the submitter's root, it recomputes from off-chain state.
    let recomputed = oasis_anchor::snapshot_root(&leaves).unwrap();
    assert_eq!(recomputed, onchain_root, "verifier recompute must match");

    // Idempotence: same state + version → byte-identical memo; the anchor
    // worker can safely re-submit without creating a divergent commitment.
    assert_eq!(oasis_anchor::anchor_memo(&root, snapshot_version), memo);

    // Drift detection: any state change after the anchor produces a
    // different root — a verifier comparing DB vs chain sees the drift.
    let mut drifted = leaves.clone();
    drifted[0] = AnchorLeaf::new("terr", &["zion", "mount_zion", "0xcontrollerEvil"]);
    let drifted_root = oasis_anchor::snapshot_root(&drifted).unwrap();
    assert_ne!(
        drifted_root, onchain_root,
        "post-anchor state change must be detectable"
    );

    // New snapshot version carries the same root under a fresh memo —
    // version is part of the wire format for replay protection.
    let memo_v8 = oasis_anchor::anchor_memo(&root, 8);
    let (v8, r8) = oasis_anchor::parse_anchor_memo(&memo_v8).unwrap();
    assert_eq!((v8, r8), (8, root));
}
