//! Read-only budget view for the DAO treasury.
//!
//! The number that matters is not a static "pool" constant but:
//!
//! `live L1 balance − reserved multisig ops − planned proposals`.
//!
//! Spent operations are shown separately (they are already reflected in the
//! live balance). Everything is computed from proposals + `treasury_ops`;
//! nothing here moves funds.

use std::collections::BTreeMap;

use crate::db::TreasuryOpRow;
use crate::proposal::{Proposal, ProposalStatus, ProposalType};
use crate::treasury::TreasuryOperation;

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct BudgetLine {
    pub category: String,
    pub planned_atomic: String,
    pub reserved_atomic: String,
    pub spent_atomic: String,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct BudgetSummary {
    pub live_balance_atomic: String,
    pub planned_atomic: String,
    pub reserved_atomic: String,
    pub spent_atomic: String,
    pub remaining_atomic: String,
    /// Golden Egg prizes are funded from the dedicated OASIS premine slots
    /// 1–3, not from the DAO treasury. Reported separately so they never
    /// inflate treasury spending or the overcommitment flag.
    pub golden_egg_premine_atomic: String,
    pub overcommitted: bool,
    pub proposal_count: usize,
    pub operation_count: usize,
    pub by_category: Vec<BudgetLine>,
}

fn proposal_amount(proposal: &Proposal) -> Option<(&'static str, u64)> {
    match &proposal.proposal_type {
        ProposalType::Treasury { amount, .. } => Some(("treasury", *amount)),
        ProposalType::Grant { amount, .. } => Some(("grant", *amount)),
        ProposalType::Humanitarian { amount, .. } => Some(("humanitarian", *amount)),
        _ => None,
    }
}

fn operation_amount(row: &TreasuryOpRow) -> Option<(&'static str, u64, bool)> {
    let operation: TreasuryOperation = serde_json::from_str(&row.operation).ok()?;
    match operation {
        TreasuryOperation::Spend { amount, .. } => Some(("treasury", amount, false)),
        TreasuryOperation::HumanitarianGrant { amount, .. } => {
            Some(("humanitarian", amount, false))
        }
        TreasuryOperation::Rebalance { amount, .. } => Some(("rebalance", amount, false)),
        // Winner pool is funded from the dedicated OASIS premine slots 1–3
        // (D-086), so this operation must not consume DAO treasury budget.
        TreasuryOperation::GoldenEggPrize { amount, .. } => {
            Some(("golden_egg_premine", amount, true))
        }
    }
}

fn add(line: &mut BudgetLine, field: &str, amount: u64) {
    let current = match field {
        "planned" => &mut line.planned_atomic,
        "reserved" => &mut line.reserved_atomic,
        "spent" => &mut line.spent_atomic,
        _ => return,
    };
    let value: u128 = current.parse().unwrap_or(0);
    *current = (value + amount as u128).to_string();
}

/// Aggregate the budget from the live DAO state.
pub fn compute_budget(
    proposals: &[Proposal],
    operations: &[TreasuryOpRow],
    live_balance: u128,
) -> BudgetSummary {
    let mut planned: u128 = 0;
    let mut reserved: u128 = 0;
    let mut spent: u128 = 0;
    let mut golden_egg_premine: u128 = 0;
    let mut by_category: BTreeMap<&'static str, BudgetLine> = BTreeMap::new();

    for proposal in proposals {
        let Some((category, amount)) = proposal_amount(proposal) else {
            continue;
        };
        let is_planned = matches!(
            proposal.status,
            ProposalStatus::Active | ProposalStatus::Passed | ProposalStatus::Timelocked
        );
        if !is_planned {
            continue;
        }
        planned += amount as u128;
        let line = by_category.entry(category).or_insert_with(|| BudgetLine {
            category: category.to_string(),
            ..BudgetLine::default()
        });
        add(line, "planned", amount);
    }

    for operation in operations {
        let Some((category, amount, premine)) = operation_amount(operation) else {
            continue;
        };
        let line = by_category.entry(category).or_insert_with(|| BudgetLine {
            category: category.to_string(),
            ..BudgetLine::default()
        });
        match operation.status.as_str() {
            "pending" | "signed" | "awaiting_broadcast" => {
                if premine {
                    golden_egg_premine += amount as u128;
                } else {
                    reserved += amount as u128;
                }
                add(line, "reserved", amount);
            }
            "executed" => {
                if premine {
                    golden_egg_premine += amount as u128;
                } else {
                    spent += amount as u128;
                }
                add(line, "spent", amount);
            }
            _ => {}
        }
    }

    let committed = planned.saturating_add(reserved);
    let overcommitted = committed > live_balance;
    let remaining = live_balance.saturating_sub(committed);

    BudgetSummary {
        live_balance_atomic: live_balance.to_string(),
        planned_atomic: planned.to_string(),
        reserved_atomic: reserved.to_string(),
        spent_atomic: spent.to_string(),
        remaining_atomic: remaining.to_string(),
        golden_egg_premine_atomic: golden_egg_premine.to_string(),
        overcommitted,
        proposal_count: proposals.len(),
        operation_count: operations.len(),
        by_category: by_category.into_values().collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proposal::ProposalType;
    use chrono::Utc;

    fn proposal(id: u64, status: ProposalStatus, amount: u64) -> Proposal {
        let mut p = Proposal::new(
            id,
            "test".into(),
            "test".into(),
            ProposalType::Treasury {
                recipient: "zion1recipient".into(),
                amount,
                purpose: "test".into(),
            },
            "zion1proposer".into(),
            0,
            1,
        );
        p.status = status;
        p
    }

    fn op(status: &str, amount: u64) -> TreasuryOpRow {
        TreasuryOpRow {
            op_id: format!("op-{status}-{amount}"),
            proposal_id: Some(1),
            operation: serde_json::to_string(&TreasuryOperation::Spend {
                recipient: "zion1recipient".into(),
                amount,
                purpose: "test".into(),
                proposal_id: 1,
            })
            .unwrap(),
            submitted_by: "zion1guardian".into(),
            status: status.into(),
            created_at: Utc::now().to_rfc3339(),
            executed_at: None,
            unsigned_tx: None,
            signing_hash: None,
            tx_id: None,
        }
    }

    fn golden_egg_op(status: &str, amount: u64) -> TreasuryOpRow {
        TreasuryOpRow {
            op_id: format!("op-golden-{status}-{amount}"),
            proposal_id: Some(2),
            operation: serde_json::to_string(&TreasuryOperation::GoldenEggPrize {
                place: 1,
                recipient: "zion1winner".into(),
                amount,
                proposal_id: 2,
            })
            .unwrap(),
            submitted_by: "zion1guardian".into(),
            status: status.into(),
            created_at: Utc::now().to_rfc3339(),
            executed_at: None,
            unsigned_tx: None,
            signing_hash: None,
            tx_id: None,
        }
    }

    #[test]
    fn planned_reserved_spent_and_remaining_are_separate() {
        let summary = compute_budget(
            &[
                proposal(1, ProposalStatus::Active, 100),
                proposal(2, ProposalStatus::Executed, 50),
                proposal(3, ProposalStatus::Failed, 999),
            ],
            &[op("pending", 30), op("executed", 50)],
            200,
        );
        assert_eq!(summary.planned_atomic, "100");
        assert_eq!(summary.reserved_atomic, "30");
        assert_eq!(summary.spent_atomic, "50");
        assert_eq!(summary.remaining_atomic, "70");
        assert!(!summary.overcommitted);
    }

    #[test]
    fn overcommit_is_visible() {
        let summary = compute_budget(
            &[proposal(1, ProposalStatus::Active, 200)],
            &[op("signed", 50)],
            100,
        );
        assert_eq!(summary.remaining_atomic, "0");
        assert!(summary.overcommitted);
    }

    #[test]
    fn golden_egg_prizes_are_premine_not_treasury() {
        let summary = compute_budget(
            &[proposal(1, ProposalStatus::Active, 100)],
            &[
                op("pending", 30),
                golden_egg_op("pending", 500),
                golden_egg_op("executed", 1_000),
            ],
            200,
        );
        // DAO treasury totals only; Golden Egg must not consume or overcommit it.
        assert_eq!(summary.planned_atomic, "100");
        assert_eq!(summary.reserved_atomic, "30");
        assert_eq!(summary.spent_atomic, "0");
        assert_eq!(summary.remaining_atomic, "70");
        assert!(!summary.overcommitted);
        // Premine commitment is visible, but separately.
        assert_eq!(summary.golden_egg_premine_atomic, "1500");
        let line = summary
            .by_category
            .iter()
            .find(|line| line.category == "golden_egg_premine")
            .unwrap();
        assert_eq!(line.reserved_atomic, "500");
        assert_eq!(line.spent_atomic, "1000");
    }

    #[test]
    fn by_category_keeps_planned_and_spent_apart() {
        let summary = compute_budget(
            &[proposal(1, ProposalStatus::Active, 100)],
            &[op("executed", 40)],
            500,
        );
        let treasury = summary
            .by_category
            .iter()
            .find(|line| line.category == "treasury")
            .unwrap();
        assert_eq!(treasury.planned_atomic, "100");
        assert_eq!(treasury.spent_atomic, "40");
    }
}
