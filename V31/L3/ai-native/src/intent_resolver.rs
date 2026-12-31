//! Canonical intent names for model output.
//!
//! The fine-tuned Maestro model occasionally answers with a plausible but
//! non-canonical label (`AccountStatus`, `HealthStatus`, `BridgeValidators`).
//! The runtime must map those onto the 14 canonical [`Intent`] variants before
//! planning — otherwise a perfectly reasonable classification is thrown away.
//!
//! Resolution order: exact (case-insensitive) → known alias → fuzzy match
//! against canonical names. Unknown input returns `None` so the caller can fall
//! back to the rule-based classifier.

use crate::tool_registry::Intent;

/// Canonical names, in the same order as `Intent`.
pub const CANONICAL_INTENTS: [&str; 14] = [
    "SystemHealth",
    "MinerControl",
    "NodeInfo",
    "WalletQuery",
    "BridgeStatus",
    "DaoGovernance",
    "SwapOperation",
    "L3Query",
    "L456Status",
    "SystemOps",
    "DefiStatus",
    "BackupQuery",
    "DatabaseInspect",
    "WatchdogStatus",
];

/// Labels the model has produced (or is likely to produce) that mean a
/// canonical intent.
const ALIASES: &[(&str, &str)] = &[
    ("accountstatus", "WalletQuery"),
    ("balancequery", "WalletQuery"),
    ("walletstatus", "WalletQuery"),
    ("walletinfo", "WalletQuery"),
    ("healthstatus", "SystemHealth"),
    ("healthcheck", "SystemHealth"),
    ("systemstatus", "SystemHealth"),
    ("servicehealth", "SystemHealth"),
    ("bridges", "BridgeStatus"),
    ("bridgevalidators", "BridgeStatus"),
    ("validatorstatus", "BridgeStatus"),
    ("miningstatus", "MinerControl"),
    ("minerstatus", "MinerControl"),
    ("mininginfo", "MinerControl"),
    ("nodestatus", "NodeInfo"),
    ("blockchaininfo", "NodeInfo"),
    ("chainstatus", "NodeInfo"),
    ("dao", "DaoGovernance"),
    ("governance", "DaoGovernance"),
    ("treasury", "DaoGovernance"),
    ("swap", "SwapOperation"),
    ("dex", "SwapOperation"),
    ("l3", "L3Query"),
    ("ncl", "L3Query"),
    ("aiquery", "L3Query"),
    ("gateway", "L3Query"),
    ("oasis", "L456Status"),
    ("freeworld", "L456Status"),
    ("issobella", "L456Status"),
    ("l456", "L456Status"),
    ("systemops", "SystemOps"),
    ("ops", "SystemOps"),
    ("serverops", "SystemOps"),
    ("defi", "DefiStatus"),
    ("staking", "DefiStatus"),
    ("backup", "BackupQuery"),
    ("backups", "BackupQuery"),
    ("database", "DatabaseInspect"),
    ("dbinspect", "DatabaseInspect"),
    ("watchdog", "WatchdogStatus"),
    ("alerts", "WatchdogStatus"),
];

fn normalize(raw: &str) -> String {
    raw.trim()
        .trim_matches('`')
        .trim_matches('"')
        .trim_matches('\'')
        .to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect()
}

fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            cur[j + 1] = (prev[j + 1] + 1).min(cur[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

fn similarity(a: &str, b: &str) -> f64 {
    let max = a.chars().count().max(b.chars().count());
    if max == 0 {
        return 1.0;
    }
    1.0 - (levenshtein(a, b) as f64 / max as f64)
}

/// Resolve a model-produced label to a canonical intent name.
pub fn resolve_intent_name(raw: &str) -> Option<&'static str> {
    let n = normalize(raw);
    if n.is_empty() {
        return None;
    }
    if let Some(c) = CANONICAL_INTENTS.iter().find(|c| normalize(c) == n) {
        return Some(c);
    }
    for (alias, target) in ALIASES {
        if n == *alias {
            return CANONICAL_INTENTS.iter().find(|c| **c == *target).copied();
        }
    }
    // Fuzzy: tolerate small typos in canonical names.
    let mut best: Option<(f64, &'static str)> = None;
    for c in CANONICAL_INTENTS {
        let score = similarity(&n, &normalize(c));
        if score >= 0.80 && best.is_none_or(|(b, _)| score > b) {
            best = Some((score, c));
        }
    }
    best.map(|(_, c)| c)
}

/// Resolve directly to an [`Intent`] variant.
pub fn resolve_intent(raw: &str) -> Option<Intent> {
    let name = resolve_intent_name(raw)?;
    Some(match name {
        "SystemHealth" => Intent::SystemHealth,
        "MinerControl" => Intent::MinerControl,
        "NodeInfo" => Intent::NodeInfo,
        "WalletQuery" => Intent::WalletQuery,
        "BridgeStatus" => Intent::BridgeStatus,
        "DaoGovernance" => Intent::DaoGovernance,
        "SwapOperation" => Intent::SwapOperation,
        "L3Query" => Intent::L3Query,
        "L456Status" => Intent::L456Status,
        "SystemOps" => Intent::SystemOps,
        "DefiStatus" => Intent::DefiStatus,
        "BackupQuery" => Intent::BackupQuery,
        "DatabaseInspect" => Intent::DatabaseInspect,
        "WatchdogStatus" => Intent::WatchdogStatus,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_names_resolve() {
        for c in CANONICAL_INTENTS {
            assert_eq!(resolve_intent_name(c), Some(c));
        }
    }

    #[test]
    fn measured_aliases_resolve() {
        // Real outputs from the 2026-12-07 smoke battery.
        assert_eq!(resolve_intent_name("AccountStatus"), Some("WalletQuery"));
        assert_eq!(resolve_intent_name("healthstatus"), Some("SystemHealth"));
        assert_eq!(
            resolve_intent_name("BridgeValidators"),
            Some("BridgeStatus")
        );
    }

    #[test]
    fn typos_fuzzy_match() {
        assert_eq!(resolve_intent_name("SystemHelth"), Some("SystemHealth"));
        assert_eq!(resolve_intent_name("MinerContol"), Some("MinerControl"));
    }

    #[test]
    fn nonsense_is_rejected() {
        assert_eq!(resolve_intent_name("Banana"), None);
        assert_eq!(resolve_intent_name(""), None);
    }

    #[test]
    fn resolves_to_enum() {
        assert_eq!(resolve_intent("AccountStatus"), Some(Intent::WalletQuery));
        assert_eq!(resolve_intent("L3Query"), Some(Intent::L3Query));
        assert_eq!(resolve_intent("nonsense"), None);
    }
}
