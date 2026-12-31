//! # 🛡️ Dharma Policy Manifest (N3-3)
//!
//! Declarative action policy for L3/Maestro. Replaces the scattered keyword
//! filters (`DharmaValidator`, `ConsciousnessOath`) and the binary
//! `Tool::requires_approval` flag with a single auditable manifest:
//!
//! - **[`ActionClass`]** — every tool/intent maps to a risk tier:
//!   `ReadOnly` (auto-allow), `Mutating` (human approval required),
//!   `Forbidden` (never autonomous).
//! - **[`PolicyManifest`]** — explicit per-tool table with reasons; unknown
//!   tools fail closed (`Deny`). Built-in default covers the whole v2.4
//!   registry; `ZION_DHARMA_POLICY_PATH` / `ZION_DHARMA_POLICY_JSON` merge
//!   operator overrides on top.
//! - **[`ApprovalStore`]** — per-request human-approval gate: a plan that
//!   needs approval is stored as [`PendingApproval`] bound to a SHA-256
//!   fingerprint of its exact action set; a human approves/denies it via
//!   the API and execution is single-use.
//!
//! Money paths (bridge transfers, payouts) are NOT tools in this registry —
//! they stay behind `orchestrator.rs` limits and are out of scope here.

use crate::planner::ExecutionPlan;
use crate::tool_registry::{all_tools, Intent};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{BufRead, Write as _};
use std::path::{Path, PathBuf};
use uuid::Uuid;

// ============================================================================
// Action classes & decisions
// ============================================================================

/// Risk tier of an action type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionClass {
    /// Queries, probes, status, lists — safe to run autonomously.
    ReadOnly,
    /// Changes state or consumes significant resources — needs human approval.
    Mutating,
    /// Never allowed for autonomous execution (money movement, destruction).
    Forbidden,
}

impl ActionClass {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::Mutating => "mutating",
            Self::Forbidden => "forbidden",
        }
    }
}

/// Outcome of evaluating one action against the manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum PolicyDecision {
    /// May execute without further gates.
    Allow { class: ActionClass },
    /// May execute only with a granted human approval.
    RequireApproval { class: ActionClass, reason: String },
    /// Must not execute — unknown or explicitly forbidden.
    Deny { reason: String },
}

impl PolicyDecision {
    pub fn needs_approval(&self) -> bool {
        matches!(self, Self::RequireApproval { .. })
    }
    pub fn is_denied(&self) -> bool {
        matches!(self, Self::Deny { .. })
    }
}

// ============================================================================
// Manifest
// ============================================================================

/// One manifest rule: tool name → class + human-readable reason.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PolicyRule {
    pub class: ActionClass,
    #[serde(default)]
    pub reason: String,
}

/// Declarative policy: tool name → rule. Missing entries deny (fail-closed).
#[derive(Debug, Clone, Default)]
pub struct PolicyManifest {
    rules: HashMap<String, PolicyRule>,
}

fn rule(class: ActionClass, reason: &str) -> PolicyRule {
    PolicyRule {
        class,
        reason: reason.to_string(),
    }
}

impl PolicyManifest {
    /// Built-in manifest covering every tool in [`all_tools`].
    ///
    /// `Mutating` is intentionally a superset of `Tool::requires_approval`:
    /// `zion_miner_benchmark` loads GPU/CPU heavily and was previously
    /// unflagged — the manifest is stricter on purpose.
    pub fn builtin() -> Self {
        use ActionClass::*;
        let mut m = Self::default();

        // ── Mutating: state changes / heavy load ────────────────────────
        for (name, why) in [
            ("zion_node_ctrl", "node control: restart/param changes"),
            ("zion_miner_ctrl", "miner control: start/stop/reconfigure"),
            (
                "zion_miner_benchmark",
                "benchmark saturates GPU/CPU — heavy load",
            ),
            ("zion_wallet_ops", "wallet operations — money-adjacent"),
            ("zion_dao_vote", "governance vote — reputation-affecting"),
            ("zion_swap_execute", "executes swap — moves funds"),
            ("zion_ncl_submit_job", "submits paid compute job"),
            ("docker_restart_container", "restarts a container"),
            ("backup_trigger", "triggers a backup run"),
            ("watchdog_run", "triggers watchdog actions"),
            ("nginx_reload", "reloads nginx config"),
        ] {
            m.rules.insert(name.to_string(), rule(Mutating, why));
        }

        // ── ReadOnly: everything else in the registry ───────────────────
        for t in all_tools() {
            m.rules.entry(t.name.to_string()).or_insert_with(|| {
                rule(ReadOnly, "read-only query/probe/status — no state change")
            });
        }
        m
    }

