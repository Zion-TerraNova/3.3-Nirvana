//! Registry-validated tool names for model output.
//!
//! A fine-tuned model returns plausible-but-invented tool names (measured:
//! 32 of 42 tool errors were names outside the registry, e.g.
//! `zion_miner_get_sessions` instead of `zion_pool_get_sessions`). The runtime
//! must never execute an unknown tool, and asking the model again is wasteful —
//! so we resolve the prediction against the real registry:
//!
//! 1. exact match,
//! 2. optional `zion_` prefix added/removed,
//! 3. nearest registry name above a similarity threshold,
//! 4. otherwise `None` (caller denies the action).
//!
//! This is deterministic and network-free, hence unit-testable.

use crate::tool_registry::ToolRegistry;

/// Similarity threshold for "probably meant this tool". Below it we prefer a
/// denial over guessing — a wrong mutation is worse than a missing one.
pub const MIN_SIMILARITY: f64 = 0.80;

/// Normalise a model-produced tool name: trim, strip markup, lowercase,
/// unify separators.
pub fn normalize_tool_name(raw: &str) -> String {
    raw.trim()
        .trim_matches('`')
        .trim_matches('"')
        .trim_matches('\'')
        .trim_end_matches(['.', ',', ';'])
        .to_lowercase()
        .replace(['-', ' '], "_")
}

/// Plain Levenshtein distance (small strings, no dependency needed).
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

/// Similarity in `0.0..=1.0`.
pub fn similarity(a: &str, b: &str) -> f64 {
    let max = a.chars().count().max(b.chars().count());
    if max == 0 {
        return 1.0;
    }
    1.0 - (levenshtein(a, b) as f64 / max as f64)
}

/// Structural similarity for names that differ only in the "owner" token,
/// e.g. `zion_miner_get_sessions` vs `zion_pool_get_sessions`. This is the
/// measured failure mode of the fine-tuned model: the verb/object match, only
/// the layer/owner token is wrong.
fn structural_score(a: &str, b: &str) -> f64 {
    let ta: Vec<&str> = a.split('_').filter(|s| !s.is_empty()).collect();
    let tb: Vec<&str> = b.split('_').filter(|s| !s.is_empty()).collect();
    if ta.len() < 3 || tb.len() < 3 || ta[0] != tb[0] {
        return 0.0;
    }
    if ta[2..] == tb[2..] {
        return 0.97;
    }
    // Partial overlap of the trailing part is still weak evidence.
    let rest_a = ta[2..].join("_");
    let rest_b = tb[2..].join("_");
    similarity(&rest_a, &rest_b) * 0.9
}

/// Resolve a model-produced tool name to a name that exists in the registry.
///
/// Returns `None` when nothing is close enough — the caller must deny instead
/// of executing a guessed tool.
pub fn resolve_tool_name(raw: &str, registry: &ToolRegistry) -> Option<String> {
    let normalized = normalize_tool_name(raw);
    if normalized.is_empty() {
        return None;
    }

    if registry.get(&normalized).is_some() {
        return Some(normalized);
    }

    // The model sometimes drops or adds the `zion_` prefix.
    let alternative = match normalized.strip_prefix("zion_") {
        Some(rest) => rest.to_string(),
        None => format!("zion_{normalized}"),
    };
    if registry.get(&alternative).is_some() {
        return Some(alternative);
    }

    let mut best: Option<(f64, String)> = None;
    for tool in registry.list() {
        let score =
            similarity(&normalized, &tool.name).max(structural_score(&normalized, &tool.name));
        if score >= MIN_SIMILARITY && best.as_ref().is_none_or(|(b, _)| score > *b) {
            best = Some((score, tool.name.to_string()));
        }
    }
    best.map(|(_, name)| name)
}

/// A model answer validated against the registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedTool {
    /// Tool name as produced by the model (may not exist).
    pub raw: String,
    /// Registry-valid name, if we could resolve one.
    pub resolved: Option<String>,
    /// True when `resolved` differs from `raw` (repair happened).
    pub repaired: bool,
}

impl ResolvedTool {
    pub fn new(raw: impl Into<String>, registry: &ToolRegistry) -> Self {
        let raw = raw.into();
        let resolved = resolve_tool_name(&raw, registry);
        let repaired = resolved.as_deref() != Some(raw.as_str());
        Self {
            raw,
            resolved,
            repaired,
        }
    }

    /// Name safe to execute / report, if any.
    pub fn name(&self) -> Option<&str> {
        self.resolved.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registry() -> ToolRegistry {
        ToolRegistry::with_all_tools()
    }

    #[test]
    fn exact_name_passes_through() {
        let reg = registry();
        let name = reg.list()[0].name;
        assert_eq!(resolve_tool_name(name, &reg).as_deref(), Some(name));
    }

    #[test]
    fn markup_and_case_are_normalised() {
        let reg = registry();
        let name = reg.list()[0].name;
        let messy = format!("  `{}`  ", name.to_uppercase());
        assert_eq!(resolve_tool_name(&messy, &reg).as_deref(), Some(name));
    }

    #[test]
    fn invented_tool_is_repaired_to_nearest_registry_name() {
        let reg = registry();
        // Measured failure from the v4 eval: model invented the miner variant
        // while the pool variant exists.
        let got = resolve_tool_name("zion_miner_get_sessions", &reg);
        assert_eq!(got.as_deref(), Some("zion_pool_get_sessions"));
    }

    #[test]
    fn short_prefix_variant_resolves() {
        let reg = registry();
        let name = reg
            .list()
            .iter()
            .map(|t| t.name)
            .find(|n| n.starts_with("zion_"))
            .expect("registry has zion_ tools");
        let without = name.trim_start_matches("zion_");
        assert_eq!(resolve_tool_name(without, &reg).as_deref(), Some(name));
    }

    #[test]
    fn nonsense_is_denied_not_guessed() {
        let reg = registry();
        assert_eq!(resolve_tool_name("totally_unrelated_thing_xyz", &reg), None);
        assert_eq!(resolve_tool_name("", &reg), None);
    }

    #[test]
    fn repaired_flag_is_honest() {
        let reg = registry();
        let exact = reg.list()[0].name;
        let r = ResolvedTool::new(exact, &reg);
        assert!(!r.repaired);
        let invented = ResolvedTool::new("zion_miner_get_sessions", &reg);
        assert!(invented.repaired);
        assert_eq!(invented.name(), Some("zion_pool_get_sessions"));
    }

    #[test]
    fn similarity_is_symmetric_and_bounded() {
        assert!((similarity("abc", "abc") - 1.0).abs() < f64::EPSILON);
        assert!(similarity("abc", "abd") < 1.0);
        assert!((similarity("abc", "abd") - similarity("abd", "abc")).abs() < f64::EPSILON);
    }
}
