//! # Retrieval confidence gate + citations (N3-1 / 5.B1)
//!
//! The `/chat` pipeline retrieves BM25 chunks but historically ignored the
//! scores: every query got the top-k docs injected into the prompt, cited
//! nothing, and could not distinguish "the corpus answers this" from "we
//! found a stray shared word". This module turns raw BM25 hits into
//! gate-checked, citable retrieval:
//!
//! ```text
//! query ──▶ Bm25Index::search ──▶ per-hit signals
//!                                    ├─ bm25_score      (raw, unbounded)
//!                                    ├─ term_coverage   (idf-weighted ∈ [0,1])
//!                                    └─ confidence      (blend ∈ [0,1])
//!                                          │
//!                    RetrievalGate ────────┴──▶ verdict
//!                    (min_confidence,          ├─ Grounded   → context + citations
//!                     min_coverage)            ├─ Weak       → no context, flagged
//!                                              └─ NoContext  → no context
//! ```
//!
//! Confidence is deliberately a *blend of interpretable signals*, not a
//! calibrated probability: `term_coverage` says how much of the query's
//! information content the doc contains, `bm25_saturation` says how strong
//! the lexical match is after doc-length normalisation. The constants are
//! documented and validated by the factual eval set (`evals/` +
//! `zion-rag-eval`); tune them against measured distributions, not vibes.
//!
//! Gate defaults are env-overridable (`ZION_RAG_*`) so production can tighten
//! without a rebuild; the eval runner uses the same code path, so eval numbers
//! describe the deployed gate.

use std::collections::HashMap;

use serde::Serialize;

use crate::lexical::{truncate_chars, Bm25Index};

/// BM25 score at which the saturation term reaches 0.5.
///
/// BM25 scores are corpus-dependent and unbounded; `score / (score + HALF)`
/// maps them smoothly into `(0, 1)`. HALF ≈ 6 sits near the median score of
/// a genuinely relevant hit on the eval corpus (~10 docs, ~1500-char chunks);
/// re-measure with `zion-rag-eval --dump-scores` after corpus changes.
pub const BM25_SCORE_HALF: f32 = 6.0;

/// Blend weights — coverage carries more weight because it is the signal a
/// human can audit ("the doc literally contains X % of the query's rare
/// terms"); BM25 adds the length/frequency normalisation on top.
pub const COVERAGE_WEIGHT: f32 = 0.6;
pub const SCORE_WEIGHT: f32 = 0.4;

/// Saturated BM25 component ∈ (0, 1).
pub fn bm25_saturation(score: f32) -> f32 {
    if score <= 0.0 {
        return 0.0;
    }
    score / (score + BM25_SCORE_HALF)
}

/// Combined retrieval confidence ∈ [0, 1].
pub fn confidence(coverage: f32, bm25_score: f32) -> f32 {
    (COVERAGE_WEIGHT * coverage + SCORE_WEIGHT * bm25_saturation(bm25_score)).clamp(0.0, 1.0)
}

/// Gate configuration — env-overridable, defaults sane for the L3 corpus.
#[derive(Debug, Clone)]
pub struct RetrievalGate {
    /// How many BM25 hits to consider per query.
    pub top_k: usize,
    /// Minimum blended confidence for a hit to ground the answer.
    pub min_confidence: f32,
    /// Minimum idf-weighted term coverage for a hit to ground the answer.
    pub min_coverage: f32,
    /// Max chars of each chunk injected into the prompt context.
    pub context_chars: usize,
    /// Max chars of each chunk exposed as a citation snippet.
    pub snippet_chars: usize,
}

impl Default for RetrievalGate {
    fn default() -> Self {
        Self {
            top_k: 3,
            // Calibrated on `evals/` (N3-1): at 0.44/0.34 the factual set
            // grounds 52 % of answerable queries with ZERO false grounds on
            // out-of-corpus queries (nearest negative sits at ~0.40 — the
            // Ethereum/PoS lexical false-friend). Re-measure after corpus or
            // formula changes; production can override via ZION_RAG_* env.
            min_confidence: 0.44,
            min_coverage: 0.34,
            context_chars: 1200,
            snippet_chars: 240,
        }
    }
}

