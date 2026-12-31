//! N4-4 anchor builder — OASIS-ANCHOR:v1 snapshot commitments.
//!
//! Collects the mutable OASIS state (territory overrides + processed
//! marketplace events) into canonical `AnchorLeaf`s, folds them into a
//! Merkle root via the shared `zion_l1_types::oasis_anchor` format, and
//! persists the resulting `OASIS-ANCHOR:v1:<version>:<root>` memo as a
//! pending anchor in `anchor_meta`.
//!
//! Scope boundary (design doc `docs/3.3/OASIS-ANCHORING-DESIGN.md`):
//! this module builds and stores the commitment only. Signing and
//! submitting the anchor transaction to L1 is the operator-gated leg —
//! it needs the dedicated anchor signer key (👤) and a chosen submit
//! path (`submitUtxoTransaction` RPC vs wallet `--memo`). Until that
//! lands, `anchor_meta.submitted_*` stays NULL and the pending memo is
//! the exact artifact the submit leg will consume.
//!
//! Idempotence is structural: the snapshot root IS the change detector.
//! If the collected leaves produce the same root as the last anchor, no
//! new version is built — re-running the worker is a no-op.

use crate::db::{AnchorMeta, OasisDb};
use crate::error::{OasisError, OasisResult};
use serde::Serialize;
use zion_l1_types::oasis_anchor::snapshot_root;
use zion_l1_types::oasis_anchor::{self, AnchorLeaf};

/// A freshly built anchor snapshot, ready for the (future) submit leg.
#[derive(Debug, Clone)]
pub struct PendingAnchor {
    pub version: i64,
    pub root_hex: String,
    /// `OASIS-ANCHOR:v1:<version>:<root_hex>` — ASCII bytes for
    /// `Transaction.memo`.
    pub memo: Vec<u8>,
    pub leaf_count: usize,
}

/// Serializable view of the latest anchor for `GET /anchor/latest`.
#[derive(Debug, Clone, Serialize)]
pub struct AnchorStatus {
    pub snapshot_version: i64,
    pub root: Option<String>,
    pub memo: Option<String>,
    pub leaf_count: i64,
    /// Set once the submit leg lands an L1 transaction.
    pub submitted_txid: Option<String>,
    pub submitted_height: Option<i64>,
    /// True while the latest snapshot has not been submitted yet.
    pub pending_submit: bool,
}

/// Collect anchor leaves from current DB state.
///
/// - `terr` leaves: territory ownership overrides → `[territory_key, controller]`.
///   Only the effective state is committed (key+controller), not
///   `updated_at` — re-asserting the same owner must not change the root.
/// - `evt` leaves: processed market events →
///   `[event_key, event_type, blake3(payload)]` — the payload hash binds
///   the audit content without putting payload bytes in the preimage.
///
/// Genesis territory state is static code and intentionally not a leaf;
/// verifiers reconstruct effective state as genesis + these leaves.
pub fn leaves_from_state(db: &OasisDb) -> OasisResult<Vec<AnchorLeaf>> {
    let mut leaves = Vec::new();

    for (key, controller, _updated_at) in db.list_territory_overrides()? {
        leaves.push(AnchorLeaf::new("terr", &[&key, &controller]));
    }

    for (key, kind, payload) in db.list_market_events()? {
        let payload_hash = hex::encode(blake3::hash(payload.as_bytes()).as_bytes());
        leaves.push(AnchorLeaf::new("evt", &[&key, &kind, &payload_hash]));
    }

    Ok(leaves)
}

/// Build the next anchor snapshot if state changed since the last one.
///
/// Returns `Ok(None)` when there is nothing to anchor (empty state or
/// identical root) — the worker treats that as a successful no-op.
pub fn build_pending_anchor(db: &OasisDb) -> OasisResult<Option<PendingAnchor>> {
    let leaves = leaves_from_state(db)?;
    let Some(root) = snapshot_root(&leaves) else {
        return Ok(None); // no anchorable state yet
    };

    let meta = db.anchor_meta()?;
    let root_hex = hex::encode(root);
    if let Some(m) = &meta {
        if m.last_root.as_deref() == Some(root_hex.as_str()) {
            return Ok(None); // state unchanged — idempotent no-op
        }
    }

    let version = meta.map(|m| m.snapshot_version).unwrap_or(0) + 1;
    let memo = oasis_anchor::anchor_memo(&root, version as u64);

    db.save_anchor_snapshot(
        version,
        &root_hex,
        std::str::from_utf8(&memo).unwrap_or(""),
        leaves.len() as i64,
    )?;

    Ok(Some(PendingAnchor {
        version,
        root_hex,
        memo,
        leaf_count: leaves.len(),
    }))
}

