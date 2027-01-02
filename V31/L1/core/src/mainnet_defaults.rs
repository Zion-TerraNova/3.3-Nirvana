//! Mainnet settings `zion-node` uses when the operator does not set them.
//!
//! These are the values the production nodes already run with. They add no new
//! rule: without them a plainly started node finds no peer, and stops at the
//! first node-reward block (182 000).
//!
//! An explicit flag or environment variable always wins. `--testnet` gets none
//! of this.

use std::net::SocketAddr;

/// Public P2P endpoint of the production node (EDGE2).
pub const SEED_PEER: &str = "207.180.217.100:8335";

/// Exact coinbase split, premine locks and coinbase maturity.
pub const SOFT_FORK_HEIGHT: u64 = 13_100;
/// Switch of the humanitarian/issobella recipients to `zpq1` wallets.
pub const ROLE_HEIGHT: u64 = 167_185;
/// The 1 % node-reward slot is minted instead of burned (D-101).
pub const NODE_REWARD_HEIGHT: u64 = 182_000;

pub const HUMAN_ADDRESS: &str =
    "zpq1m65k4u8lec260a3afnccarvcrtzfsf6e6te823kazpnp9dn2va8w4w0f8pk8u9";
pub const ISSOBELLA_ADDRESS: &str =
    "zpq1m65raque5t9znyn36mtet0ynjvfy5zga3lsy8sd6w0zny3ypglvxusjfgzwkz9";
pub const NODE_REWARD_ADDRESS: &str =
    "zpq1m65l3ap20xn2kdj4he4ud9xfgen5gyjqsw4u9w0jfrssk2cdw7rzgp026njth0";

/// Coinbase role settings exactly as given by the operator.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RoleArgs {
    pub human: Option<String>,
    pub issobella: Option<String>,
    pub previous_human: Option<String>,
    pub previous_issobella: Option<String>,
    pub activation_height: Option<u64>,
}

impl RoleArgs {
    /// True when the operator set nothing, so the node follows mainnet.
    pub fn is_unset(&self) -> bool {
        *self == Self::default()
    }
}

/// Resolved coinbase role settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Roles {
    pub human: String,
    pub issobella: String,
    pub previous_human: Option<String>,
    pub previous_issobella: Option<String>,
    pub activation_height: u64,
}

/// The role settings belong together, so they are filled in all or none: a node
/// with any of them set keeps the behaviour it had before these defaults.
pub fn roles(args: RoleArgs, testnet: bool) -> Roles {
    use crate::v3_compat::{
        MAINNET_CANONICAL_HUMANITARIAN_SUBSIDY_WALLET as LEGACY_HUMAN,
        MAINNET_CANONICAL_ISSOBELLA_SUBSIDY_WALLET as LEGACY_ISSOBELLA,
    };
    if !testnet && args.is_unset() {
        return Roles {
            human: HUMAN_ADDRESS.into(),
            issobella: ISSOBELLA_ADDRESS.into(),
            previous_human: Some(LEGACY_HUMAN.into()),
            previous_issobella: Some(LEGACY_ISSOBELLA.into()),
            activation_height: ROLE_HEIGHT,
        };
    }
    Roles {
        human: args.human.unwrap_or_else(|| LEGACY_HUMAN.into()),
        issobella: args.issobella.unwrap_or_else(|| LEGACY_ISSOBELLA.into()),
        previous_human: args.previous_human,
        previous_issobella: args.previous_issobella,
        activation_height: args.activation_height.unwrap_or(u64::MAX),
    }
}

/// An activation height: the operator's value, else the mainnet one, else off.
pub fn height(set: Option<u64>, mainnet: u64, testnet: bool) -> u64 {
    set.unwrap_or(if testnet { u64::MAX } else { mainnet })
}

/// Seed peers from `--peer` and `ZION_SEED_PEERS`.
///
/// The built-in seed is used only when neither is given and `follow_mainnet` is
/// true. `ZION_SEED_PEERS` set to an empty value or `none` means no peers.
pub fn seed_peers(cli: &[SocketAddr], env: Option<&str>, follow_mainnet: bool) -> Vec<SocketAddr> {
    let mut peers = cli.to_vec();
    for entry in env.unwrap_or_default().split(',') {
        if let Ok(addr) = entry.trim().parse::<SocketAddr>() {
            if !peers.contains(&addr) {
                peers.push(addr);
            }
        }
    }
    if cli.is_empty() && env.is_none() && follow_mainnet {
        peers.extend(SEED_PEER.parse::<SocketAddr>());
    }
    peers
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_start_follows_mainnet() {
        let roles = roles(RoleArgs::default(), false);
        assert_eq!(roles.human, HUMAN_ADDRESS);
        assert_eq!(roles.issobella, ISSOBELLA_ADDRESS);
        assert!(roles.previous_human.unwrap().starts_with("zion1y3w4"));
        assert!(roles.previous_issobella.unwrap().starts_with("zion1z4s3"));
        assert_eq!(roles.activation_height, 167_185);
        assert_eq!(height(None, NODE_REWARD_HEIGHT, false), 182_000);
        assert_eq!(seed_peers(&[], None, true), [SEED_PEER.parse().unwrap()]);
    }

    #[test]
    fn testnet_gets_no_mainnet_settings() {
        let roles = roles(RoleArgs::default(), true);
        assert!(roles.human.starts_with("zion1"));
        assert_eq!(roles.previous_human, None);
        assert_eq!(roles.activation_height, u64::MAX);
        assert_eq!(height(None, SOFT_FORK_HEIGHT, true), u64::MAX);
        assert!(seed_peers(&[], None, false).is_empty());
    }

    #[test]
    fn a_custom_recipient_keeps_the_old_behaviour() {
        let args = RoleArgs {
            human: Some("zion1custom".into()),
            ..RoleArgs::default()
        };
        assert!(!args.is_unset());
        let roles = roles(args, false);
        assert_eq!(roles.human, "zion1custom");
        assert_eq!(roles.previous_human, None);
        assert_eq!(roles.activation_height, u64::MAX);
    }

    #[test]
    fn explicit_peers_replace_the_built_in_seed() {
        let own: SocketAddr = "127.0.0.1:8336".parse().unwrap();
        let other: SocketAddr = "127.0.0.1:8337".parse().unwrap();
        assert_eq!(seed_peers(&[own], None, true), [own]);
        assert_eq!(seed_peers(&[], Some("127.0.0.1:8336"), true), [own]);
        assert_eq!(
            seed_peers(&[own], Some("127.0.0.1:8336, 127.0.0.1:8337"), true),
            [own, other]
        );
        // The production nodes run with ZION_SEED_PEERS set but empty.
        assert!(seed_peers(&[], Some(""), true).is_empty());
        assert!(seed_peers(&[], Some("none"), true).is_empty());
    }

    #[test]
    fn explicit_heights_win() {
        assert_eq!(height(Some(5), SOFT_FORK_HEIGHT, false), 5);
        assert_eq!(height(Some(5), SOFT_FORK_HEIGHT, true), 5);
        assert_eq!(height(Some(u64::MAX), SOFT_FORK_HEIGHT, false), u64::MAX);
    }
}
