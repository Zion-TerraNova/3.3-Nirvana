//! # zion-rag-eval — factual eval set for the L3 RAG gate (N3-1 / 5.B1)
//!
//! Runs the factual question set in `evals/queries.jsonl` against the BM25
//! retrieval + confidence gate — the same code path `/chat` uses — and
//! reports retrieval quality plus gate behaviour on positive AND negative
//! (out-of-corpus) queries.
//!
//! ```text
//! zion-rag-eval                                  # retrieval eval, defaults
//! zion-rag-eval --dump-scores                    # per-query score table
//! zion-rag-eval --json report.json               # machine-readable report
//! zion-rag-eval --api-url http://127.0.0.1:8001  # + answer-level eval via /chat
//! ```
//!
//! Retrieval metrics (always, no LLM needed):
//! - hit@1 / hit@3 — expected doc ranked first / within top-3
//! - MRR — mean reciprocal rank of first expected doc
//! - gate recall — % positive queries verdict=grounded
//! - gate false-positive — % negative queries verdict=grounded (want ~0)
//!
//! Answer metrics (only with `--api-url`, hits the live `/chat` endpoint):
//! - citation rate — grounded answers carrying ≥1 citation
//! - keyword pass — answer contains every `answer_keywords` entry
//! - negative grounded — out-of-corpus queries that still got grounded

use std::fs;
use std::path::{Path, PathBuf};

use clap::Parser;
use serde::Deserialize;
use serde_json::{json, Value};
use zion_ai_native::knowledge_base::{chunk_document_text, KnowledgeConfig};
use zion_ai_native::lexical::Bm25Index;
use zion_ai_native::retrieval::{retrieve, RetrievalGate, RetrievalVerdict};

#[derive(Parser)]
#[command(
    name = "zion-rag-eval",
    about = "Factual eval set for L3 RAG retrieval + confidence gate"
)]
struct Cli {
    /// Corpus directory with .md files (chunked like production).
    #[arg(long, default_value = "evals/corpus")]
    corpus_dir: PathBuf,

    /// JSONL query file.
    #[arg(long, default_value = "evals/queries.jsonl")]
    queries: PathBuf,

    /// Retrieval depth override (default: gate top_k = 3).
    #[arg(long)]
    top_k: Option<usize>,

    /// Gate threshold overrides — for calibration sweeps.
    #[arg(long)]
    min_confidence: Option<f32>,
    #[arg(long)]
    min_coverage: Option<f32>,

    /// Restrict to one category: positive | negative.
    #[arg(long)]
    category: Option<String>,

    /// Print per-query score/verdict table.
    #[arg(long)]
    dump_scores: bool,

    /// Write the full report as JSON to this path.
    #[arg(long)]
    json: Option<PathBuf>,

    /// Answer-level eval against a live zion-ai-native-api `/chat`
    /// (e.g. http://127.0.0.1:8001). Retrieval eval always runs.
    #[arg(long)]
    api_url: Option<String>,

    /// Per-request timeout for --api-url (seconds).
    #[arg(long, default_value_t = 180)]
    api_timeout_secs: u64,
}

#[derive(Debug, Deserialize)]
struct EvalQuery {
    id: String,
    query: String,
    #[serde(default)]
    category: String,
    #[serde(default)]
    expected_docs: Vec<String>,
    #[serde(default)]
    answer_keywords: Vec<String>,
    #[serde(default)]
    must_not_contain: Vec<String>,
    #[serde(default)]
    notes: String,
}

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn resolve_cli_path(p: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        // Relative paths resolve against the crate root, not the caller cwd.
        manifest_dir().join(p)
    }
}

/// Load corpus .md files → (doc_id, chunk) pairs, chunked like production.
fn load_corpus(dir: &Path) -> anyhow::Result<Vec<(String, String)>> {
    let mut files: Vec<PathBuf> = Vec::new();
    for entry in walkdir::WalkDir::new(dir)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().is_some_and(|x| x == "md"))
    {
        files.push(entry.path().to_path_buf());
    }
    files.sort();
    if files.is_empty() {
        anyhow::bail!("no .md files in {}", dir.display());
    }

    let cfg = KnowledgeConfig::default();
    let mut docs = Vec::new();
    for path in &files {
        let content = fs::read_to_string(path)?;
        if content.trim().is_empty() {
            continue;
        }
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("doc")
            .to_string();
        let chunks = chunk_document_text(&content, &cfg);
        for (i, chunk) in chunks.iter().enumerate() {
            let id = if chunks.len() == 1 {
                stem.clone()
            } else {
                format!("{stem}#chunk{i}")
            };
            docs.push((id, chunk.clone()));
        }
    }
    Ok(docs)
}

