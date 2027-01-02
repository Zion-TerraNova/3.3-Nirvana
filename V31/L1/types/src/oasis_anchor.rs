//! OASIS on-chain anchoring — commitment layer (N4-4).
//!
//! Game state stays off-chain; periodically a Merkle root over the relevant
//! state is committed into an L1 transaction `memo` field. The memo is part
//! of both `Transaction::hash()` (txid) and `signing_hash()`, so the
//! commitment is immutable and signed once mined. No consensus change —
//! this is a data-carrier convention on top of the existing `memo: Vec<u8>`
//! field (same mechanism the `BRIDGE:` vault-lock convention uses).
//!
//! Wire format (ASCII, well under `fee::MAX_TX_MEMO_BYTES`):
//!   `OASIS-ANCHOR:v1:<snapshot_version_dec>:<root_hex64>`
//!
//! Design doc: `docs/3.3/OASIS-ANCHORING-DESIGN.md`.

/// Memo prefix for OASIS snapshot anchors. Bump `:vN` only with a new
/// commitment scheme — old anchors must stay parseable forever.
pub const ANCHOR_MEMO_PREFIX: &str = "OASIS-ANCHOR:v1:";

/// Domain separators — keep leaf and node hashes in disjoint namespaces.
const LEAF_DOMAIN: &[u8] = b"oasis-anchor-leaf-v1";
const NODE_DOMAIN: &[u8] = b"oasis-anchor-node-v1";

/// One committed leaf: a kind tag plus ordered string fields. Field
/// serialization uses 0x1F (unit separator) which cannot appear in the
/// expected inputs (ids, addresses, hex hashes), keeping the preimage
/// unambiguous without escaping.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AnchorLeaf {
    /// `"terr"` territory override, `"art"` artifact metadata, `"evt"` market event.
    pub kind: &'static str,
    pub fields: Vec<String>,
}

impl AnchorLeaf {
    pub fn new(kind: &'static str, fields: &[&str]) -> Self {
        Self {
            kind,
            fields: fields.iter().map(|s| s.to_string()).collect(),
        }
    }
}

fn leaf_preimage(leaf: &AnchorLeaf) -> Vec<u8> {
    let mut v = Vec::with_capacity(64 + leaf.fields.iter().map(|f| f.len()).sum::<usize>());
    v.extend_from_slice(LEAF_DOMAIN);
    v.push(0);
    v.extend_from_slice(leaf.kind.as_bytes());
    for f in &leaf.fields {
        v.push(0x1f);
        v.extend_from_slice(f.as_bytes());
    }
    v
}

/// blake3 commitment of a single leaf.
pub fn leaf_hash(leaf: &AnchorLeaf) -> [u8; 32] {
    *blake3::hash(&leaf_preimage(leaf)).as_bytes()
}

/// Deterministic Merkle root over a set of leaves.
///
/// Leaves are hashed, sorted lexicographically (order-independent snapshot),
/// then folded pairwise — odd levels duplicate the last hash, matching the
/// Bitcoin-style convention so the root is stable for a given leaf set.
pub fn snapshot_root(leaves: &[AnchorLeaf]) -> Option<[u8; 32]> {
    if leaves.is_empty() {
        return None;
    }
    let mut level: Vec<[u8; 32]> = leaves.iter().map(leaf_hash).collect();
    level.sort_unstable();
    while level.len() > 1 {
        let mut next = Vec::with_capacity(level.len().div_ceil(2));
        for pair in level.chunks(2) {
            let (a, b) = if pair.len() == 2 {
                (pair[0], pair[1])
            } else {
                (pair[0], pair[0])
            };
            let mut pre = Vec::with_capacity(65);
            pre.extend_from_slice(NODE_DOMAIN);
            pre.push(0);
            pre.extend_from_slice(&a);
            pre.extend_from_slice(&b);
            next.push(*blake3::hash(&pre).as_bytes());
        }
        level = next;
    }
    Some(level[0])
}

/// Build the anchor memo bytes for a snapshot root + version.
pub fn anchor_memo(root: &[u8; 32], snapshot_version: u64) -> Vec<u8> {
    format!(
        "{}{snapshot_version}:{}",
        ANCHOR_MEMO_PREFIX,
        hex::encode(root)
    )
    .into_bytes()
}

