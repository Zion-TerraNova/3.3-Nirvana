//! Minimal ZIS (ZION Identity Service) client for the DAO API.
//!
//! Resolves a `zion_session` cookie into a [`ZisUser`] by calling the ZIS
//! `/api/auth/me` endpoint. Used to authenticate governance actions (votes,
//! proposal creation) for regular users without exposing the operator API key.

use std::time::Duration;

use serde::Deserialize;

/// A wallet address linked to a ZIS account.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZisLinkedAddress {
    pub address: String,
    pub chain_type: String,
    pub chain_id: Option<String>,
    /// D-093 migration phase: `pending` or `migrated` (terminal `burned` also
    /// treated as terminal for safety). Wire field: `migrationStatus`.
    #[serde(default, alias = "migration_status")]
    pub migration_status: Option<String>,
    /// Address that replaces a migrated legacy address. Set by ZIS even during
    /// the `pending` phase, so its presence marks the link as superseded for
    /// governance snapshots. Wire field: `replacedByAddress`.
    #[serde(default, alias = "replaced_by_address")]
    pub replaced_by_address: Option<String>,
}

fn is_zion_prefix(address: &str) -> bool {
    address.starts_with("zion1") || address.starts_with("zpq1")
}

fn is_superseded(link: &ZisLinkedAddress) -> bool {
    let replaced = link
        .replaced_by_address
        .as_deref()
        .map(str::trim)
        .is_some_and(|s| !s.is_empty());
    let terminal = link
        .migration_status
        .as_deref()
        .is_some_and(|s| s.eq_ignore_ascii_case("migrated") || s.eq_ignore_ascii_case("burned"));
    replaced || terminal
}

fn is_active_l1_link(link: &ZisLinkedAddress) -> bool {
    (link.chain_type.eq_ignore_ascii_case("zion-l1")
        || link.chain_type.eq_ignore_ascii_case("zion-l1-pqc"))
        && is_zion_prefix(&link.address)
        && !is_superseded(link)
}

/// Resolved ZIS identity.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZisUser {
    pub id: String,
    pub primary_address: String,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub linked_addresses: Vec<ZisLinkedAddress>,
}

impl ZisUser {
    /// The user's active ZION L1 address for voting/proposing, or `None` when
    /// the account has no non-superseded ZION address.
    ///
    /// Priority (deterministic):
    /// 1. Explicit ZION `primary_address` (`zion1…`/`zpq1…`) not superseded in
    ///    `linked_addresses`.
    /// 2. First active linked `zpq1…` (`zion-l1-pqc` / `zion-l1`) — avoids
    ///    returning a swept legacy address when QZION exists.
    /// 3. `replacedByAddress` (`zpq1…`) of a superseded link when the target is
    ///    not itself present in `linked_addresses`.
    /// 4. First active linked legacy `zion1…` (`zion-l1`).
    ///
    /// Never falls back to non-ZION primaries (`google:…`, `0x…`).
    pub fn zion_address(&self) -> Option<&str> {
        let primary = self.primary_address.as_str();
        if is_zion_prefix(primary)
            && !self
                .linked_addresses
                .iter()
                .any(|link| link.address == primary && is_superseded(link))
        {
            return Some(primary);
        }

        if let Some(link) = self
            .linked_addresses
            .iter()
            .find(|link| is_active_l1_link(link) && link.address.starts_with("zpq1"))
        {
            return Some(link.address.as_str());
        }

        if let Some(target) = self.linked_addresses.iter().find_map(|link| {
            let target = link.replaced_by_address.as_deref()?.trim();
            (is_superseded(link) && target.starts_with("zpq1")).then_some(target)
        }) {
            return Some(target);
        }

        if let Some(link) = self
            .linked_addresses
            .iter()
            .find(|link| is_active_l1_link(link) && link.address.starts_with("zion1"))
        {
            return Some(link.address.as_str());
        }

        None
    }
}

#[derive(Clone)]
pub struct ZisClient {
    pub enabled: bool,
    pub zis_url: String,
    http: reqwest::Client,
    timeout: Duration,
}

impl ZisClient {
    pub fn new(enabled: bool, zis_url: impl Into<String>) -> Self {
        Self {
            enabled,
            zis_url: zis_url.into(),
            http: reqwest::Client::new(),
            timeout: Duration::from_secs(5),
        }
    }

    /// Resolve a `zion_session` cookie value into a user, or `None` when the
    /// session is missing/invalid or ZIS is unreachable.
    pub async fn resolve_session(&self, cookie_value: &str) -> Option<ZisUser> {
        if !self.enabled {
            return None;
        }
        let url = format!("{}/api/auth/me", self.zis_url.trim_end_matches('/'));
        let res = self
            .http
            .get(&url)
            .header("Cookie", format!("zion_session={cookie_value}"))
            .timeout(self.timeout)
            .send()
            .await
            .ok()?;
        if !res.status().is_success() {
            return None;
        }
        res.json::<ZisUser>().await.ok()
    }
}