/// Latest anchor status for the public verifier-facing endpoint.
pub fn anchor_status(db: &OasisDb) -> OasisResult<Option<AnchorStatus>> {
    let Some(meta) = db.anchor_meta()? else {
        return Ok(None);
    };
    let pending_submit = meta.submitted_txid.is_none();
    Ok(Some(AnchorStatus {
        snapshot_version: meta.snapshot_version,
        root: meta.last_root,
        memo: meta.last_memo,
        leaf_count: meta.last_leaf_count,
        submitted_txid: meta.submitted_txid,
        submitted_height: meta.submitted_height,
        pending_submit,
    }))
}

/// Periodic anchor builder. Spawned by `start_server` only when
/// `OASIS_ANCHOR_INTERVAL_SECS` > 0 — default OFF (fail-closed like the
/// webhook secret: no env, no worker).
///
/// Each tick rebuilds the snapshot; a changed root persists a new
/// pending anchor. Submission is deliberately absent — see module docs.
pub async fn run_anchor_worker(db: OasisDb, interval_secs: u64) {
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(interval_secs));
    tick.tick().await; // skip the immediate first tick — let the service settle
    loop {
        tick.tick().await;
        match build_pending_anchor(&db) {
            Ok(Some(a)) => {
                tracing::info!(
                    "anchor snapshot v{} built: root={} leaves={} memo_len={} (pending submit)",
                    a.version,
                    a.root_hex,
                    a.leaf_count,
                    a.memo.len()
                );
            }
            Ok(None) => {}
            Err(e) => {
                tracing::warn!("anchor snapshot build failed: {}", e);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::OasisDb;

    fn seed(db: &OasisDb) {
        db.save_territory_override("mount_zion", "0xowner1")
            .unwrap();
        db.try_record_market_event("evt-1", "sale", r#"{"tx":"0xtx1"}"#)
            .unwrap();
    }

    #[test]
    fn leaves_cover_overrides_and_events() {
        let db = OasisDb::in_memory().unwrap();
        seed(&db);
        let leaves = leaves_from_state(&db).unwrap();
        assert_eq!(leaves.len(), 2);
        assert!(leaves.iter().any(|l| l.kind == "terr"));
        assert!(leaves.iter().any(|l| l.kind == "evt"));
    }

    #[test]
    fn empty_state_builds_nothing() {
        let db = OasisDb::in_memory().unwrap();
        assert!(build_pending_anchor(&db).unwrap().is_none());
        assert!(anchor_status(&db).unwrap().is_none());
    }

    #[test]
    fn first_anchor_then_idempotent_noop() {
        let db = OasisDb::in_memory().unwrap();
        seed(&db);

        let a1 = build_pending_anchor(&db).unwrap().expect("first anchor");
        assert_eq!(a1.version, 1);
        assert_eq!(a1.leaf_count, 2);

        // Same state → same root → no new version.
        assert!(build_pending_anchor(&db).unwrap().is_none());
        let meta = db.anchor_meta().unwrap().unwrap();
        assert_eq!(meta.snapshot_version, 1);
        assert_eq!(meta.last_root.as_deref(), Some(a1.root_hex.as_str()));
        assert!(meta.submitted_txid.is_none());
    }

    #[test]
    fn state_change_bumps_version_and_root() {
        let db = OasisDb::in_memory().unwrap();
        seed(&db);
        let a1 = build_pending_anchor(&db).unwrap().unwrap();

        db.save_territory_override("mount_zion", "0xowner2")
            .unwrap();
        let a2 = build_pending_anchor(&db).unwrap().expect("changed state");
        assert_eq!(a2.version, 2);
        assert_ne!(a1.root_hex, a2.root_hex);
    }

    #[test]
    fn memo_is_canonical_anchor_format() {
        let db = OasisDb::in_memory().unwrap();
        seed(&db);
        let a = build_pending_anchor(&db).unwrap().unwrap();
        let (version, root) =
            oasis_anchor::parse_anchor_memo(&a.memo).expect("memo must parse via shared format");
        assert_eq!(version as i64, a.version);
        assert_eq!(hex::encode(root), a.root_hex);
    }

    #[test]
    fn anchor_status_reports_pending() {
        let db = OasisDb::in_memory().unwrap();
        seed(&db);
        build_pending_anchor(&db).unwrap();
        let st = anchor_status(&db).unwrap().unwrap();
        assert_eq!(st.snapshot_version, 1);
        assert!(st.pending_submit);
        assert!(st.submitted_txid.is_none());
        assert!(st.memo.as_deref().unwrap().starts_with("OASIS-ANCHOR:v1:"));
    }
}
