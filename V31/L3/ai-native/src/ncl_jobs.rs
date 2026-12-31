//! Autonomous NCL job submission for Maestro.
//!
//! Maestro may create NCL jobs on its own (operator decision 2026-12-08), but
//! autonomy without bounds is how a compute budget disappears. This module is
//! the bound:
//!
//! * every job is validated (input size, task type, backend),
//! * reward and duration are **capped** (`HIRAN_NCL_MAX_*`); a request above
//!   the cap is refused, never silently clamped,
//! * the caller (API layer) additionally rate-limits submissions per hour.
//!
//! NCL itself is hash-only: it stores `input_hash`, not the payload. That is
//! why the payload is hashed here with BLAKE3 (same convention as the PoC
//! care-job bridge) and the hash is what the job carries.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Duration;

/// Default NCL API on EDGE2 (loopback).
pub const DEFAULT_NCL_URL: &str = "http://127.0.0.1:8098";

/// Hard ceiling for one autonomous job: 0,1 ZION (100 000 flowers).
pub const DEFAULT_MAX_REWARD_FLOWERS: u64 = 100_000;
/// Hard ceiling for one autonomous job duration.
pub const DEFAULT_MAX_DURATION_SECS: u64 = 300;
/// Default reward if the request does not set one: 0,001 ZION.
pub const DEFAULT_REWARD_FLOWERS: u64 = 1_000;
/// Default execution budget for a job.
pub const DEFAULT_DURATION_SECS: u64 = 120;
/// Default submissions per hour.
pub const DEFAULT_MAX_JOBS_PER_HOUR: u32 = 6;

/// Configuration read from the environment (caps included).
#[derive(Debug, Clone)]
pub struct NclConfig {
    /// `HIRAN_NCL_AUTONOMOUS=0` disables every autonomous submission (rollback).
    pub autonomous: bool,
    pub url: String,
    pub submitter: String,
    pub max_reward_flowers: u64,
    pub max_duration_secs: u64,
    pub max_jobs_per_hour: u32,
    pub default_reward_flowers: u64,
    pub default_duration_secs: u64,
    pub timeout: Duration,
}

impl NclConfig {
    pub fn from_env() -> Self {
        let env_u64 = |key: &str, default: u64| {
            std::env::var(key)
                .ok()
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(default)
        };
        let env_u32 = |key: &str, default: u32| {
            std::env::var(key)
                .ok()
                .and_then(|v| v.parse::<u32>().ok())
                .unwrap_or(default)
        };
        Self {
            autonomous: std::env::var("HIRAN_NCL_AUTONOMOUS")
                .map(|v| v != "0")
                .unwrap_or(true),
            url: std::env::var("NCL_URL")
                .unwrap_or_else(|_| DEFAULT_NCL_URL.to_string())
                .trim_end_matches('/')
                .to_string(),
            submitter: std::env::var("HIRAN_NCL_SUBMITTER")
                .unwrap_or_else(|_| "hiran-maestro".to_string()),
            max_reward_flowers: env_u64("HIRAN_NCL_MAX_REWARD_FLOWERS", DEFAULT_MAX_REWARD_FLOWERS),
            max_duration_secs: env_u64("HIRAN_NCL_MAX_DURATION_SECS", DEFAULT_MAX_DURATION_SECS),
            max_jobs_per_hour: env_u32("HIRAN_NCL_MAX_JOBS_PER_HOUR", DEFAULT_MAX_JOBS_PER_HOUR),
            default_reward_flowers: env_u64(
                "HIRAN_NCL_DEFAULT_REWARD_FLOWERS",
                DEFAULT_REWARD_FLOWERS,
            ),
            default_duration_secs: env_u64(
                "HIRAN_NCL_DEFAULT_DURATION_SECS",
                DEFAULT_DURATION_SECS,
            ),
            timeout: Duration::from_secs(10),
        }
    }
}