fn load_queries(path: &Path) -> anyhow::Result<Vec<EvalQuery>> {
    let text = fs::read_to_string(path)?;
    let mut out = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let q: EvalQuery = serde_json::from_str(line)
            .map_err(|e| anyhow::anyhow!("{}:{}: {e}", path.display(), n + 1))?;
        out.push(q);
    }
    Ok(out)
}

/// Does a retrieved doc id satisfy an expected corpus stem?
/// `emission-fees` matches `emission-fees` and `emission-fees#chunk2`.
fn doc_matches(doc_id: &str, expected: &str) -> bool {
    doc_id == expected
        || doc_id
            .strip_prefix(expected)
            .is_some_and(|rest| rest.starts_with('#'))
}

fn hit_expected(hit_ids: &[String], expected: &[String]) -> Option<usize> {
    hit_ids
        .iter()
        .position(|id| expected.iter().any(|e| doc_matches(id, e)))
        .map(|p| p + 1)
}

fn gate_for(cli: &Cli) -> RetrievalGate {
    let mut gate = RetrievalGate::from_env();
    if let Some(k) = cli.top_k {
        gate.top_k = k;
    }
    if let Some(v) = cli.min_confidence {
        gate.min_confidence = v;
    }
    if let Some(v) = cli.min_coverage {
        gate.min_coverage = v;
    }
    gate
}

struct QueryResult {
    id: String,
    category: String,
    verdict: &'static str,
    top_confidence: f32,
    hit_rank: Option<usize>,
    hit_at_1: bool,
    hit_at_3: bool,
    reciprocal_rank: f32,
    hits: Vec<Value>,
}

fn run_retrieval_eval(
    index: &Bm25Index,
    queries: &[EvalQuery],
    gate: &RetrievalGate,
    dump: bool,
) -> Vec<QueryResult> {
    let mut results = Vec::with_capacity(queries.len());
    for q in queries {
        let outcome = retrieve(index, &q.query, None, gate);
        let hit_ids: Vec<String> = outcome.hits.iter().map(|h| h.doc_id.clone()).collect();
        let rank = hit_expected(&hit_ids, &q.expected_docs);
        let rr = rank.map(|r| 1.0 / r as f32).unwrap_or(0.0);
        let verdict = match outcome.verdict {
            RetrievalVerdict::Grounded => "grounded",
            RetrievalVerdict::Weak => "weak",
            RetrievalVerdict::NoContext => "no_context",
        };
        if dump {
            eprintln!(
                "{:>4} {:<9} {:<10} top={:.3} rank={:?} hits={}",
                q.id,
                q.category,
                verdict,
                outcome.top_confidence,
                rank,
                hit_ids.join(",")
            );
        }
        results.push(QueryResult {
            id: q.id.clone(),
            category: q.category.clone(),
            verdict,
            top_confidence: outcome.top_confidence,
            hit_rank: rank,
            hit_at_1: rank == Some(1),
            hit_at_3: rank.is_some_and(|r| r <= 3),
            reciprocal_rank: rr,
            hits: outcome
                .hits
                .iter()
                .map(|h| {
                    json!({
                        "id": h.doc_id, "source": h.source, "bm25_score": h.bm25_score,
                        "term_coverage": h.term_coverage, "confidence": h.confidence,
                        "passed_gate": h.passed_gate,
                    })
                })
                .collect(),
        });
    }
    results
}

fn pct(num: usize, den: usize) -> f64 {
    if den == 0 {
        0.0
    } else {
        num as f64 / den as f64
    }
}

