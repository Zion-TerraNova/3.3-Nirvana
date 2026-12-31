//! X-API-Key auth via ZIS `/api/keys/verify` + in-memory plan cache +
//! per-key rate limiting (rpm + daily token quota per plan tier).

use crate::{
    error::{ApiError, ApiResult},
    meter::{key_hash, Meter, Plan},
};
use axum::http::{HeaderMap, StatusCode};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use std::{
    collections::{HashMap, VecDeque},
    sync::Mutex,
    time::{Duration, Instant},
};

const AGENT_KEY_PREFIX: &str = "zag_";
// ZIS currently issues read/trade/mining/oasis:act. Inference is a read-style
// compute operation and is budgeted separately; require the existing read scope.
const INFERENCE_SCOPE: &str = "read";

#[derive(Debug, Clone)]
pub struct VerifiedKey {
    pub key_hash: String,
    pub user_id: String,
    pub plan: Plan,
}

#[derive(Deserialize)]
struct VerifyResponse {
    valid: bool,
    user: Option<VerifyUser>,
    agent: Option<AgentMetadata>,
}

#[derive(Deserialize)]
struct VerifyUser {
    id: String,
}

/// ZIS agent sub-account claims. Budget units are decimal strings because ZIS
/// stores BigInt values; keeping them as strings avoids overflow/truncation.
#[derive(Debug, Clone, Deserialize)]
struct AgentMetadata {
    id: String,
    scopes: Vec<String>,
    #[serde(rename = "expiresAt")]
    expires_at: DateTime<Utc>,
    budgets: Vec<AgentBudget>,
}

#[derive(Debug, Clone, Deserialize)]
struct AgentBudget {
    currency: String,
    period: String,
    #[serde(rename = "limitUnits")]
    limit_units: String,
    #[serde(rename = "spentUnits")]
    spent_units: String,
}

#[derive(Clone)]
struct CacheEntry {
    user_id: String,
    agent: Option<AgentMetadata>,
    at: Instant,
}

pub struct Auth {
    client: reqwest::Client,
    verify_url: String,
    ttl: Duration,
    cache: Mutex<HashMap<String, CacheEntry>>,
    /// Per-key sliding window of request timestamps (rpm enforcement).
    windows: Mutex<HashMap<String, VecDeque<Instant>>>,
}

impl Auth {
    pub fn new(verify_url: &str, ttl_secs: u64) -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_default();
        Self {
            client,
            verify_url: verify_url.to_string(),
            ttl: Duration::from_secs(ttl_secs),
            cache: Mutex::new(HashMap::new()),
            windows: Mutex::new(HashMap::new()),
        }
    }

    /// Extract the API key from `X-API-Key` or `Authorization: Bearer`.
    pub fn extract_key(headers: &HeaderMap) -> ApiResult<String> {
        if let Some(v) = headers.get("x-api-key").and_then(|v| v.to_str().ok()) {
            let k = v.trim();
            if !k.is_empty() {
                return Ok(k.to_string());
            }
        }
        if let Some(v) = headers.get("authorization").and_then(|v| v.to_str().ok()) {
            if let Some(rest) = v.strip_prefix("Bearer ") {
                let k = rest.trim();
                if !k.is_empty() {
                    return Ok(k.to_string());
                }
            }
        }
        Err(ApiError::unauthorized(
            "Missing API key — send X-API-Key or Authorization: Bearer",
        ))
    }

    /// Verify key against ZIS (positive cache), resolve plan tier, and enforce
    /// the inference authorization carried by agent sub-account keys.
    pub async fn verify(&self, key: &str, meter: &Meter) -> ApiResult<VerifiedKey> {
        let kh = key_hash(key);

        if let Some(entry) = self.cached_identity(&kh)? {
            return Ok(VerifiedKey {
                plan: meter.get_plan(&kh),
                key_hash: kh,
                user_id: entry.user_id,
            });
        }

        let resp = self
            .client
            .post(&self.verify_url)
            .json(&serde_json::json!({ "apiKey": key }))
            .send()
            .await
            .map_err(|e| {
                tracing::warn!(error = %e, "ZIS verify transport failed");
                ApiError::server("auth backend unreachable")
            })?;

        if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            return Err(ApiError::unauthorized("Invalid API key"));
        }
        if !resp.status().is_success() {
            tracing::warn!(status = %resp.status(), "ZIS verify unexpected status");
            return Err(ApiError::server("auth backend error"));
        }
        let vr: VerifyResponse = resp
            .json()
            .await
            .map_err(|_| ApiError::server("auth backend malformed response"))?;
        if !vr.valid {
            return Err(ApiError::unauthorized("Invalid API key"));
        }
        let user = vr
            .user
            .ok_or_else(|| ApiError::unauthorized("Invalid API key"))?;
        let agent = vr.agent;

        // A zag_* bearer must never be silently downgraded to a full-account
        // key if ZIS omits or malforms its agent claims.
        if key.starts_with(AGENT_KEY_PREFIX) && agent.is_none() {
            return Err(ApiError::unauthorized("Agent key metadata missing"));
        }
        if let Some(agent) = &agent {
            validate_agent(agent)?;
            tracing::debug!(agent_id = %agent.id, "verified ZIS agent for inference");
        }

        let entry = CacheEntry {
            user_id: user.id.clone(),
            agent,
            at: Instant::now(),
        };
        self.cache.lock().unwrap().insert(kh.clone(), entry);
        Ok(VerifiedKey {
            plan: meter.get_plan(&kh),
            key_hash: kh,
            user_id: user.id,
        })
    }

    fn cached_identity(&self, kh: &str) -> ApiResult<Option<CacheEntry>> {
        let mut cache = self.cache.lock().unwrap();
        let Some(entry) = cache.get(kh) else {
            return Ok(None);
        };
        if entry.at.elapsed() >= self.ttl {
            cache.remove(kh);
            return Ok(None);
        }
        // Claims can expire or exhaust their budget before the cache TTL does.
        // Revalidate on every hit rather than trusting the cached timestamp.
        if let Some(agent) = &entry.agent {
            validate_agent(agent)?;
        }
        Ok(Some(entry.clone()))
    }

    /// Sliding-window rpm + persisted daily-token quota.
    /// Returns Err(429) with OpenAI shape when exceeded.
    pub fn check_limits(&self, vk: &VerifiedKey, meter: &Meter) -> ApiResult<()> {
        let (rpm, tok_per_day) = vk.plan.limits();

        let mut windows = self.windows.lock().unwrap();
        let w = windows.entry(vk.key_hash.clone()).or_default();
        let cutoff = Instant::now() - Duration::from_secs(60);
        while w.front().is_some_and(|t| *t < cutoff) {
            w.pop_front();
        }
        if w.len() as u32 >= rpm {
            return Err(ApiError::rate_limited(format!(
                "rate limit: {} req/min on {} plan",
                rpm,
                vk.plan.as_str()
            )));
        }
        w.push_back(Instant::now());
        drop(windows);

        let used = meter.tokens_today(&vk.key_hash);
        if used >= tok_per_day {
            return Err(ApiError::rate_limited(format!(
                "daily token quota exhausted on {} plan ({} used)",
                vk.plan.as_str(),
                used
            )));
        }
        Ok(())
    }
}