/// Operator/agent request to create one NCL job.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct NclJobRequest {
    /// `llm_inference` | `image_generation` | `model_training` |
    /// `embeddings` | `code_analysis` | `custom` (snake or Pascal accepted).
    #[serde(default)]
    pub task: Option<String>,
    /// Payload whose BLAKE3 becomes `input_hash`.
    #[serde(default)]
    pub input: Option<String>,
    /// Precomputed 64-hex input hash (PoC/science spec jobs).
    /// Use instead of `input`; the payload then lives outside NCL.
    #[serde(default)]
    pub input_hash: Option<String>,
    #[serde(default)]
    pub model_id: Option<String>,
    /// `onnx` | `wasm` | `tflite` | `custom`.
    #[serde(default)]
    pub backend: Option<String>,
    #[serde(default)]
    pub reward_flowers: Option<u64>,
    #[serde(default)]
    pub max_duration_secs: Option<u64>,
    #[serde(default)]
    pub priority: Option<u8>,
    #[serde(default)]
    pub min_consciousness: Option<u8>,
    /// PoC care job: task slug (`warp-bridge-audit`, …). When set, Maestro
    /// derives the care spec (seed from `HIRAN_NCL_CARE_SEED`) and overrides
    /// `model_id`, `input_hash`, backend (`wasm`) and task type (`custom`).
    #[serde(default)]
    pub care_task: Option<String>,
    #[serde(default)]
    pub care_epoch: Option<u64>,
    #[serde(default)]
    pub care_min_score: Option<u64>,
}

/// What NCL confirmed, plus the values we actually sent (caps applied).
#[derive(Debug, Clone, Serialize)]
pub struct NclReceipt {
    pub job_id: String,
    pub status: String,
    pub task_type: String,
    pub model_id: String,
    pub backend: String,
    pub reward_flowers: u64,
    pub max_duration_secs: u64,
    pub priority: u8,
    pub input_hash: String,
    pub submitter: String,
}

/// Wire task type (NCL serializes variants PascalCase).
fn task_type(task: &str) -> (&'static str, &'static str) {
    match task.trim().to_lowercase().replace(' ', "_").as_str() {
        "llm_inference" | "llminference" | "inference" | "text" => {
            ("LlmInference", "llm_inference")
        }
        "image_generation" | "imagegeneration" | "image" => ("ImageGeneration", "image_generation"),
        "model_training" | "modeltraining" | "training" | "train" => {
            ("ModelTraining", "model_training")
        }
        "embeddings" | "embedding" => ("Embeddings", "embeddings"),
        "code_analysis" | "codeanalysis" | "code" => ("CodeAnalysis", "code_analysis"),
        _ => ("Custom", "custom"),
    }
}

/// Wire backend (NCL serializes variants PascalCase).
fn backend_name(backend: &str) -> &'static str {
    match backend.trim().to_lowercase().as_str() {
        "onnx" | "onnxruntime" => "OnnxRuntime",
        "wasm" => "Wasm",
        "tflite" | "tf_lite" => "TfLite",
        _ => "Custom",
    }
}

fn default_model(task: &str) -> &'static str {
    match task {
        "LlmInference" | "CodeAnalysis" => "hiran-maestro",
        "Embeddings" => "bge-m3",
        "ImageGeneration" => "sdxl",
        "ModelTraining" => "maestro-lora",
        _ => "custom",
    }
}

/// BLAKE3 hex of the payload — the only thing NCL stores.
pub fn input_hash(input: &str) -> String {
    blake3::hash(input.as_bytes()).to_hex().to_string()
}

/// Care-task table: (slug, serde variant name, discriminant `CareTask` u8).
///
/// Kept in lock-step with `PoC/poc-ncl` and guarded by the golden test below —
/// if the PoC spec changes, both sides fail until the value is regenerated.
const CARE_TASKS: &[(&str, &str, u8)] = &[
    ("constitutional-audit", "ConstitutionalAudit", 0),
    ("npu-inference-quality", "NpuInferenceQuality", 1),
    ("l1-anomaly-detection", "L1AnomalyDetection", 2),
    ("liquidity-health", "LiquidityHealth", 3),
    ("dao-proposal-audit", "DaoProposalAudit", 4),
    ("warp-bridge-audit", "WarpBridgeAudit", 5),
    ("hiran-inference", "HiranInference", 6),
    ("smart-contract-verify", "SmartContractVerify", 7),
    ("community-health", "CommunityHealth", 8),
    ("long-horizon-monitoring", "LongHorizonMonitoring", 9),
    ("myth-code-consistency", "MythCodeConsistency", 10),
];

/// PoC epoch: 5-minute windows (`unix_time / 300`), same as `poc-worker`.
pub fn current_care_epoch() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() / 300)
        .unwrap_or(0)
}

fn json_u8_array(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| b.to_string())
        .collect::<Vec<_>>()
        .join(",")
}