fn summarize(results: &[QueryResult], queries: &[EvalQuery]) -> Value {
    let positives: Vec<&QueryResult> = results
        .iter()
        .filter(|r| r.category == "positive")
        .collect();
    let negatives: Vec<&QueryResult> = results
        .iter()
        .filter(|r| r.category == "negative")
        .collect();

    let pos_grounded = positives.iter().filter(|r| r.verdict == "grounded").count();
    let neg_grounded = negatives.iter().filter(|r| r.verdict == "grounded").count();
    let mrr = if positives.is_empty() {
        0.0
    } else {
        positives.iter().map(|r| r.reciprocal_rank).sum::<f32>() / positives.len() as f32
    };
    let mean_conf_pos = if positives.is_empty() {
        0.0
    } else {
        positives.iter().map(|r| r.top_confidence).sum::<f32>() / positives.len() as f32
    };
    let mean_conf_neg = if negatives.is_empty() {
        0.0
    } else {
        negatives.iter().map(|r| r.top_confidence).sum::<f32>() / negatives.len() as f32
    };

    // Misses worth eyeballing in the report.
    let misses: Vec<Value> = results
        .iter()
        .zip(queries.iter())
        .filter(|(r, _)| r.category == "positive" && r.hit_rank.is_none())
        .map(|(r, q)| {
            json!({
                "id": r.id, "query": q.query,
                "expected": q.expected_docs,
                "verdict": r.verdict,
                "top_confidence": r.top_confidence,
                "top_hit": r.hits.first().map(|h| h["id"].clone()).unwrap_or(Value::Null),
            })
        })
        .collect();
    let false_grounds: Vec<Value> = results
        .iter()
        .zip(queries.iter())
        .filter(|(r, _)| r.category == "negative" && r.verdict == "grounded")
        .map(|(r, q)| {
            json!({
                "id": r.id, "query": q.query,
                "top_confidence": r.top_confidence,
                "top_hit": r.hits.first().map(|h| h["id"].clone()).unwrap_or(Value::Null),
            })
        })
        .collect();

    json!({
        "queries_total": results.len(),
        "positives": positives.len(),
        "negatives": negatives.len(),
        "positive": {
            "hit_at_1": pct(positives.iter().filter(|r| r.hit_at_1).count(), positives.len()),
            "hit_at_3": pct(positives.iter().filter(|r| r.hit_at_3).count(), positives.len()),
            "mrr": mrr,
            "gate_grounded_rate": pct(pos_grounded, positives.len()),
            "mean_top_confidence": mean_conf_pos,
        },
        "negative": {
            "gate_grounded_rate": pct(neg_grounded, negatives.len()),
            "gate_reject_rate": pct(negatives.len() - neg_grounded, negatives.len()),
            "mean_top_confidence": mean_conf_neg,
        },
        "misses": misses,
        "false_grounds": false_grounds,
    })
}

// ─── Answer-level eval (--api-url) ─────────────────────────────────────────

#[derive(Deserialize)]
struct ChatResponse {
    answer: Option<String>,
    grounded: Option<bool>,
    citations: Option<Vec<Value>>,
    retrieval: Option<Value>,
}

