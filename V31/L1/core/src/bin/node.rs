//! ZION L1 node binary for Mainnet Alpha.
//!
//! Usage:
//!   zion-node --db-path zion-node.db --rpc 127.0.0.1:9445 --p2p 0.0.0.0:8333

use std::net::SocketAddr;
use std::sync::Arc;

use clap::Parser;
use tokio::sync::watch;
use tracing::info;
use zion_core::mainnet_defaults;
use zion_core::node::{Node, NodeConfig};
use zion_core::v3_compat::{
    MAINNET_CANONICAL_HUMANITARIAN_SUBSIDY_WALLET, MAINNET_CANONICAL_ISSOBELLA_SUBSIDY_WALLET,
    MAINNET_CANONICAL_NODE_REWARD_WALLET,
};
use zion_l1_types::{Address, ChainId};

#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
#[command(long_version = concat!(env!("CARGO_PKG_VERSION"), " build ", env!("ZION_BUILD_ID")))]
struct Args {
    /// SQLite database path.
    #[arg(long, default_value = "zion-node.db", env = "ZION_NODE_DB")]
    db_path: String,

    /// RPC bind address.
    #[arg(long, default_value = "127.0.0.1:9445", env = "ZION_NODE_RPC")]
    rpc: SocketAddr,

    /// P2P bind address.
    #[arg(long, default_value = "0.0.0.0:8333", env = "ZION_NODE_P2P")]
    p2p: SocketAddr,

    /// V3-compatible P2P bind address (for V3 peer sync).
    #[arg(long, default_value = "0.0.0.0:0", env = "ZION_V3_P2P_BIND")]
    v3_p2p: SocketAddr,

    /// Humanitarian coinbase recipient. When none of the `--human`,
    /// `--issobella`, `--previous-*` and `--role-activation-height` settings is
    /// given, the node uses the mainnet recipients.
    #[arg(long)]
    human: Option<String>,

    /// Issobella coinbase recipient (see `--human`).
    #[arg(long)]
    issobella: Option<String>,

    /// Legacy humanitarian coinbase recipient used below `--role-activation-height`.
    #[arg(long, env = "ZION_PREVIOUS_HUMAN_ADDRESS")]
    previous_human: Option<String>,

    /// Legacy issobella coinbase recipient used below `--role-activation-height`.
    #[arg(long, env = "ZION_PREVIOUS_ISSOBELLA_ADDRESS")]
    previous_issobella: Option<String>,

    /// Block height at which `--human`/`--issobella` replace the legacy
    /// recipients. Mainnet: 167185 (see `--human`); otherwise disabled.
    #[arg(long, env = "ZION_ROLE_ACTIVATION_HEIGHT")]
    role_activation_height: Option<u64>,

    /// Skip seeding the genesis block (used when importing a migration snapshot).
    #[arg(long, default_value_t = false)]
    no_genesis: bool,

    /// Seed peer(s) for P2P block sync. Repeat for multiple peers. Without any,
    /// a mainnet node uses the built-in seed; `ZION_SEED_PEERS=none` turns it off.
    #[arg(long, short = 'P')]
    peer: Vec<SocketAddr>,

    /// V3 miner coinbase payout address (empty = no coinbase).
    #[arg(long, env = "ZION_V3_MINER_ADDRESS", default_value = "")]
    v3_miner: String,

    /// V3 humanitarian fund address.
    #[arg(long, env = "ZION_V3_HUMAN_ADDRESS")]
    v3_human: Option<String>,

    /// V3 issobella fund address.
    #[arg(long, env = "ZION_V3_ISSOBELLA_ADDRESS")]
    v3_issobella: Option<String>,

    /// Skip V3 genesis seeding.
    #[arg(long, default_value_t = false)]
    v3_no_genesis: bool,

    /// Optional V3 checkpoint snapshot JSON file for startup import.
    #[arg(long, env = "ZION_V3_CHECKPOINT")]
    v3_checkpoint: Option<std::path::PathBuf>,

    /// Node ID (for P2P identification).
    #[arg(long, env = "ZION_NODE_ID", default_value = "zion-v31-node-0")]
    node_id: String,

    /// Block retention (0 = unlimited).
    #[arg(long, env = "ZION_BLOCK_RETENTION", default_value_t = 0)]
    block_retention: usize,