    /// Load manifest: built-in rules + optional operator overrides merged on
    /// top. Override sources (first match wins):
    /// `ZION_DHARMA_POLICY_PATH` (JSON file) then `ZION_DHARMA_POLICY_JSON`
    /// (inline JSON). Override format:
    /// `{"rules": {"<tool>": {"class": "mutating|read_only|forbidden", "reason": "…"}}}`
    pub fn from_env() -> Self {
        let mut m = Self::builtin();
        let raw = std::env::var("ZION_DHARMA_POLICY_PATH")
            .ok()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .or_else(|| std::env::var("ZION_DHARMA_POLICY_JSON").ok());
        if let Some(text) = raw {
            match Self::merge_json(&mut m, &text) {
                Ok(()) => tracing::info!("dharma policy: operator overrides applied"),
                Err(e) => tracing::warn!("dharma policy override ignored: {e}"),
            }
        }
        m
    }

    fn merge_json(&mut self, text: &str) -> Result<(), String> {
        #[derive(Deserialize)]
        struct Override {
            #[serde(default)]
            rules: HashMap<String, PolicyRule>,
        }
        let o: Override = serde_json::from_str(text).map_err(|e| e.to_string())?;
        for (name, r) in o.rules {
            self.rules.insert(name, r);
        }
        Ok(())
    }

    /// Evaluate a single tool. Unknown names deny — fail closed.
    pub fn evaluate_tool(&self, name: &str) -> PolicyDecision {
        match self.rules.get(name) {
            Some(r) => match r.class {
                ActionClass::ReadOnly => PolicyDecision::Allow {
                    class: ActionClass::ReadOnly,
                },
                ActionClass::Mutating => PolicyDecision::RequireApproval {
                    class: ActionClass::Mutating,
                    reason: r.reason.clone(),
                },
                ActionClass::Forbidden => PolicyDecision::Deny {
                    reason: format!("forbidden by policy: {}", r.reason),
                },
            },
            None => PolicyDecision::Deny {
                reason: format!("tool '{name}' not in policy manifest"),
            },
        }
    }

    /// Coarse intent-level class — advisory pre-plan gate. The tool-level
    /// evaluation in [`Self::evaluate_plan`] is authoritative.
    pub fn evaluate_intent(&self, intent: &Intent) -> ActionClass {
        use Intent::*;
        match intent {
            MinerControl | DaoGovernance | SwapOperation | SystemOps => ActionClass::Mutating,
            _ => ActionClass::ReadOnly,
        }
    }

    /// Evaluate every step of a plan; returns per-step decisions.
    pub fn evaluate_plan(&self, plan: &ExecutionPlan) -> PlanPolicy {
        let mut steps = Vec::with_capacity(plan.steps.len());
        for s in &plan.steps {
            // Worst decision across the step's tools wins.
            let mut decision = PolicyDecision::Allow {
                class: ActionClass::ReadOnly,
            };
            let mut worst_rank = 0u8; // 0 allow, 1 approval, 2 deny
            for tool in &s.tool_names {
                let d = self.evaluate_tool(tool);
                let rank = match d {
                    PolicyDecision::Allow { .. } => 0,
                    PolicyDecision::RequireApproval { .. } => 1,
                    PolicyDecision::Deny { .. } => 2,
                };
                if rank > worst_rank {
                    worst_rank = rank;
                    decision = d;
                }
            }
            steps.push(StepPolicy {
                step_id: s.id,
                description: s.description.clone(),
                decision,
            });
        }
        PlanPolicy {
            needs_approval: steps.iter().any(|s| s.decision.needs_approval()),
            denied: steps.iter().any(|s| s.decision.is_denied()),
            steps,
        }
    }