impl RetrievalGate {
    /// Gate from `ZION_RAG_*` env vars; falls back to [`Default`].
    pub fn from_env() -> Self {
        let d = Self::default();
        Self {
            top_k: env_usize("ZION_RAG_TOP_K", d.top_k),
            min_confidence: env_f32("ZION_RAG_MIN_CONFIDENCE", d.min_confidence),
            min_coverage: env_f32("ZION_RAG_MIN_COVERAGE", d.min_coverage),
            context_chars: env_usize("ZION_RAG_CONTEXT_CHARS", d.context_chars),
            snippet_chars: env_usize("ZION_RAG_SNIPPET_CHARS", d.snippet_chars),
        }
    }
}

fn env_usize(key: &str, default: usize) -> usize {
    std::env::var(key)
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(default)
}

fn env_f32(key: &str, default: f32) -> f32 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.parse::<f32>().ok())
        .unwrap_or(default)
}

/// What the gate decided for one query.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RetrievalVerdict {
    /// ≥1 hit passed the gate — context was injected, citations attached.
    Grounded,
    /// Hits exist but all below threshold — answer runs WITHOUT context.
    Weak,
    /// Retrieval returned nothing — answer runs WITHOUT context.
    NoContext,
}

impl RetrievalVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Grounded => "grounded",
            Self::Weak => "weak",
            Self::NoContext => "no_context",
        }
    }
}

/// One scored retrieval hit — the citation unit.
#[derive(Debug, Clone, Serialize)]
pub struct RetrievalHit {
    /// Chunk id (`path/file.md#chunkN` or stable doc key).
    pub doc_id: String,
    /// Human-readable source: `path_repo_relative` metadata when present,
    /// else the doc id.
    pub source: String,
    /// Truncated chunk text for display.
    pub snippet: String,
    pub bm25_score: f32,
    /// idf-weighted query-term coverage ∈ [0, 1].
    pub term_coverage: f32,
    /// Blended confidence ∈ [0, 1].
    pub confidence: f32,
    /// Whether this hit passed the gate (and thus grounded the answer).
    pub passed_gate: bool,
}

/// Full retrieval outcome for one query.
#[derive(Debug, Clone, Serialize)]
pub struct RetrievalOutcome {
    pub verdict: RetrievalVerdict,
    /// All retrieved hits in BM25 rank order; filter on `passed_gate` for
    /// the citations that actually grounded the answer.
    pub hits: Vec<RetrievalHit>,
    /// Formatted prompt context — EMPTY unless verdict is `Grounded`.
    pub context: String,
    /// Confidence of the rank-1 hit (0.0 when no hits).
    pub top_confidence: f32,
}