    /// Block height at which V31 premine locks and coinbase maturity rules
    /// activate. Defaults to 13100 on mainnet, disabled under `--testnet`.
    #[arg(long, env = "ZION_SOFT_FORK_ACTIVATION")]
    soft_fork_activation_height: Option<u64>,

    /// Node reward pool address. The 1% block subsidy slot is minted here once
    /// `--node-reward-activation-height` is reached.
    #[arg(long, env = "ZION_NODE_REWARD_ADDRESS")]
    node_reward_address: Option<String>,

    /// Block height at which the 1% node reward pool is minted instead of burned.
    /// Defaults to 182000 on mainnet (D-101), disabled under `--testnet`.
    #[arg(long, env = "ZION_NODE_REWARD_ACTIVATION")]
    node_reward_activation_height: Option<u64>,

    /// Block height at which hybrid zpq1 outputs/witness activate.
    /// Defaults to 167_000 on mainnet (D-096) and 10 under `--testnet`;
    /// overridable via `--pqc-activation-height` / `ZION_PQC_ACTIVATION`
    /// (`u64::MAX` disables PQC activation explicitly).
    #[arg(long, env = "ZION_PQC_ACTIVATION")]
    pqc_activation_height: Option<u64>,

    /// Network for hybrid addresses: mainnet | testnet | regtest.
    #[arg(long, env = "ZION_PQC_NETWORK", default_value = "mainnet")]
    pqc_network: String,

    /// Isolated QZION testnet (`qzion-testnet-1`): distinct genesis, no
    /// mainnet premine, activation 10 / NET=t unless overridden.
    #[arg(long, env = "ZION_TESTNET", default_value_t = false)]
    testnet: bool,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt::init();
    let args = Args::parse();

    // Migration height from env (V3 compat: pre-fork blocks use legacy 1e12 scale).
    if let Ok(mh_str) = std::env::var("ZION_MIGRATION_HEIGHT") {
        if let Ok(mh) = mh_str.parse::<u64>() {
            if mh > 0 {
                info!(
                    migration_height = mh,
                    "pre-fork blocks use legacy 1e12 scale"
                );
            }
        }
    }

    let role_args = mainnet_defaults::RoleArgs {
        human: args.human.clone(),
        issobella: args.issobella.clone(),
        previous_human: args.previous_human.clone(),
        previous_issobella: args.previous_issobella.clone(),
        activation_height: args.role_activation_height,
    };
    // Own coinbase recipients mean a private chain: never dial mainnet from it.
    let follow_mainnet = !args.testnet && role_args.is_unset();
    let roles = mainnet_defaults::roles(role_args, args.testnet);
    let soft_fork_activation_height = mainnet_defaults::height(
        args.soft_fork_activation_height,
        mainnet_defaults::SOFT_FORK_HEIGHT,
        args.testnet,
    );
    let node_reward_activation_height = mainnet_defaults::height(
        args.node_reward_activation_height,
        mainnet_defaults::NODE_REWARD_HEIGHT,
        args.testnet,
    );

    let node_reward_address = args.node_reward_address.unwrap_or_else(|| {
        if args.testnet {
            MAINNET_CANONICAL_NODE_REWARD_WALLET.to_string()
        } else {
            mainnet_defaults::NODE_REWARD_ADDRESS.to_string()
        }
    });

    let human = Address::new(ChainId::ZionL1, vec![], &roles.human)
        .map_err(|e| format!("invalid human address: {e}"))?;
    let issobella = Address::new(ChainId::ZionL1, vec![], &roles.issobella)
        .map_err(|e| format!("invalid issobella address: {e}"))?;
    let previous_human = roles
        .previous_human
        .as_deref()
        .map(|a| Address::new(ChainId::ZionL1, vec![], a))
        .transpose()
        .map_err(|e| format!("invalid previous human address: {e}"))?;
    let previous_issobella = roles
        .previous_issobella
        .as_deref()
        .map(|a| Address::new(ChainId::ZionL1, vec![], a))
        .transpose()
        .map_err(|e| format!("invalid previous issobella address: {e}"))?;
    let node_reward = Address::new(ChainId::ZionL1, vec![], &node_reward_address)
        .map_err(|e| format!("invalid node reward address: {e}"))?;

    // Seed peers: --peer, then ZION_SEED_PEERS, else the built-in mainnet seed.
    let seed_peers = mainnet_defaults::seed_peers(
        &args.peer,
        std::env::var("ZION_SEED_PEERS").ok().as_deref(),
        follow_mainnet,
    );