    /// Manifest snapshot for `/v2/policy` — counts + full table.
    pub fn describe(&self) -> ManifestInfo {
        let mut counts = [0usize; 3];
        let mut rules: Vec<RuleInfo> = self
            .rules
            .iter()
            .map(|(name, r)| {
                counts[r.class as usize] += 1;
                RuleInfo {
                    tool: name.clone(),
                    class: r.class.as_str().to_string(),
                    reason: r.reason.clone(),
                }
            })
            .collect();
        rules.sort_by(|a, b| a.tool.cmp(&b.tool));
        ManifestInfo {
            read_only: counts[ActionClass::ReadOnly as usize],
            mutating: counts[ActionClass::Mutating as usize],
            forbidden: counts[ActionClass::Forbidden as usize],
            rules,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct RuleInfo {
    pub tool: String,
    pub class: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ManifestInfo {
    pub read_only: usize,
    pub mutating: usize,
    pub forbidden: usize,
    pub rules: Vec<RuleInfo>,
}

/// Per-step policy outcome inside a [`PlanPolicy`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StepPolicy {
    pub step_id: u32,
    pub description: String,
    pub decision: PolicyDecision,
}

/// Whole-plan policy outcome.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanPolicy {
    pub needs_approval: bool,
    pub denied: bool,
    pub steps: Vec<StepPolicy>,
}

// ============================================================================
// Human-approval gate
// ============================================================================

/// Lifecycle of a pending approval request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalStatus {
    Pending,
    Approved,
    Denied,
    /// Claimed for execution — single-use, never returns to Approved.
    Executed,
    Expired,
}

/// A plan awaiting (or having received) a human decision.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingApproval {
    pub id: Uuid,
    /// SHA-256 fingerprint binding this approval to the exact action set.
    pub fingerprint: String,
    pub plan: ExecutionPlan,
    pub policy: PlanPolicy,
    pub status: ApprovalStatus,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub decided_at: Option<DateTime<Utc>>,
}

/// Deterministic fingerprint of a plan's action content — intent, user input
/// and every step's tools/dependencies/approval flag. Re-planning the same
/// request yields the same fingerprint; any plan change invalidates it.
pub fn plan_fingerprint(plan: &ExecutionPlan) -> String {
    let mut steps: Vec<String> = plan
        .steps
        .iter()
        .map(|s| {
            let mut tools = s.tool_names.clone();
            tools.sort();
            let mut deps = s.depends_on.clone();
            deps.sort();
            format!(
                "{}:{}:{}:{}",
                s.id,
                tools.join(","),
                deps.iter()
                    .map(|d| d.to_string())
                    .collect::<Vec<_>>()
                    .join(","),
                s.requires_approval
            )
        })
        .collect();
    steps.sort();
    let canonical = format!(
        "intent={:?}|input={}|steps={}",
        plan.intent,
        plan.user_input,
        steps.join("|")
    );
    let mut h = Sha256::new();
    h.update(canonical.as_bytes());
    hex::encode(h.finalize())
}

/// Human-approval queue with an optional append-only JSONL journal.
///
/// Without a journal the store is in-memory (tests, dry runs). With
/// [`ApprovalStore::with_journal`] every state transition is appended as one
/// JSON line and replayed on startup, so a restart no longer loses pending
/// approvals. Replay is idempotent: the last snapshot per approval id wins.
#[derive(Debug)]
pub struct ApprovalStore {
    inner: HashMap<Uuid, PendingApproval>,
    ttl: Duration,
    journal: Option<PathBuf>,
}

impl ApprovalStore {
    pub fn new(ttl_hours: i64) -> Self {
        Self {
            inner: HashMap::new(),
            ttl: Duration::hours(ttl_hours),
            journal: None,
        }
    }

    /// Durable store: replays `path` (if present) and appends every transition.
    /// Returns `(store, replayed_records)`. Malformed lines are skipped with a
    /// warning — a torn write must not make the whole queue unreadable.
    pub fn with_journal(ttl_hours: i64, path: impl Into<PathBuf>) -> (Self, usize) {
        let path = path.into();
        let mut store = Self {
            inner: HashMap::new(),
            ttl: Duration::hours(ttl_hours),
            journal: Some(path.clone()),
        };
        let replayed = store.replay_from(&path);
        (store, replayed)
    }

    /// Path of the journal, if this store is durable.
    pub fn journal_path(&self) -> Option<&Path> {
        self.journal.as_deref()
    }