/// Run gated retrieval over a BM25 index.
///
/// `doc_meta` maps doc id → chunk metadata (as stored at index time); used
/// only to derive a readable `source` for citations.
pub fn retrieve(
    index: &Bm25Index,
    query: &str,
    doc_meta: Option<&HashMap<String, HashMap<String, String>>>,
    gate: &RetrievalGate,
) -> RetrievalOutcome {
    let scored = index.search(query, gate.top_k);
    if scored.is_empty() {
        return RetrievalOutcome {
            verdict: RetrievalVerdict::NoContext,
            hits: vec![],
            context: String::new(),
            top_confidence: 0.0,
        };
    }

    // (bm25 idx, hit) pairs — idx kept for context text lookup, stripped later.
    let pairs: Vec<(usize, RetrievalHit)> = scored
        .into_iter()
        .map(|(idx, score)| {
            let (id, text) = index.doc(idx);
            let coverage = index.term_coverage(query, idx);
            let conf = confidence(coverage, score);
            let passed = conf >= gate.min_confidence && coverage >= gate.min_coverage;
            let meta = doc_meta.and_then(|m| m.get(id));
            // Citation source must stay client-safe: prefer repo-relative
            // metadata, reject absolute/traversal-looking values (red-team
            // N3-5) and fall back to the doc id.
            let source = meta
                .and_then(|m| m.get("path_repo_relative").or_else(|| m.get("origin_path")))
                .filter(|s| !s.starts_with('/') && !s.starts_with('\\') && !s.contains(".."))
                .cloned()
                .unwrap_or_else(|| id.to_string());
            (
                idx,
                RetrievalHit {
                    doc_id: id.to_string(),
                    source,
                    snippet: truncate_chars(text, gate.snippet_chars).to_string(),
                    bm25_score: score,
                    term_coverage: coverage,
                    confidence: conf,
                    passed_gate: passed,
                },
            )
        })
        .collect();

    // Context only from gate-passing hits, BM25 rank order kept.
    let context = if pairs.iter().any(|(_, h)| h.passed_gate) {
        pairs
            .iter()
            .filter(|(_, h)| h.passed_gate)
            .map(|(idx, h)| {
                let (_, text) = index.doc(*idx);
                format!(
                    "[{}] {}",
                    h.doc_id,
                    truncate_chars(text, gate.context_chars)
                )
            })
            .collect::<Vec<_>>()
            .join("\n---\n")
    } else {
        String::new()
    };

    // Hits stay in BM25 rank order — predictable for callers and required for
    // rank-based eval metrics (MRR). `passed_gate` marks which hits grounded.
    let hits: Vec<RetrievalHit> = pairs.into_iter().map(|(_, h)| h).collect();

    RetrievalOutcome {
        verdict: if hits.iter().any(|h| h.passed_gate) {
            RetrievalVerdict::Grounded
        } else {
            RetrievalVerdict::Weak
        },
        // Confidence of the rank-1 hit — "how confident is retrieval in its
        // best answer", not the max over all hits.
        top_confidence: hits.first().map(|h| h.confidence).unwrap_or(0.0),
        hits,
        context,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gate() -> RetrievalGate {
        RetrievalGate {
            top_k: 3,
            min_confidence: 0.50,
            min_coverage: 0.34,
            context_chars: 200,
            snippet_chars: 80,
        }
    }

    fn index() -> Bm25Index {
        Bm25Index::build(vec![
            (
                "facts/fee".to_string(),
                "Odměna za blok se dělí 89 % horníkovi, 5 % humanitárnímu fondu, 5 % fondu Issobella a 1 % uzlu.".to_string(),
            ),
            (
                "facts/flowers".to_string(),
                "1 ZION se dělí na 1 000 000 flowerů; flowers jsou interní jednotka sítě.".to_string(),
            ),
            (
                "ops/kitchen".to_string(),
                "Recept na buchty: mouka, cukr, mléko, vejce, povidla.".to_string(),
            ),
        ])
    }

    #[test]
    fn saturation_bounds() {
        assert_eq!(bm25_saturation(0.0), 0.0);
        assert!(bm25_saturation(6.0) > 0.49 && bm25_saturation(6.0) < 0.51);
        assert!(bm25_saturation(60.0) > 0.9);
        assert_eq!(confidence(0.0, 0.0), 0.0);
        assert!(confidence(1.0, 100.0) <= 1.0);
    }

    #[test]
    fn relevant_query_is_grounded_with_citations() {
        let idx = index();
        let out = retrieve(&idx, "jak se dělí odměna za blok", None, &gate());
        assert_eq!(out.verdict, RetrievalVerdict::Grounded);
        assert!(!out.context.is_empty());
        assert!(out.context.contains("[facts/fee]"));
        assert!(!out.hits.is_empty());
        assert!(out
            .hits
            .iter()
            .any(|h| h.doc_id == "facts/fee" && h.passed_gate));
        assert!(out.top_confidence > 0.5);
    }

    #[test]
    fn unrelated_query_is_not_grounded() {
        let idx = index();
        let out = retrieve(&idx, "jak se vaří guláš z hovězího", None, &gate());
        // "z" is a 1-char token → dropped; remaining terms may still weakly
        // match, but must not pass the gate.
        assert_ne!(out.verdict, RetrievalVerdict::Grounded);
        assert!(out.context.is_empty());
        assert!(out.hits.iter().all(|h| !h.passed_gate));
    }

    #[test]
    fn empty_query_is_no_context() {
        let idx = index();
        let out = retrieve(&idx, "a - /", None, &gate());
        assert_eq!(out.verdict, RetrievalVerdict::NoContext);
        assert!(out.hits.is_empty());
    }

    #[test]
    fn citation_source_prefers_repo_relative() {
        let idx = index();
        let mut meta = HashMap::new();
        meta.insert(
            "facts/fee".to_string(),
            HashMap::from([
                ("path_repo_relative".to_string(), "docs/fee.md".to_string()),
                ("source".to_string(), "/abs/path/fee.md".to_string()),
            ]),
        );
        let out = retrieve(&idx, "odměna za blok", Some(&meta), &gate());
        let fee = out.hits.iter().find(|h| h.doc_id == "facts/fee").unwrap();
        assert_eq!(fee.source, "docs/fee.md");
    }
}