/// Extract the `zion_session` cookie value from a Cookie header string.
pub fn session_cookie(cookie_header: &str) -> Option<&str> {
    cookie_header
        .split(';')
        .map(str::trim)
        .find_map(|c| c.strip_prefix("zion_session="))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_cookie_parse() {
        assert_eq!(session_cookie("zion_session=abc123"), Some("abc123"));
        assert_eq!(
            session_cookie("foo=1; zion_session=xyz ; bar=2"),
            Some("xyz")
        );
        assert_eq!(session_cookie("foo=1; bar=2"), None);
    }

    const LEGACY_OLD: &str = "zion1s0t7f8q680t4h6v7g240p4k7g2s0a4z8g3cc5h5";
    const QZION_NEW: &str = "zpq1m65a20y3zaqnnjrmkgdg5us5pvgsdtzdw36zeh45un9r6ecx8ja7dk04tsv3x9";
    const LEGACY_OTHER: &str = "zion1s0t7f8q680t4h6v7g240p4k7g2s0a4z8g3cc5h6";

    fn user_from(value: serde_json::Value) -> ZisUser {
        serde_json::from_value(value).expect("valid ZisUser JSON")
    }

    #[test]
    fn migrated_legacy_primary_selects_new_qzion_link() {
        // Case 1: old migrated zion1 primary + new zpq1m65 zion-l1-pqc link.
        let user = user_from(serde_json::json!({
            "id": "u1",
            "primaryAddress": LEGACY_OLD,
            "linkedAddresses": [
                {
                    "address": LEGACY_OLD,
                    "chainType": "zion-l1",
                    "migrationStatus": "migrated",
                    "replacedByAddress": QZION_NEW
                },
                {
                    "address": QZION_NEW,
                    "chainType": "zion-l1-pqc"
                }
            ]
        }));
        assert_eq!(user.zion_address(), Some(QZION_NEW));
    }

    #[test]
    fn google_primary_with_qzion_link_uses_qzion_address() {
        // Case 2: non-ZION primary (Google OAuth) + linked zion-l1-pqc.
        let user = user_from(serde_json::json!({
            "id": "u2",
            "primaryAddress": "google:108234567890",
            "linkedAddresses": [
                { "address": "0xdeadbeef", "chainType": "evm" },
                { "address": QZION_NEW, "chainType": "zion-l1-pqc" }
            ]
        }));
        assert_eq!(user.zion_address(), Some(QZION_NEW));
    }

    #[test]
    fn explicit_active_zion_primary_is_preserved() {
        // Case 3: multiple active links with explicit ZION primary -> primary wins.
        let user_legacy_primary = user_from(serde_json::json!({
            "id": "u3",
            "primaryAddress": LEGACY_OLD,
            "linkedAddresses": [
                { "address": QZION_NEW, "chainType": "zion-l1-pqc" },
                { "address": LEGACY_OLD, "chainType": "zion-l1" }
            ]
        }));
        assert_eq!(user_legacy_primary.zion_address(), Some(LEGACY_OLD));

        let user_pqc_primary = user_from(serde_json::json!({
            "id": "u4",
            "primaryAddress": QZION_NEW,
            "linkedAddresses": [
                { "address": LEGACY_OLD, "chainType": "zion-l1" },
                { "address": QZION_NEW, "chainType": "zion-l1-pqc" }
            ]
        }));
        assert_eq!(user_pqc_primary.zion_address(), Some(QZION_NEW));
    }

    #[test]
    fn superseded_primary_is_not_returned_and_active_legacy_fallback_is_deterministic() {
        // Superseded zpq1 primary (e.g. re-migrated) is skipped; active legacy
        // fallback comes only after active QZION and replacedByAddress.
        let user = user_from(serde_json::json!({
            "id": "u5",
            "primaryAddress": QZION_NEW,
            "linkedAddresses": [
                {
                    "address": QZION_NEW,
                    "chainType": "zion-l1-pqc",
                    "migrationStatus": "burned"
                },
                { "address": LEGACY_OLD, "chainType": "zion-l1" }
            ]
        }));
        assert_eq!(user.zion_address(), Some(LEGACY_OLD));

        let other_legacy = user_from(serde_json::json!({
            "id": "u5b",
            "primaryAddress": "google:abc",
            "linkedAddresses": [
                {
                    "address": "zion1old00000000000000000000000000000000000",
                    "chainType": "zion-l1",
                    "migrationStatus": "burned"
                },
                { "address": LEGACY_OTHER, "chainType": "zion-l1" }
            ]
        }));
        assert_eq!(other_legacy.zion_address(), Some(LEGACY_OTHER));
    }

    #[test]
    fn replaced_by_qzion_target_used_when_target_link_missing() {
        let user = user_from(serde_json::json!({
            "id": "u6",
            "primaryAddress": LEGACY_OLD,
            "linkedAddresses": [
                {
                    "address": LEGACY_OLD,
                    "chainType": "zion-l1",
                    "migrationStatus": "migrated",
                    "replacedByAddress": QZION_NEW
                }
            ]
        }));
        assert_eq!(user.zion_address(), Some(QZION_NEW));
    }

    #[test]
    fn no_active_zion_address_returns_none_not_non_zion_primary() {
        let google_only = user_from(serde_json::json!({
            "id": "u7",
            "primaryAddress": "google:999",
            "linkedAddresses": [{ "address": "0xabc", "chainType": "evm" }]
        }));
        assert_eq!(google_only.zion_address(), None);

        let superseded_only = user_from(serde_json::json!({
            "id": "u8",
            "primaryAddress": LEGACY_OLD,
            "linkedAddresses": [
                {
                    "address": LEGACY_OLD,
                    "chainType": "zion-l1",
                    "migrationStatus": "migrated"
                }
            ]
        }));
        assert_eq!(superseded_only.zion_address(), None);

        let pqc_87_not_zion = user_from(serde_json::json!({
            "id": "u9",
            "primaryAddress": "0x123",
            "linkedAddresses": []
        }));
        assert_eq!(pqc_87_not_zion.zion_address(), None);
    }
}
