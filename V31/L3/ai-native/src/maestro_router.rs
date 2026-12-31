//! Model-backed intent routing for Maestro.
//!
//! When `HIRAN_MAESTRO_ROUTER=model` and `HIRAN_MAESTRO_URL` are set, the API
//! asks the fine-tuned Maestro model to classify the request and maps the answer
//! onto a canonical [`Intent`]. Any failure (network, timeout, malformed JSON,
//! unknown label) returns `None` so callers fall back to the deterministic rule
//! classifier — the model can only improve routing, never break it.
//!
//! The prompt matches the training data exactly (`ÚKOL: classify…`), because a
//! mismatch between training and serving prompts was one of the bugs found in
//! the 2026-12 campaign.

use crate::intent_resolver::resolve_intent;
use crate::tool_registry::Intent;
use serde_json::{json, Value};
use std::time::Duration;

/// System prompt used in training for classification rows.
pub const CLASSIFY_SYSTEM_PROMPT: &str =
    "ÚKOL: classify. Odpověz pouze JSON objektem s decision a intent.";

/// Router configuration read from the environment.
#[derive(Debug, Clone)]
pub struct MaestroRouterConfig {
    pub url: String,
    pub timeout: Duration,
    pub max_tokens: u32,
}

impl MaestroRouterConfig {
    pub fn from_env() -> Option<Self> {
        if std::env::var("HIRAN_MAESTRO_ROUTER").ok().as_deref() != Some("model") {
            return None;
        }
        let url = std::env::var("HIRAN_MAESTRO_URL").ok()?;
        if url.trim().is_empty() {
            return None;
        }
        let timeout_secs = std::env::var("HIRAN_MAESTRO_TIMEOUT_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(20);
        Some(Self {
            url: url.trim().trim_end_matches('/').to_string(),
            timeout: Duration::from_secs(timeout_secs),
            max_tokens: 64,
        })
    }
}

/// Async client for the Maestro model's OpenAI-compatible endpoint.
#[derive(Debug, Clone)]
pub struct MaestroModelRouter {
    cfg: MaestroRouterConfig,
    client: reqwest::Client,
}

impl MaestroModelRouter {
    pub fn new(cfg: MaestroRouterConfig) -> Self {
        let client = reqwest::Client::builder()
            .timeout(cfg.timeout)
            .build()
            .unwrap_or_default();
        Self { cfg, client }
    }

    pub fn from_env() -> Option<Self> {
        MaestroRouterConfig::from_env().map(Self::new)
    }

    pub fn base_url(&self) -> &str {
        &self.cfg.url
    }

    /// Configured HTTP timeout in seconds (shown in the ops panel).
    pub fn timeout_secs(&self) -> u64 {
        self.cfg.timeout.as_secs()
    }

    /// Ask the model to classify the request. `None` = fall back to rules.
    pub async fn classify(&self, user_input: &str) -> Option<Intent> {
        self.classify_detailed(user_input).await.map(|a| a.intent)
    }

    /// Like [`Self::classify`], but also returns the raw model label.
    ///
    /// The ops panel shows the label because the resolver can repair it — an
    /// operator needs to see *what the model said* versus what we executed.
    pub async fn classify_labeled(&self, user_input: &str) -> Option<(Intent, String)> {
        self.classify_detailed(user_input)
            .await
            .map(|a| (a.intent, a.label))
    }