    fn replay_from(&mut self, path: &Path) -> usize {
        let file = match std::fs::File::open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return 0,
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "approval journal: cannot open");
                return 0;
            }
        };
        let mut replayed = 0usize;
        for line in std::io::BufReader::new(file).lines() {
            let line = match line {
                Ok(l) => l,
                Err(e) => {
                    tracing::warn!(error = %e, "approval journal: unreadable line");
                    continue;
                }
            };
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<PendingApproval>(&line) {
                Ok(pa) => {
                    replayed += 1;
                    self.inner.insert(pa.id, pa);
                }
                Err(e) => tracing::warn!(error = %e, "approval journal: skipping malformed line"),
            }
        }
        // Stale pendings must not come back as actionable after downtime.
        let now = Utc::now();
        for pa in self.inner.values_mut() {
            if pa.status == ApprovalStatus::Pending && now > pa.expires_at {
                pa.status = ApprovalStatus::Expired;
            }
        }
        if replayed > 0 {
            tracing::info!(records = replayed, "approval journal replayed");
        }
        replayed
    }

    fn append(&self, pa: &PendingApproval) {
        let Some(path) = &self.journal else {
            return;
        };
        if let Some(dir) = path.parent() {
            if !dir.as_os_str().is_empty() {
                if let Err(e) = std::fs::create_dir_all(dir) {
                    tracing::warn!(path = %dir.display(), error = %e, "approval journal: cannot create dir");
                    return;
                }
            }
        }
        let line = match serde_json::to_string(pa) {
            Ok(l) => l,
            Err(e) => {
                tracing::warn!(error = %e, "approval journal: cannot serialize");
                return;
            }
        };
        let result = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .and_then(|mut f| writeln!(f, "{}", line));
        if let Err(e) = result {
            tracing::warn!(path = %path.display(), error = %e, "approval journal: append failed");
        }
    }

    /// Register a plan for approval. Caller must have verified via
    /// [`PolicyManifest::evaluate_plan`] that it actually needs approval.
    /// Bounded: expired entries are purged and the oldest pending request
    /// is evicted when the store is full — spam cannot grow memory.
    pub fn create(&mut self, plan: ExecutionPlan, policy: PlanPolicy) -> PendingApproval {
        let now = Utc::now();
        self.inner
            .retain(|_, pa| !(pa.status == ApprovalStatus::Pending && now > pa.expires_at));
        const MAX_PENDING: usize = 128;
        let pending = self
            .inner
            .values()
            .filter(|pa| pa.status == ApprovalStatus::Pending)
            .count();
        if pending >= MAX_PENDING {
            if let Some(oldest) = self
                .inner
                .values()
                .filter(|pa| pa.status == ApprovalStatus::Pending)
                .min_by_key(|pa| pa.created_at)
                .map(|pa| pa.id)
            {
                self.inner.remove(&oldest);
            }
        }
        let pa = PendingApproval {
            id: Uuid::new_v4(),
            fingerprint: plan_fingerprint(&plan),
            plan,
            policy,
            status: ApprovalStatus::Pending,
            created_at: now,
            expires_at: now + self.ttl,
            decided_at: None,
        };
        self.inner.insert(pa.id, pa.clone());
        self.append(&pa);
        pa
    }

    /// Fetch with lazy expiry — pending past `expires_at` becomes `Expired`.
    pub fn get(&mut self, id: Uuid) -> Option<PendingApproval> {
        let expired = {
            let pa = self.inner.get_mut(&id)?;
            if pa.status == ApprovalStatus::Pending && Utc::now() > pa.expires_at {
                pa.status = ApprovalStatus::Expired;
                Some(pa.clone())
            } else {
                None
            }
        };
        if let Some(pa) = expired {
            self.append(&pa);
        }
        self.inner.get(&id).cloned()
    }

    pub fn list(&mut self) -> Vec<PendingApproval> {
        // Expire stale entries first.
        let now = Utc::now();
        let mut expired: Vec<PendingApproval> = Vec::new();
        for pa in self.inner.values_mut() {
            if pa.status == ApprovalStatus::Pending && now > pa.expires_at {
                pa.status = ApprovalStatus::Expired;
                expired.push(pa.clone());
            }
        }
        for pa in &expired {
            self.append(pa);
        }
        let mut v: Vec<PendingApproval> = self.inner.values().cloned().collect();
        v.sort_by_key(|p| p.created_at);
        v
    }

    /// Approve a pending request. Returns false if not pending/expired.
    pub fn approve(&mut self, id: Uuid) -> bool {
        self.decide(id, ApprovalStatus::Approved)
    }

    /// Deny a pending request. Returns false if not pending/expired.
    pub fn deny(&mut self, id: Uuid) -> bool {
        self.decide(id, ApprovalStatus::Denied)
    }

    fn decide(&mut self, id: Uuid, status: ApprovalStatus) -> bool {
        let Some(pa) = self.get(id) else {
            return false;
        };
        if pa.status != ApprovalStatus::Pending {
            return false;
        }
        let snapshot = match self.inner.get_mut(&id) {
            Some(slot) => {
                slot.status = status;
                slot.decided_at = Some(Utc::now());
                slot.clone()
            }
            None => return false,
        };
        self.append(&snapshot);
        true
    }

    /// Claim an approved request for execution — transitions to `Executed`
    /// BEFORE the caller runs the plan, so a failed run cannot be replayed.
    pub fn claim_for_execution(&mut self, id: Uuid) -> Option<PendingApproval> {
        let pa = self.get(id)?;
        if pa.status != ApprovalStatus::Approved {
            return None;
        }
        let snapshot = {
            let slot = self.inner.get_mut(&id)?;
            slot.status = ApprovalStatus::Executed;
            slot.decided_at = Some(Utc::now());
            slot.clone()
        };
        self.append(&snapshot);
        Some(pa)
    }
}

