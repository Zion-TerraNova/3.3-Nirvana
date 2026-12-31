//! Dev-only: mine empty blocks into an isolated QZION testnet DB.
//!
//! This binary opens the DB directly (no RPC/P2P), seeds the testnet
//! genesis if needed, mines `--blocks` empty blocks with an easy target and
//! exits. It is for local Q3-06 activation/reorg preparation only.

use zion_core::block::{Block, BlockHeader};
use zion_core::node::{Node, NodeConfig};
use zion_l1_types::{Address, ChainId};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut db = "/tmp/qzion-testnet/node.db".to_string();
    let mut blocks = 10u64;
    let mut miner_addr = "zion1test".to_string();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--db" => db = args.next().ok_or("--db needs a path")?,
            "--blocks" => {
                blocks = args
                    .next()
                    .ok_or("--blocks needs a number")?
                    .parse()
                    .map_err(|_| "--blocks must be a number")?
            }
            "--miner" => miner_addr = args.next().ok_or("--miner needs an address")?,
            other => return Err(format!("unknown argument {other}").into()),
        }
    }

    let config = NodeConfig {
        db_path: db,
        testnet: true,
        v3_no_genesis: true,
        pqc_activation_height: 10,
        pqc_network: zion_core::pqc::Network::Testnet,
        ..Default::default()
    };
    let node = Node::new(config).await?;
    let miner = Address::new(ChainId::ZionL1, vec![], miner_addr)?;
    for _ in 0..blocks {
        let template = node.block_template(miner.clone()).await?;
        let mut header: BlockHeader = serde_json::from_str(&template.header_json)?;
        header.difficulty = 1;
        node.consensus
            .mine(&mut header, &[0xff; 32], 0, 1_000)
            .ok_or("mine failed")?;
        node.submit_block(Block::new(header, template.transactions))
            .await?;
    }
    let status = node.status().await?;
    println!(
        "height={} tip={} testnet_genesis={}",
        status.height,
        status.tip_hash.to_hex(),
        zion_core::genesis::genesis_hash_for(true).to_hex()
    );
    Ok(())
}