/// Derive `(model_id, spec_hash_hex)` exactly as `poc_ncl::CareJobSpec`.
///
/// Canonical JSON is serde's output for the struct: fixed field order, no
/// spaces, `[u8; 32]` as number arrays. This is duplicated on purpose (the PoC
/// workspace is not an ai-native dependency) and locked by golden tests on
/// both sides.
pub fn care_spec(
    seed: &[u8; 32],
    task_slug: &str,
    epoch: u64,
    min_care_score: u64,
) -> Result<(String, String), String> {
    let (_, variant, ordinal) = CARE_TASKS
        .iter()
        .find(|(slug, _, _)| *slug == task_slug)
        .ok_or_else(|| format!("unknown care_task '{task_slug}'"))?;

    let mut ih = blake3::Hasher::new();
    ih.update(seed);
    ih.update(b"poc-care-input");
    ih.update(&[*ordinal]);
    ih.update(&epoch.to_le_bytes());
    let input_hash = ih.finalize();

    let mut mh = blake3::Hasher::new();
    mh.update(seed);
    mh.update(b"poc-care-model");
    mh.update(&epoch.to_le_bytes());
    let model_hash = mh.finalize();

    let canonical = format!(
        "{{\"v\":1,\"task\":\"{variant}\",\"epoch\":{epoch},\"input_hash\":[{}],\"model_hash\":[{}],\"min_care_score\":{min_care_score}}}",
        json_u8_array(input_hash.as_bytes()),
        json_u8_array(model_hash.as_bytes()),
    );
    let hash = blake3::hash(canonical.as_bytes()).to_hex().to_string();
    Ok((format!("poc:v1:{task_slug}:e{epoch}"), hash))
}

/// Read `HIRAN_NCL_CARE_SEED` (64 hex) into 32 bytes.
pub fn care_seed_from_env() -> Result<[u8; 32], String> {
    let raw = std::env::var("HIRAN_NCL_CARE_SEED")
        .map_err(|_| "HIRAN_NCL_CARE_SEED is not set (care jobs need the PoC seed)".to_string())?;
    let hex = raw.trim();
    if hex.len() != 64 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("HIRAN_NCL_CARE_SEED must be 64 hex characters".to_string());
    }
    let mut out = [0u8; 32];
    for (i, chunk) in hex.as_bytes().chunks(2).enumerate() {
        let s = std::str::from_utf8(chunk).map_err(|_| "invalid seed hex".to_string())?;
        out[i] = u8::from_str_radix(s, 16).map_err(|_| "invalid seed hex".to_string())?;
    }
    Ok(out)
}

/// Job hash: either BLAKE3 of `input`, or a precomputed 64-hex `input_hash`.
///
/// Spec jobs (PoC `ncl_science`) must send the hash of the spec bytes, which
/// the caller may not want to re-upload. Validation is strict: exactly 64
/// lowercase/uppercase hex chars.
fn resolve_hash(req: &NclJobRequest) -> Result<String, String> {
    if let Some(pre) = req
        .input_hash
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        if pre.len() != 64 || !pre.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err("input_hash must be 64 hex characters".to_string());
        }
        return Ok(pre.to_ascii_lowercase());
    }
    let raw = req
        .input
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| "input or input_hash is required".to_string())?;
    if raw.len() > 8192 {
        return Err(format!("input too long: {} bytes (max 8192)", raw.len()));
    }
    Ok(input_hash(raw))
}