fn answer_eval(api_url: &str, queries: &[EvalQuery], timeout_secs: u64) -> anyhow::Result<Value> {
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(timeout_secs))
        .build()?;
    let url = format!("{}/chat", api_url.trim_end_matches('/'));

    let mut rows = Vec::new();
    let mut pos_total = 0usize;
    let mut pos_grounded = 0usize;
    let mut pos_cited = 0usize;
    let mut pos_kw_pass = 0usize;
    let mut pos_kw_total = 0usize;
    let mut neg_total = 0usize;
    let mut neg_grounded = 0usize;

    for q in queries {
        let resp = client
            .post(&url)
            .json(&json!({"message": q.query}))
            .send()?;
        let status = resp.status();
        let body: ChatResponse = resp.json().unwrap_or(ChatResponse {
            answer: None,
            grounded: None,
            citations: None,
            retrieval: None,
        });
        let grounded = body.grounded.unwrap_or(false);
        let citations = body.citations.clone().unwrap_or_default();
        let answer = body.answer.clone().unwrap_or_default().to_lowercase();

        let kw_missing: Vec<String> = q
            .answer_keywords
            .iter()
            .filter(|k| !answer.contains(&k.to_lowercase()))
            .cloned()
            .collect();
        let forbidden_hit: Vec<String> = q
            .must_not_contain
            .iter()
            .filter(|k| answer.contains(&k.to_lowercase()))
            .cloned()
            .collect();

        if q.category == "positive" {
            pos_total += 1;
            if grounded {
                pos_grounded += 1;
            }
            if !citations.is_empty() {
                pos_cited += 1;
            }
            if !q.answer_keywords.is_empty() {
                pos_kw_total += 1;
                if kw_missing.is_empty() {
                    pos_kw_pass += 1;
                }
            }
        } else {
            neg_total += 1;
            if grounded {
                neg_grounded += 1;
            }
        }

        rows.push(json!({
            "id": q.id, "query": q.query, "http": status.as_u16(),
            "grounded": grounded, "citations": citations.len(),
            "kw_missing": kw_missing, "forbidden_hit": forbidden_hit,
            "verdict": body.retrieval.as_ref().and_then(|r| r["verdict"].as_str()),
            "answer_preview": answer.chars().take(160).collect::<String>(),
        }));
        eprintln!(
            "answer-eval {:>4} grounded={grounded} citations={}",
            q.id,
            citations.len()
        );
    }

    Ok(json!({
        "api_url": api_url,
        "positive": {
            "total": pos_total,
            "grounded_rate": pct(pos_grounded, pos_total),
            "citation_rate": pct(pos_cited, pos_total),
            "keyword_pass_rate": pct(pos_kw_pass, pos_kw_total),
            "keyword_checked": pos_kw_total,
        },
        "negative": {
            "total": neg_total,
            "grounded_rate": pct(neg_grounded, neg_total),
        },
        "rows": rows,
    }))
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let corpus_dir = resolve_cli_path(&cli.corpus_dir);
    let queries_path = resolve_cli_path(&cli.queries);

    let docs = load_corpus(&corpus_dir)?;
    let mut queries = load_queries(&queries_path)?;
    if let Some(cat) = cli.category.as_deref() {
        queries.retain(|q| q.category == cat);
    }
    let index = Bm25Index::build(docs);
    let gate = gate_for(&cli);

    eprintln!(
        "corpus: {} chunks | queries: {} | gate: top_k={} min_conf={:.2} min_cov={:.2}",
        index.len(),
        queries.len(),
        gate.top_k,
        gate.min_confidence,
        gate.min_coverage
    );

    let results = run_retrieval_eval(&index, &queries, &gate, cli.dump_scores);
    let retrieval_summary = summarize(&results, &queries);

    let mut report = json!({
        "tool": "zion-rag-eval",
        "corpus_dir": corpus_dir.display().to_string(),
        "queries_file": queries_path.display().to_string(),
        "gate": {
            "top_k": gate.top_k,
            "min_confidence": gate.min_confidence,
            "min_coverage": gate.min_coverage,
        },
        "retrieval": retrieval_summary,
        "per_query": results.iter().zip(queries.iter()).map(|(r, q)| json!({
            "id": r.id, "category": r.category, "verdict": r.verdict,
            "query": q.query, "notes": q.notes,
            "top_confidence": r.top_confidence, "hit_rank": r.hit_rank,
            "hits": r.hits,
        })).collect::<Vec<_>>(),
    });

    if let Some(api) = cli.api_url.as_deref() {
        eprintln!("running answer-level eval against {api} …");
        let answer = answer_eval(api, &queries, cli.api_timeout_secs)?;
        report["answer_eval"] = answer;
    }

    // Human summary on stdout.
    let pos = &retrieval_summary["positive"];
    let neg = &retrieval_summary["negative"];
    println!("=== zion-rag-eval ===");
    println!(
        "queries: {} ({} positive / {} negative)",
        retrieval_summary["queries_total"],
        retrieval_summary["positives"],
        retrieval_summary["negatives"]
    );
    println!(
        "positive: hit@1={:.0}% hit@3={:.0}% MRR={:.3} grounded={:.0}% mean_conf={:.3}",
        pos["hit_at_1"].as_f64().unwrap_or(0.0) * 100.0,
        pos["hit_at_3"].as_f64().unwrap_or(0.0) * 100.0,
        pos["mrr"].as_f64().unwrap_or(0.0),
        pos["gate_grounded_rate"].as_f64().unwrap_or(0.0) * 100.0,
        pos["mean_top_confidence"].as_f64().unwrap_or(0.0),
    );
    println!(
        "negative: grounded={:.0}% (want ~0) reject={:.0}% mean_conf={:.3}",
        neg["gate_grounded_rate"].as_f64().unwrap_or(0.0) * 100.0,
        neg["gate_reject_rate"].as_f64().unwrap_or(0.0) * 100.0,
        neg["mean_top_confidence"].as_f64().unwrap_or(0.0),
    );
    let misses = retrieval_summary["misses"]
        .as_array()
        .map(|a| a.len())
        .unwrap_or(0);
    let false_g = retrieval_summary["false_grounds"]
        .as_array()
        .map(|a| a.len())
        .unwrap_or(0);
    println!("misses (positive, no expected hit): {misses} | false grounds: {false_g}");

    if let Some(path) = cli.json {
        fs::write(&path, serde_json::to_string_pretty(&report)?)?;
        eprintln!("report written to {}", path.display());
    }
    Ok(())
}