impl Default for ApprovalStore {
    fn default() -> Self {
        Self::new(24)
    }
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::planner::PlanStep;
    use crate::tool_registry::{Intent, SubAgent};

    fn plan_with(tools: &[&str], approval: bool) -> ExecutionPlan {
        let mut step = PlanStep::new(1, "step", SubAgent::DockerHealth).with_tools(tools);
        step.requires_approval = approval;
        ExecutionPlan {
            id: Uuid::new_v4(),
            intent: Intent::SystemHealth,
            user_input: "test".into(),
            steps: vec![step],
            created_at: Utc::now(),
            estimated_duration_s: 1,
        }
    }

    #[test]
    fn manifest_covers_every_registry_tool() {
        let m = PolicyManifest::builtin();
        for t in all_tools() {
            let d = m.evaluate_tool(t.name);
            assert!(
                !d.is_denied(),
                "tool {} missing from manifest → denied",
                t.name
            );
        }
    }

    #[test]
    fn mutating_set_is_superset_of_requires_approval() {
        let m = PolicyManifest::builtin();
        for t in all_tools() {
            let d = m.evaluate_tool(t.name);
            if t.requires_approval {
                assert!(
                    d.needs_approval(),
                    "{} flagged requires_approval but manifest allows",
                    t.name
                );
            }
        }
        // benchmark is manifest-stricter than the old bool flag
        assert!(m.evaluate_tool("zion_miner_benchmark").needs_approval());
    }

    #[test]
    fn unknown_tool_denies() {
        let m = PolicyManifest::builtin();
        assert!(m.evaluate_tool("nonexistent_tool").is_denied());
    }

    #[test]
    fn forbidden_override_denies() {
        let mut m = PolicyManifest::builtin();
        m.merge_json(
            r#"{"rules":{"zion_rpc_getblockcount":{"class":"forbidden","reason":"test"}}}"#,
        )
        .unwrap();
        assert!(m.evaluate_tool("zion_rpc_getblockcount").is_denied());
        // other tools unaffected
        assert!(!m.evaluate_tool("zion_pool_stats").needs_approval());
    }

    #[test]
    fn evaluate_plan_flags_mixed_steps() {
        let m = PolicyManifest::builtin();
        let mut p = plan_with(&["zion_rpc_getblockcount"], false);
        p.steps.push(
            PlanStep::new(2, "mut", SubAgent::DockerHealth)
                .with_tools(&["nginx_reload"])
                .requires_approval(),
        );
        let pol = m.evaluate_plan(&p);
        assert!(pol.needs_approval);
        assert!(!pol.denied);
        assert_eq!(pol.steps.len(), 2);
    }

    #[test]
    fn fingerprint_stable_and_sensitive() {
        let p1 = plan_with(&["nginx_reload"], true);
        let p2 = plan_with(&["nginx_reload"], true);
        assert_eq!(plan_fingerprint(&p1), plan_fingerprint(&p2));
        let p3 = plan_with(&["docker_restart_container"], true);
        assert_ne!(plan_fingerprint(&p1), plan_fingerprint(&p3));
    }