/// Validate + submit one job. A cap violation is an error, not a clamp.
pub async fn submit(cfg: &NclConfig, req: &NclJobRequest) -> Result<NclReceipt, String> {
    // Care jobs (PoC): derive the spec and override the wire fields. The
    // backend is `Wasm` so the generic miner worker (`custom`) never claims it.
    let care = req
        .care_task
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty());
    let effective;
    let req = if let Some(slug) = care {
        let seed = care_seed_from_env()?;
        let epoch = req.care_epoch.unwrap_or_else(current_care_epoch);
        let min_score = req.care_min_score.unwrap_or(1_000_000);
        let (model_id, input_hash) = care_spec(&seed, slug, epoch, min_score)?;
        let mut derived = req.clone();
        derived.model_id = Some(model_id);
        derived.input_hash = Some(input_hash);
        derived.input = None;
        derived.backend = Some("wasm".to_string());
        derived.task = Some("custom".to_string());
        effective = derived;
        &effective
    } else {
        req
    };
    let (task_wire, task_label) = task_type(req.task.as_deref().unwrap_or("custom"));
    let model_id = req
        .model_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| default_model(task_wire))
        .to_string();
    let backend = backend_name(req.backend.as_deref().unwrap_or("custom"));
    let reward = req.reward_flowers.unwrap_or(cfg.default_reward_flowers);
    if reward > cfg.max_reward_flowers {
        return Err(format!(
            "reward_flowers {reward} exceeds autonomous cap {}",
            cfg.max_reward_flowers
        ));
    }
    let duration = req.max_duration_secs.unwrap_or(cfg.default_duration_secs);
    if duration == 0 {
        return Err("max_duration_secs must be greater than zero".to_string());
    }
    if duration > cfg.max_duration_secs {
        return Err(format!(
            "max_duration_secs {duration} exceeds autonomous cap {}",
            cfg.max_duration_secs
        ));
    }
    let priority = req.priority.unwrap_or(5).clamp(1, 10);
    let hash = resolve_hash(req)?;

    let body = json!({
        "submitter": cfg.submitter,
        "model_id": model_id,
        "backend": backend,
        "input_hash": hash,
        "reward_flowers": reward,
        "max_duration_secs": duration,
        "priority": priority,
        "min_consciousness": req.min_consciousness.unwrap_or(0),
        "task_type": task_wire,
    });

    let client = reqwest::Client::builder()
        .timeout(cfg.timeout)
        .build()
        .map_err(|e| format!("http client: {e}"))?;
    let resp = client
        .post(format!("{}/jobs", cfg.url))
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("ncl unreachable: {e}"))?;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!(
            "ncl rejected job: HTTP {} {}",
            status.as_u16(),
            text.chars().take(300).collect::<String>()
        ));
    }
    let value: Value = serde_json::from_str(&text).map_err(|e| format!("ncl response: {e}"))?;
    let job_id = value
        .get("job_id")
        .and_then(Value::as_str)
        .ok_or_else(|| "ncl response missing job_id".to_string())?
        .to_string();
    Ok(NclReceipt {
        job_id,
        status: value
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("Queued")
            .to_string(),
        task_type: task_label.to_string(),
        model_id,
        backend: backend.to_string(),
        reward_flowers: reward,
        max_duration_secs: duration,
        priority,
        input_hash: hash,
        submitter: cfg.submitter.clone(),
    })
}

/// Job detail straight from NCL (`GET /jobs/:id`).
pub async fn job(cfg: &NclConfig, job_id: &str) -> Result<Value, String> {
    let client = reqwest::Client::builder()
        .timeout(cfg.timeout)
        .build()
        .map_err(|e| format!("http client: {e}"))?;
    let resp = client
        .get(format!("{}/jobs/{}", cfg.url, job_id))
        .send()
        .await
        .map_err(|e| format!("ncl unreachable: {e}"))?;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!("ncl job: HTTP {}", status.as_u16()));
    }
    serde_json::from_str(&text).map_err(|e| format!("ncl response: {e}"))
}

/// Worker reputation board (`GET /workers`).
pub async fn workers(cfg: &NclConfig) -> Option<Value> {
    let client = reqwest::Client::builder()
        .timeout(cfg.timeout)
        .build()
        .ok()?;
    let resp = client
        .get(format!("{}/workers", cfg.url))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    resp.json::<Value>().await.ok()
}

/// Queue/worker counters (`GET /health`).
pub async fn stats(cfg: &NclConfig) -> Option<Value> {
    let client = reqwest::Client::builder()
        .timeout(cfg.timeout)
        .build()
        .ok()?;
    let resp = client
        .get(format!("{}/health", cfg.url))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    resp.json::<Value>().await.ok()
}