    let v3_human = args
        .v3_human
        .unwrap_or_else(|| MAINNET_CANONICAL_HUMANITARIAN_SUBSIDY_WALLET.to_string());
    let v3_issobella = args
        .v3_issobella
        .unwrap_or_else(|| MAINNET_CANONICAL_ISSOBELLA_SUBSIDY_WALLET.to_string());

    let config = NodeConfig {
        db_path: args.db_path.clone(),
        rpc_addr: args.rpc,
        p2p_addr: args.p2p,
        v3_p2p_addr: args.v3_p2p,
        human_address: human,
        issobella_address: issobella,
        role_activation_height: roles.activation_height,
        previous_human_address: previous_human,
        previous_issobella_address: previous_issobella,
        no_genesis: args.no_genesis,
        seed_peers,
        v3_miner_address: args.v3_miner.clone(),
        v3_humanitarian_address: v3_human.clone(),
        v3_issobella_address: v3_issobella.clone(),
        v3_no_genesis: args.v3_no_genesis || args.testnet,
        v3_checkpoint_path: args.v3_checkpoint,
        soft_fork_activation_height,
        node_reward_address: node_reward,
        node_reward_activation_height,
        pqc_activation_height: args.pqc_activation_height.unwrap_or(if args.testnet {
            10
        } else {
            167_000
        }),
        pqc_network: if args.testnet && args.pqc_network == "mainnet" {
            zion_core::pqc::Network::Testnet
        } else {
            match args.pqc_network.as_str() {
                "mainnet" | "m" => zion_core::pqc::Network::Mainnet,
                "testnet" | "t" => zion_core::pqc::Network::Testnet,
                "regtest" | "r" => zion_core::pqc::Network::Regtest,
                other => return Err(format!("invalid --pqc-network: {other}").into()),
            }
        },
        testnet: args.testnet,
    };

    info!("ZION v3.1 node");
    info!("build_id={}", env!("ZION_BUILD_ID"));
    info!("node_id={}", args.node_id);
    if !args.v3_miner.is_empty() {
        info!("v3_miner_address={}", args.v3_miner);
    }
    info!("v3_humanitarian_address={}", v3_human);
    info!("v3_issobella_address={}", v3_issobella);
    info!(
        "protocol_version={}",
        zion_core::node_runtime::PROTOCOL_SEMVER
    );
    info!("p2p_bind={}", args.p2p);
    info!("v3_p2p_bind={}", args.v3_p2p);
    info!("rpc_bind={}", args.rpc);
    info!(
        "block_retention={}",
        if args.block_retention == 0 {
            "unlimited".to_string()
        } else {
            args.block_retention.to_string()
        }
    );
    if soft_fork_activation_height != u64::MAX {
        info!(
            "soft_fork_activation_height={}",
            soft_fork_activation_height
        );
    } else {
        info!("soft_fork_activation=disabled");
    }
    if node_reward_activation_height != u64::MAX {
        info!("node_reward_address={}", node_reward_address);
        info!(
            "node_reward_activation_height={}",
            node_reward_activation_height
        );
    } else {
        info!("node_reward=disabled");
    }
    info!("db_path={}", args.db_path);
    if !config.seed_peers.is_empty() {
        info!(
            "seed_peers={}",
            config
                .seed_peers
                .iter()
                .map(|p| p.to_string())
                .collect::<Vec<_>>()
                .join(",")
        );
    }

    let node = Arc::new(Node::new(config).await?);

    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    // Signal handling: Ctrl-C (SIGINT) + SIGTERM on Unix.
    tokio::spawn(async move {
        let ctrl_c = tokio::signal::ctrl_c();
        #[cfg(unix)]
        let sigterm = async {
            use tokio::signal::unix::{signal, SignalKind};
            match signal(SignalKind::terminate()) {
                Ok(mut s) => {
                    s.recv().await;
                }
                Err(_) => {
                    std::future::pending::<()>().await;
                }
            }
        };
        #[cfg(not(unix))]
        let sigterm = std::future::pending::<()>();

        tokio::select! {
            _ = ctrl_c => {
                info!("received SIGINT, shutting down");
            }
            _ = sigterm => {
                info!("received SIGTERM, shutting down");
            }
        }
        let _ = shutdown_tx.send(true);
    });

    node.run(shutdown_rx).await?;
    info!("ZION node stopped");
    Ok(())
}