fn validate_agent(agent: &AgentMetadata) -> ApiResult<()> {
    if agent.expires_at <= Utc::now() {
        return Err(ApiError::unauthorized("Agent key expired"));
    }
    if !agent.scopes.iter().any(|scope| scope == INFERENCE_SCOPE) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "permission_error",
            "Agent key lacks read scope required for inference",
        ));
    }
    for budget in &agent.budgets {
        let limit = normalized_decimal(&budget.limit_units)
            .ok_or_else(|| ApiError::server("auth backend malformed agent budget limit"))?;
        let spent = normalized_decimal(&budget.spent_units)
            .ok_or_else(|| ApiError::server("auth backend malformed agent budget spend"))?;
        if decimal_gte(spent, limit) {
            return Err(ApiError::rate_limited(format!(
                "agent {} {} budget exhausted",
                budget.currency, budget.period
            )));
        }
    }
    Ok(())
}

/// Return a canonical unsigned decimal without converting through a fixed-size
/// integer. ZIS BigInt budgets may be larger than u64/u128.
fn normalized_decimal(raw: &str) -> Option<&str> {
    if raw.is_empty() || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let normalized = raw.trim_start_matches('0');
    Some(if normalized.is_empty() {
        "0"
    } else {
        normalized
    })
}

fn decimal_gte(left: &str, right: &str) -> bool {
    left.len() > right.len() || (left.len() == right.len() && left >= right)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        lease::{LeaseStore, LEASE_PREFIX},
        models::Catalog,
        proxy::AppState,
        routes,
    };
    use axum::{extract::State, http::HeaderValue, Json};
    use chrono::Duration as ChronoDuration;
    use serde_json::{json, Value};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
        task::JoinHandle,
    };

    const AGENT_KEY: &str = "zag_0123456789abcdef";

    struct MockZis {
        url: String,
        requests: Arc<AtomicUsize>,
        task: JoinHandle<()>,
    }

    impl Drop for MockZis {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    async fn mock_zis(response: Value) -> MockZis {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/verify", listener.local_addr().unwrap());
        let requests = Arc::new(AtomicUsize::new(0));
        let request_count = requests.clone();
        let task = tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                read_http_request(&mut socket).await;
                request_count.fetch_add(1, Ordering::SeqCst);
                let body = response.to_string();
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = socket.write_all(reply.as_bytes()).await;
            }
        });
        MockZis {
            url,
            requests,
            task,
        }
    }

    async fn read_http_request(socket: &mut TcpStream) {
        let mut request = Vec::new();
        let mut chunk = [0u8; 2048];
        loop {
            let read = socket.read(&mut chunk).await.unwrap();
            if read == 0 {
                break;
            }
            request.extend_from_slice(&chunk[..read]);
            let Some(headers_end) = request.windows(4).position(|window| window == b"\r\n\r\n")
            else {
                continue;
            };
            let headers = String::from_utf8_lossy(&request[..headers_end]);
            let content_length = headers
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    if name.eq_ignore_ascii_case("content-length") {
                        value.trim().parse::<usize>().ok()
                    } else {
                        None
                    }
                })
                .unwrap_or(0);
            if request.len() >= headers_end + 4 + content_length {
                break;
            }
        }
    }

    fn agent_response(
        scopes: &[&str],
        expires_at: DateTime<Utc>,
        limit_units: &str,
        spent_units: &str,
    ) -> Value {
        json!({
            "valid": true,
            "user": { "id": "user-1" },
            "agent": {
                "id": "agent-1",
                "scopes": scopes,
                "expiresAt": expires_at.to_rfc3339(),
                "budgets": [{
                    "currency": "USD-EQ",
                    "period": "daily",
                    "limitUnits": limit_units,
                    "spentUnits": spent_units,
                }],
            }
        })
    }

    fn meter() -> Meter {
        Meter::open(":memory:").unwrap()
    }

    fn app_state(auth: Auth) -> Arc<AppState> {
        Arc::new(AppState {
            auth,
            catalog: Catalog::load("/nonexistent/models.json", 30).unwrap(),
            meter: meter(),
            leases: LeaseStore::new(),
            client: reqwest::Client::new(),
            timeout: Duration::from_secs(1),
            fallback_timeout: Duration::from_secs(1),
            admin_key_hash: None,
            stripe: None,
        })
    }

    fn agent_headers() -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert("x-api-key", HeaderValue::from_static(AGENT_KEY));
        headers
    }

    #[test]
    fn extract_key_header_paths() {
        let mut h = HeaderMap::new();
        h.insert("x-api-key", HeaderValue::from_static("zis_aaa"));
        assert_eq!(Auth::extract_key(&h).unwrap(), "zis_aaa");
        let mut h2 = HeaderMap::new();
        h2.insert("authorization", HeaderValue::from_static("Bearer zis_bbb"));
        assert_eq!(Auth::extract_key(&h2).unwrap(), "zis_bbb");
        assert!(Auth::extract_key(&HeaderMap::new()).is_err());
    }

    #[test]
    fn rpm_window_limits() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let meter = Meter::open(tmp.path().to_str().unwrap()).unwrap();
        let auth = Auth::new("http://127.0.0.1:1/verify", 60);
        let vk = VerifiedKey {
            key_hash: key_hash("k"),
            user_id: "u".into(),
            plan: Plan::Free,
        };
        for _ in 0..20 {
            auth.check_limits(&vk, &meter).unwrap();
        }
        assert!(auth.check_limits(&vk, &meter).is_err());
    }

    #[tokio::test]
    async fn agent_without_read_scope_is_forbidden() {
        let zis = mock_zis(agent_response(
            &[],
            Utc::now() + ChronoDuration::hours(1),
            "100",
            "0",
        ))
        .await;
        let auth = Auth::new(&zis.url, 60);
        let err = auth.verify(AGENT_KEY, &meter()).await.unwrap_err();
        assert_eq!(err.status, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn expired_agent_is_unauthorized() {
        let zis = mock_zis(agent_response(
            &["read"],
            Utc::now() - ChronoDuration::seconds(1),
            "100",
            "0",
        ))
        .await;
        let auth = Auth::new(&zis.url, 60);
        let err = auth.verify(AGENT_KEY, &meter()).await.unwrap_err();
        assert_eq!(err.status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn zero_or_exhausted_agent_budget_is_rate_limited() {
        for (limit, spent) in [("0", "0"), ("100", "100"), ("100", "101")] {
            let zis = mock_zis(agent_response(
                &["read"],
                Utc::now() + ChronoDuration::hours(1),
                limit,
                spent,
            ))
            .await;
            let auth = Auth::new(&zis.url, 60);
            let err = auth.verify(AGENT_KEY, &meter()).await.unwrap_err();
            assert_eq!(err.status, StatusCode::TOO_MANY_REQUESTS);
        }
    }

    #[tokio::test]
    async fn valid_agent_scope_and_budget_passes() {
        let zis = mock_zis(agent_response(
            &["read", "trade"],
            Utc::now() + ChronoDuration::hours(1),
            "000100",
            "99",
        ))
        .await;
        let auth = Auth::new(&zis.url, 60);
        let meter = meter();
        let vk = auth.verify(AGENT_KEY, &meter).await.unwrap();
        assert_eq!(vk.user_id, "user-1");
        auth.check_limits(&vk, &meter).unwrap();
    }

    #[tokio::test]
    async fn lease_mint_enforces_agent_scope_expiry_and_budget() {
        let future = Utc::now() + ChronoDuration::hours(1);
        let past = Utc::now() - ChronoDuration::seconds(1);
        let cases = [
            (
                agent_response(&[], future, "100", "0"),
                StatusCode::FORBIDDEN,
            ),
            (
                agent_response(&["read"], past, "100", "0"),
                StatusCode::UNAUTHORIZED,
            ),
            (
                agent_response(&["read"], future, "0", "0"),
                StatusCode::TOO_MANY_REQUESTS,
            ),
        ];
        for (response, expected) in cases {
            let zis = mock_zis(response).await;
            let state = app_state(Auth::new(&zis.url, 60));
            let err = routes::mint_lease(State(state), agent_headers(), None)
                .await
                .unwrap_err();
            assert_eq!(err.status, expected);
        }
    }

    #[tokio::test]
    async fn valid_agent_can_mint_lease() {
        let zis = mock_zis(agent_response(
            &["read"],
            Utc::now() + ChronoDuration::hours(1),
            "100",
            "10",
        ))
        .await;
        let state = app_state(Auth::new(&zis.url, 60));
        let Json(body) = routes::mint_lease(State(state), agent_headers(), None)
            .await
            .unwrap();
        assert!(body["lease_token"]
            .as_str()
            .is_some_and(|token| token.starts_with(LEASE_PREFIX)));
    }

    #[tokio::test]
    async fn agent_key_without_agent_metadata_is_not_downgraded() {
        let zis = mock_zis(json!({ "valid": true, "user": { "id": "user-1" } })).await;
        let auth = Auth::new(&zis.url, 60);
        let err = auth.verify(AGENT_KEY, &meter()).await.unwrap_err();
        assert_eq!(err.status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn full_account_key_still_verifies_without_agent_metadata() {
        let zis = mock_zis(json!({ "valid": true, "user": { "id": "user-1" } })).await;
        let auth = Auth::new(&zis.url, 60);
        let vk = auth.verify("zis_regular", &meter()).await.unwrap();
        assert_eq!(vk.user_id, "user-1");
    }

    #[tokio::test]
    async fn cache_preserves_agent_metadata_and_rechecks_expiry() {
        let expires_at = Utc::now() + ChronoDuration::hours(1);
        let zis = mock_zis(agent_response(&["read"], expires_at, "100", "10")).await;
        let auth = Auth::new(&zis.url, 60);
        let meter = meter();
        auth.verify(AGENT_KEY, &meter).await.unwrap();

        let cached = auth.cached_identity(&key_hash(AGENT_KEY)).unwrap().unwrap();
        let agent = cached.agent.unwrap();
        assert_eq!(agent.id, "agent-1");
        assert_eq!(agent.scopes, ["read"]);
        assert_eq!(agent.expires_at, expires_at);
        assert_eq!(agent.budgets[0].limit_units, "100");
        assert_eq!(agent.budgets[0].spent_units, "10");

        // A cache hit must still honor claims even if the upstream is gone.
        zis.task.abort();
        auth.verify(AGENT_KEY, &meter).await.unwrap();
        assert_eq!(zis.requests.load(Ordering::SeqCst), 1);

        auth.cache
            .lock()
            .unwrap()
            .get_mut(&key_hash(AGENT_KEY))
            .unwrap()
            .agent
            .as_mut()
            .unwrap()
            .expires_at = Utc::now() - ChronoDuration::seconds(1);
        let err = auth.verify(AGENT_KEY, &meter).await.unwrap_err();
        assert_eq!(err.status, StatusCode::UNAUTHORIZED);
        assert_eq!(zis.requests.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn cache_ttl_expires_and_reverifies() {
        let zis = mock_zis(agent_response(
            &["read"],
            Utc::now() + ChronoDuration::hours(1),
            "100",
            "10",
        ))
        .await;
        let auth = Auth::new(&zis.url, 0);
        let meter = meter();
        auth.verify(AGENT_KEY, &meter).await.unwrap();
        auth.verify(AGENT_KEY, &meter).await.unwrap();
        assert_eq!(zis.requests.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn bigint_budgets_do_not_overflow() {
        let zis = mock_zis(agent_response(
            &["read"],
            Utc::now() + ChronoDuration::hours(1),
            "18446744073709551617",
            "18446744073709551616",
        ))
        .await;
        let auth = Auth::new(&zis.url, 60);
        auth.verify(AGENT_KEY, &meter()).await.unwrap();
    }
}