/// Parse an anchor memo back into `(snapshot_version, root)`.
/// Returns `None` on any malformed input — callers treat it as "not an
/// anchor", never as an error.
pub fn parse_anchor_memo(memo: &[u8]) -> Option<(u64, [u8; 32])> {
    let s = std::str::from_utf8(memo).ok()?;
    let rest = s.strip_prefix(ANCHOR_MEMO_PREFIX)?;
    let (version, root_hex) = rest.split_once(':')?;
    let version: u64 = version.parse().ok()?;
    if root_hex.len() != 64 {
        return None;
    }
    let bytes = hex::decode(root_hex).ok()?;
    let root: [u8; 32] = bytes.try_into().ok()?;
    Some((version, root))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leaf(kind: &'static str, f: &[&str]) -> AnchorLeaf {
        AnchorLeaf::new(kind, f)
    }

    #[test]
    fn root_is_order_independent() {
        let a = leaf("terr", &["zion", "mount_zion", "0xabc"]);
        let b = leaf("art", &["0xdef", "7", "ipfs://Qm…"]);
        let c = leaf("evt", &["sale", "0xtx1"]);
        let r1 = snapshot_root(&[a.clone(), b.clone(), c.clone()]).unwrap();
        let r2 = snapshot_root(&[c, a, b]).unwrap();
        assert_eq!(r1, r2, "leaf order must not change the root");
    }

    #[test]
    fn root_changes_on_any_field_change() {
        let base = [leaf("terr", &["zion", "mount_zion", "0xabc"])];
        let tampered = [leaf("terr", &["zion", "mount_zion", "0xdef"])];
        assert_ne!(
            snapshot_root(&base).unwrap(),
            snapshot_root(&tampered).unwrap(),
            "controller change must change the root (drift detection)"
        );
    }

    #[test]
    fn odd_leaf_count_is_stable() {
        // 3 leaves → level of 2 after first fold; 5 leaves exercises the
        // duplicate-last branch twice.
        let leaves: Vec<AnchorLeaf> = (0..5)
            .map(|i| leaf("evt", &[&format!("evt-{i}"), "0xtx"]))
            .collect();
        let r = snapshot_root(&leaves).unwrap();
        assert_ne!(r, [0u8; 32]);
        // Same set, different order → same root.
        let mut shuffled = leaves.clone();
        shuffled.reverse();
        assert_eq!(r, snapshot_root(&shuffled).unwrap());
    }

    #[test]
    fn empty_snapshot_has_no_root() {
        assert!(snapshot_root(&[]).is_none());
    }

    #[test]
    fn memo_roundtrip() {
        let root = [0xabu8; 32];
        let memo = anchor_memo(&root, 42);
        let (version, parsed) = parse_anchor_memo(&memo).unwrap();
        assert_eq!(version, 42);
        assert_eq!(parsed, root);
        assert!(std::str::from_utf8(&memo)
            .unwrap()
            .starts_with(ANCHOR_MEMO_PREFIX));
    }

    #[test]
    fn memo_rejects_malformed() {
        assert!(parse_anchor_memo(b"OASIS-ANCHOR:v1:1:short").is_none());
        assert!(parse_anchor_memo(b"OASIS-ANCHOR:v1:x:".to_vec().as_slice()).is_none());
        assert!(parse_anchor_memo(b"BRIDGE:eth:0xabc").is_none());
        assert!(parse_anchor_memo(&[0xff, 0xfe]).is_none());
        // 64 hex chars but invalid hex
        assert!(parse_anchor_memo(
            b"OASIS-ANCHOR:v1:1:zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"
        )
        .is_none());
    }

    #[test]
    fn leaf_preimage_is_injective_across_kinds() {
        // Same field values under different kinds must not collide.
        let a = leaf("terr", &["x", "y"]);
        let b = leaf("art", &["x", "y"]);
        assert_ne!(leaf_hash(&a), leaf_hash(&b));
    }

    #[test]
    fn crypto_to_hex_smoke() {
        // sanity: the hex helpers used by callers behave
        assert_eq!(hex::encode([0xde, 0xad]), "dead");
    }
}
