//! Read-only voting-weight simulation.
//!
//! Recomputes the *same* recorded votes under alternative weight models so
//! governance changes can be compared before they are enacted. It never
//! mutates proposals or votes and never signs anything.
//!
//! Models implemented now:
//! - `token` — current stake-weighted result (baseline),
//! - `equal` — one address, one vote,
//! - `capped_1pct` — each address capped at 1 % of circulating supply.
//!
//! The 70/15/10/5 class model needs a voter-class registry; until that exists
//! it is explicitly **not** computed (see `DAO-MANDATES.md`).

use std::collections::BTreeMap;

use serde::Serialize;

use crate::proposal::{Proposal, ProposalStatus};
use crate::types::VoteChoice;
use crate::voting::Vote;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WeightModel {
    Token,
    Equal,
    Capped1Pct,
}

impl WeightModel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Token => "token",
            Self::Equal => "equal",
            Self::Capped1Pct => "capped_1pct",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ModelOutcome {
    pub model: &'static str,
    pub yes: u64,
    pub no: u64,
    pub abstain: u64,
    pub total: u64,
    pub quorum_required: u64,
    pub quorum_met: bool,
    pub would_pass: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProposalSimulation {
    pub proposal_id: u64,
    pub title: String,
    pub status: String,
    pub is_election: bool,
    pub current: ModelOutcome,
    pub models: Vec<ModelOutcome>,
    /// True when at least one alternative model changes the pass/fail result.
    pub outcome_changes: bool,
}

fn outcome(model: WeightModel, votes: &[Vote], quorum_required: u64) -> ModelOutcome {
    let cap = 0; // set by caller for capped model via `outcome_with_cap`
    outcome_with_cap(model, votes, quorum_required, cap)
}

fn outcome_with_cap(
    model: WeightModel,
    votes: &[Vote],
    quorum_required: u64,
    cap: u64,
) -> ModelOutcome {
    let mut yes = 0u64;
    let mut no = 0u64;
    let mut abstain = 0u64;
    for vote in votes {
        let weight = match model {
            WeightModel::Token => vote.weight,
            WeightModel::Equal => 1,
            WeightModel::Capped1Pct => {
                if cap > 0 {
                    vote.weight.min(cap)
                } else {
                    vote.weight
                }
            }
        };
        match &vote.choice {
            VoteChoice::Yes => yes = yes.saturating_add(weight),
            VoteChoice::No => no = no.saturating_add(weight),
            VoteChoice::Abstain => abstain = abstain.saturating_add(weight),
            VoteChoice::Candidate(_) => yes = yes.saturating_add(weight),
        }
    }
    let total = yes.saturating_add(no).saturating_add(abstain);
    let quorum_met = total >= quorum_required;
    ModelOutcome {
        model: model.as_str(),
        yes,
        no,
        abstain,
        total,
        quorum_required,
        quorum_met,
        would_pass: quorum_met && yes > no,
    }
}

/// Simulate the recorded votes of the given proposals.
///
/// `votes_by_proposal` is keyed by proposal id; missing ids mean no votes.
/// Only proposals that are not Draft/Cancelled/Expired are included.
pub fn simulate(
    proposals: &[Proposal],
    votes_by_proposal: &BTreeMap<u64, Vec<Vote>>,
    circulating_supply: u64,
    quorum_floor: f64,
) -> Vec<ProposalSimulation> {
    let cap = circulating_supply / 100;
    let mut out = Vec::new();
    for proposal in proposals {
        if matches!(
            proposal.status,
            ProposalStatus::Draft | ProposalStatus::Cancelled | ProposalStatus::Expired
        ) {
            continue;
        }
        let empty = Vec::new();
        let votes = votes_by_proposal.get(&proposal.id).unwrap_or(&empty);
        let required_percent = proposal
            .proposal_type
            .required_quorum_percent_or(quorum_floor);
        let quorum_required = (circulating_supply as f64 * required_percent / 100.0) as u64;
        let current = outcome(WeightModel::Token, votes, quorum_required);
        let models = vec![
            outcome(WeightModel::Token, votes, quorum_required),
            outcome(WeightModel::Equal, votes, quorum_required),
            outcome_with_cap(WeightModel::Capped1Pct, votes, quorum_required, cap),
        ];
        let outcome_changes = models
            .iter()
            .any(|model| model.would_pass != current.would_pass);
        out.push(ProposalSimulation {
            proposal_id: proposal.id,
            title: proposal.title.clone(),
            status: format!("{:?}", proposal.status).to_lowercase(),
            is_election: matches!(
                &proposal.proposal_type,
                crate::proposal::ProposalType::ParliamentaryElection { .. }
            ),
            current,
            models,
            outcome_changes,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proposal::ProposalType;
    use chrono::Utc;

    fn proposal(id: u64, yes: u64, no: u64) -> Proposal {
        let mut p = Proposal::new(
            id,
            "Test".into(),
            "Desc".into(),
            ProposalType::Parameter {
                parameter_name: "quorum_percent".into(),
                current_value: "10".into(),
                proposed_value: "15".into(),
            },
            "zion1p".into(),
            2_000_000_000_000,
            100,
        );
        p.votes_for = yes;
        p.votes_against = no;
        p
    }

    fn vote(voter: &str, choice: VoteChoice, weight: u64) -> Vote {
        Vote {
            proposal_id: 1,
            voter: voter.into(),
            choice,
            weight,
            tx_hash: None,
            voted_at: Utc::now(),
        }
    }

    #[test]
    fn equal_model_removes_whale_dominance() {
        let p = proposal(1, 900, 100);
        let mut votes = BTreeMap::new();
        votes.insert(
            1,
            vec![
                vote("zion1whale", VoteChoice::Yes, 900),
                vote("zion1a", VoteChoice::No, 100),
            ],
        );
        let sim = simulate(&[p], &votes, 10_000, 10.0);
        let current = &sim[0].current;
        let equal = sim[0].models.iter().find(|m| m.model == "equal").unwrap();
        assert!(current.would_pass);
        assert!(!equal.would_pass);
        assert!(sim[0].outcome_changes);
    }

    #[test]
    fn cap_limits_a_single_address() {
        let p = proposal(1, 900, 0);
        let mut votes = BTreeMap::new();
        votes.insert(1, vec![vote("zion1whale", VoteChoice::Yes, 900)]);
        let sim = simulate(&[p], &votes, 1_000, 10.0);
        let capped = sim[0]
            .models
            .iter()
            .find(|m| m.model == "capped_1pct")
            .unwrap();
        assert_eq!(capped.yes, 10);
        assert_eq!(capped.quorum_required, 100);
    }

    #[test]
    fn zero_participation_fails_quorum() {
        let p = proposal(1, 0, 0);
        let sim = simulate(&[p], &BTreeMap::new(), 1_000, 10.0);
        assert!(!sim[0].current.quorum_met);
        assert!(!sim[0].current.would_pass);
    }

    #[test]
    fn cancelled_and_draft_are_skipped() {
        let mut p = proposal(1, 0, 0);
        p.status = ProposalStatus::Cancelled;
        let sim = simulate(&[p], &BTreeMap::new(), 1_000, 10.0);
        assert!(sim.is_empty());
    }
}