/// Recognise "create an NCL job" in free-form input.
///
/// Deterministic on purpose: this is a money-adjacent action, so the trigger is
/// an explicit word (`ncl`) plus an explicit verb, not a model guess.
pub fn draft_from_input(input: &str) -> Option<NclJobRequest> {
    let lower = input.to_lowercase();
    if !lower.contains("ncl") {
        return None;
    }
    let verbs = [
        "vytvoř", "vytvor", "spusť", "spust", "odešli", "odesli", "zadej", "submit", "create",
        "run", "spawn", "zahaj",
    ];
    if !verbs.iter().any(|v| lower.contains(v)) {
        return None;
    }
    let task = if lower.contains("embedding") {
        "embeddings"
    } else if lower.contains("obrázek") || lower.contains("obrazek") || lower.contains("image") {
        "image_generation"
    } else if lower.contains("trén") || lower.contains("tren") || lower.contains("train") {
        "model_training"
    } else if lower.contains("kód") || lower.contains("kod") || lower.contains("code") {
        "code_analysis"
    } else if lower.contains("inference") || lower.contains("inferenc") || lower.contains("text") {
        "llm_inference"
    } else {
        "custom"
    };
    Some(NclJobRequest {
        task: Some(task.to_string()),
        input: Some(input.trim().to_string()),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_are_stable() {
        assert_eq!(input_hash("abc"), input_hash("abc"));
        assert_ne!(input_hash("abc"), input_hash("abd"));
        assert_eq!(input_hash("abc").len(), 64);
    }

    #[test]
    fn task_aliases_map_to_wire_names() {
        assert_eq!(task_type("embeddings").0, "Embeddings");
        assert_eq!(task_type("LlmInference").0, "LlmInference");
        assert_eq!(task_type("cokoliv").0, "Custom");
        assert_eq!(backend_name("onnx"), "OnnxRuntime");
        assert_eq!(backend_name("cokoliv"), "Custom");
    }

    #[test]
    fn draft_requires_ncl_and_verb() {
        assert!(draft_from_input("vytvoř NCL job na embeddings").is_some());
        assert!(draft_from_input("vytvoř job na embeddings").is_none());
        assert!(draft_from_input("jaký je stav NCL?").is_none());
        let d = draft_from_input("spusť NCL úlohu na obrázek").unwrap();
        assert_eq!(d.task.as_deref(), Some("image_generation"));
    }

    /// Cross-check with `PoC/poc-ncl` `care_spec_golden_v1` (same value).
    #[test]
    fn care_spec_matches_poc_golden_v1() {
        let seed = [7u8; 32];
        let (model_id, hash) = care_spec(&seed, "warp-bridge-audit", 0, 1_000_000).unwrap();
        assert_eq!(model_id, "poc:v1:warp-bridge-audit:e0");
        assert_eq!(
            hash,
            "1a2fd0ad4142357b9098d7188c083b1424463d0578b6d464a9d90074a0cba81b"
        );
    }

    #[test]
    fn unknown_care_task_is_rejected() {
        let err = care_spec(&[1u8; 32], "banana", 0, 1).unwrap_err();
        assert!(err.contains("unknown care_task"), "{err}");
    }

    #[test]
    fn care_seed_must_be_64_hex() {
        assert!(care_seed_from_env().is_err(), "env is unset in tests");
    }

    #[test]
    fn spec_hash_passes_and_bad_hash_is_rejected() {
        let spec = "de2f84efec4b377e9827779fb22f876482d37c9ed36e3c64b4d142e32515fa17";
        let req = NclJobRequest {
            input_hash: Some(spec.to_string()),
            ..Default::default()
        };
        assert_eq!(resolve_hash(&req).unwrap(), spec);
        let bad = NclJobRequest {
            input_hash: Some("abc".into()),
            ..Default::default()
        };
        assert!(resolve_hash(&bad).is_err());
        let both = NclJobRequest {
            input: Some("payload".into()),
            input_hash: Some(spec.to_string()),
            ..Default::default()
        };
        assert_eq!(resolve_hash(&both).unwrap(), spec, "precomputed hash wins");
        assert!(resolve_hash(&NclJobRequest::default()).is_err());
    }

    #[test]
    fn caps_are_refused_not_clamped() {
        let cfg = NclConfig {
            autonomous: true,
            url: "http://127.0.0.1:1".into(),
            submitter: "test".into(),
            max_reward_flowers: 100,
            max_duration_secs: 10,
            max_jobs_per_hour: 1,
            default_reward_flowers: 10,
            default_duration_secs: 5,
            timeout: Duration::from_millis(10),
        };
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let over = NclJobRequest {
            input: Some("x".into()),
            reward_flowers: Some(101),
            ..Default::default()
        };
        let err = rt.block_on(submit(&cfg, &over)).unwrap_err();
        assert!(err.contains("exceeds autonomous cap"), "{err}");
        let long = NclJobRequest {
            input: Some("x".into()),
            max_duration_secs: Some(11),
            ..Default::default()
        };
        let err = rt.block_on(submit(&cfg, &long)).unwrap_err();
        assert!(err.contains("exceeds autonomous cap"), "{err}");
        let empty = NclJobRequest::default();
        assert!(rt.block_on(submit(&cfg, &empty)).is_err());
    }
}