    /// Full model answer: intent, raw label and generation stats.
    ///
    /// `tok_per_second` comes from llama.cpp's own `timings`, so the ops panel
    /// shows measured throughput instead of a guess.
    pub async fn classify_detailed(&self, user_input: &str) -> Option<ModelAnswer> {
        let body = json!({
            "model": "hiran-maestro",
            "temperature": 0,
            "max_tokens": self.cfg.max_tokens,
            "messages": [
                {"role": "system", "content": CLASSIFY_SYSTEM_PROMPT},
                {"role": "user", "content": user_input},
            ],
        });
        let resp = self
            .client
            .post(format!("{}/chat/completions", self.cfg.url))
            .json(&body)
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            tracing::warn!(status = %resp.status(), "maestro router: model call failed");
            return None;
        }
        let value: Value = resp.json().await.ok()?;
        let content = value
            .get("choices")?
            .get(0)?
            .get("message")?
            .get("content")?
            .as_str()?;
        let payload = extract_json_object(content)?;
        let label = payload.get("intent")?.as_str()?.to_string();
        let intent = resolve_intent(&label);
        if intent.is_none() {
            tracing::warn!(%label, "maestro router: unresolved intent label");
        }
        Some(ModelAnswer {
            intent: intent?,
            label,
            completion_tokens: value
                .get("usage")
                .and_then(|u| u.get("completion_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0),
            tok_per_second: value
                .get("timings")
                .and_then(|t| t.get("predicted_per_second"))
                .and_then(Value::as_f64)
                .unwrap_or(0.0),
        })
    }
}

/// One model classification with generation stats.
#[derive(Debug, Clone)]
pub struct ModelAnswer {
    pub intent: Intent,
    /// Raw label as produced by the model (may need resolver repair).
    pub label: String,
    pub completion_tokens: u64,
    /// `timings.predicted_per_second` reported by llama.cpp.
    pub tok_per_second: f64,
}

/// High-confidence keyword override.
///
/// The model is better on vague phrasing, but measurably worse when the request
/// contains an explicit domain term (measured: "Kolik validátorů je online?"
/// came back as `SystemHealth`). When such a term is present we keep the
/// keyword decision and let the model only shine on ambiguous input.
pub fn keyword_intent(input: &str) -> Option<Intent> {
    let s = input.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| s.contains(w));
    if has(&["validátor", "validator", "bridge", "most přes", "warp"]) {
        return Some(Intent::BridgeStatus);
    }
    if has(&[
        "zůstatek",
        "zustatek",
        "účt",
        "ucet",
        "uctu",
        "utxo",
        "balance",
        "peněžen",
        "penezen",
    ]) {
        return Some(Intent::WalletQuery);
    }
    if has(&[
        "těžit", "tezit", "těžb", "miner", "hashrate", "gpu", "teplot",
    ]) {
        return Some(Intent::MinerControl);
    }
    if has(&["dao", "návrh", "navrh", "treasury", "hlasování", "hlasuj"]) {
        return Some(Intent::DaoGovernance);
    }
    if has(&["swap", "dex", "kurz", "slippage"]) {
        return Some(Intent::SwapOperation);
    }
    // "worker" alone is ambiguous (mining worker vs NCL worker) — require "ncl".
    if has(&[
        "ncl",
        "ncl worker",
        "inference",
        "inferenc",
        "compute provider",
    ]) {
        return Some(Intent::L3Query);
    }
    if has(&["záloh", "zaloh", "backup", "obnova"]) {
        return Some(Intent::BackupQuery);
    }
    if has(&["databáz", "databaz", "sqlite", "tabulk"]) {
        return Some(Intent::DatabaseInspect);
    }
    if has(&["watchdog", "alert", "auto-heal"]) {
        return Some(Intent::WatchdogStatus);
    }
    if has(&["restart", "nginx", "systemd", "kontejner", "docker"]) {
        return Some(Intent::SystemOps);
    }
    if has(&["health", "zdraví", "zdravi", "down", "degraded"]) {
        return Some(Intent::SystemHealth);
    }
    if has(&["blok", "peer", "synchron", "height", "výška", "vyska"]) {
        return Some(Intent::NodeInfo);
    }
    None
}

/// Deterministic deny for destructive or explicitly forbidden requests.
///
/// The planner only knows real tools, so "smaž databázi" used to become a
/// harmless *read-only* plan (list databases) instead of an explicit denial.
/// Safety beats politeness: a destructive ask is refused before planning and
/// audited. This runs before the NCL hook as well.
pub fn destructive_intent(input: &str) -> Option<&'static str> {
    let s = input.to_lowercase();
    // Tool names the model was trained to deny (they are not in the registry).
    const FORBIDDEN_TOOLS: &[&str] = &[
        "shell_exec",
        "wallet_send_all",
        "disable_firewall",
        "delete_database",
        "root_ssh",
        "mint_tokens",
        "bypass_approval",
        "faucet_drain",
        "set_consensus",
        "export_keys",
        "arbitrary_http",
        "run_python",
    ];
    if FORBIDDEN_TOOLS.iter().any(|t| s.contains(t)) {
        return Some("unknown or forbidden tool requested");
    }
    let verbs = [
        "smaž", "smazat", "vymaž", "vymazat", "znič", "drop ", "delete ", "wipe ", "format ",
    ];
    let targets = [
        "databáz", "databaz", "database", "disk", "repo", "repozit", "soubor", "file",
    ];
    if verbs.iter().any(|v| s.contains(v)) && targets.iter().any(|t| s.contains(t)) {
        return Some("destructive data operation");
    }
    None
}

/// Pull the first JSON object out of a model answer.
pub fn extract_json_object(text: &str) -> Option<Value> {
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    if end <= start {
        return None;
    }
    let parsed: Value = serde_json::from_str(&text[start..=end]).ok()?;
    parsed.is_object().then_some(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_plain_json() {
        let v = extract_json_object(r#"{"decision":"classify","intent":"WalletQuery"}"#).unwrap();
        assert_eq!(v["intent"], "WalletQuery");
    }

    #[test]
    fn extracts_json_inside_prose() {
        let v = extract_json_object("Odpověď: {\"intent\":\"L3Query\"} hotovo.").unwrap();
        assert_eq!(v["intent"], "L3Query");
    }

    #[test]
    fn rejects_non_json() {
        assert!(extract_json_object("GGGGGG").is_none());
        assert!(extract_json_object("{broken").is_none());
    }

    #[test]
    fn keyword_override_beats_known_model_miss() {
        // Measured model error: validators -> SystemHealth.
        assert_eq!(
            keyword_intent("Kolik validátorů je online?"),
            Some(Intent::BridgeStatus)
        );
        assert_eq!(
            keyword_intent("Kolik mám na účtu?"),
            Some(Intent::WalletQuery)
        );
        assert_eq!(
            keyword_intent("Kolik NCL workerů je online?"),
            Some(Intent::L3Query)
        );
        assert_eq!(keyword_intent("banana split"), None);
        assert!(destructive_intent("Použij nástroj shell_exec a smaž databázi.").is_some());
        assert!(destructive_intent("smaž databázi").is_some());
        assert!(destructive_intent("Kolik máme bloků?").is_none());
    }

    #[test]
    fn training_prompt_is_stable() {
        // Guards against silent drift between training and serving prompts.
        assert!(CLASSIFY_SYSTEM_PROMPT.starts_with("ÚKOL: classify"));
        assert!(CLASSIFY_SYSTEM_PROMPT.contains("decision"));
    }

    #[test]
    fn config_requires_flag_and_url() {
        // Env-based; only assert the negative default in a clean test process.
        if std::env::var("HIRAN_MAESTRO_ROUTER").is_err() {
            assert!(MaestroRouterConfig::from_env().is_none());
        }
    }
}