    #[test]
    fn approval_lifecycle_single_use() {
        let mut store = ApprovalStore::new(1);
        let p = plan_with(&["nginx_reload"], true);
        let pa = store.create(
            p,
            PlanPolicy {
                needs_approval: true,
                denied: false,
                steps: vec![],
            },
        );
        assert_eq!(pa.status, ApprovalStatus::Pending);
        assert!(store.approve(pa.id));
        // second approve fails — already decided
        assert!(!store.approve(pa.id));
        // claim once
        let claimed = store.claim_for_execution(pa.id).unwrap();
        assert_eq!(claimed.status, ApprovalStatus::Approved);
        // replay impossible
        assert!(store.claim_for_execution(pa.id).is_none());
    }

    #[test]
    fn deny_blocks_execution() {
        let mut store = ApprovalStore::new(1);
        let pa = store.create(
            plan_with(&["nginx_reload"], true),
            PlanPolicy {
                needs_approval: true,
                denied: false,
                steps: vec![],
            },
        );
        assert!(store.deny(pa.id));
        assert!(store.claim_for_execution(pa.id).is_none());
    }

    #[test]
    fn intent_classes() {
        let m = PolicyManifest::builtin();
        assert_eq!(m.evaluate_intent(&Intent::SystemOps), ActionClass::Mutating);
        assert_eq!(
            m.evaluate_intent(&Intent::SystemHealth),
            ActionClass::ReadOnly
        );
        assert_eq!(m.evaluate_intent(&Intent::NodeInfo), ActionClass::ReadOnly);
    }

    // ------------------------------------------------------------------
    // A4 — approvals survive a restart (append-only JSONL replay)
    // ------------------------------------------------------------------

    fn temp_journal(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "zion-ai-native-approvals-{}-{}",
            tag,
            Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("approvals.jsonl")
    }

    fn plan_policy() -> PlanPolicy {
        PlanPolicy {
            needs_approval: true,
            denied: false,
            steps: vec![],
        }
    }

    #[test]
    fn journal_replays_pending_approval_after_restart() {
        let path = temp_journal("pending");
        let id;
        {
            let (mut store, replayed) = ApprovalStore::with_journal(24, &path);
            assert_eq!(replayed, 0);
            let pa = store.create(plan_with(&["nginx_reload"], true), plan_policy());
            id = pa.id;
            assert_eq!(store.journal_path(), Some(path.as_path()));
        }
        let (mut store, replayed) = ApprovalStore::with_journal(24, &path);
        assert_eq!(replayed, 1, "one pending approval must be replayed");
        let pa = store.get(id).expect("approval survived restart");
        assert_eq!(pa.status, ApprovalStatus::Pending);
        assert_eq!(pa.fingerprint, plan_fingerprint(&pa.plan));
        // Still actionable after replay.
        assert!(store.approve(id));
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn journal_replays_decisions_and_keeps_single_use() {
        let path = temp_journal("decisions");
        let id;
        {
            let (mut store, _) = ApprovalStore::with_journal(24, &path);
            let pa = store.create(plan_with(&["nginx_reload"], true), plan_policy());
            id = pa.id;
            assert!(store.approve(id));
        }
        let (mut store, _) = ApprovalStore::with_journal(24, &path);
        let pa = store.get(id).unwrap();
        assert_eq!(pa.status, ApprovalStatus::Approved);
        // Executed survives restart and cannot be replayed.
        assert!(store.claim_for_execution(id).is_some());
        drop(store);
        let (mut store, _) = ApprovalStore::with_journal(24, &path);
        assert_eq!(store.get(id).unwrap().status, ApprovalStatus::Executed);
        assert!(store.claim_for_execution(id).is_none());
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn journal_skips_malformed_lines_and_expires_stale_pending() {
        let path = temp_journal("malformed");
        {
            let (mut store, _) = ApprovalStore::with_journal(0, &path);
            // ttl 0 h → every pending is stale on replay.
            store.create(plan_with(&["nginx_reload"], true), plan_policy());
        }
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        writeln!(f, "{{not json").unwrap();
        writeln!(f).unwrap();
        drop(f);

        let (mut store, replayed) = ApprovalStore::with_journal(24, &path);
        assert_eq!(replayed, 1, "malformed line must not break replay");
        let all = store.list();
        assert_eq!(all.len(), 1);
        assert_eq!(
            all[0].status,
            ApprovalStatus::Expired,
            "stale pending must not come back actionable"
        );
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }
}
