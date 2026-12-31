//! Council mandate registry (CEO / CCO / CAO).
//!
//! A mandate is a *service function*, not a token prize and not a treasury
//! signing right. Appointments, suspensions, resumptions and revocations are
//! approved through normal DAO proposals and executed into this registry.
//!
//! Hard rule: this module never touches `config.guardians`, treasury signing,
//! or the multisig threshold. A mandate holder can propose and coordinate;
//! moving funds still needs a passed proposal plus 5-of-7 guardian signatures.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::error::{DaoError, DaoResult};

pub const MANDATE_ROLES: &[&str] = &["ceo", "cco", "cao"];
pub const MANDATE_ACTIONS: &[&str] = &["appoint", "suspend", "resume", "revoke"];
pub const MANDATE_SCOPE_MAX: usize = 240;
pub const MANDATE_HOLDER_MAX: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MandateRole {
    Ceo,
    Cco,
    Cao,
}

impl MandateRole {
    pub fn parse(value: &str) -> DaoResult<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "ceo" => Ok(Self::Ceo),
            "cco" => Ok(Self::Cco),
            "cao" => Ok(Self::Cao),
            other => Err(DaoError::InvalidMandate(format!(
                "unknown mandate role '{other}' — valid: {}",
                MANDATE_ROLES.join(", ")
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ceo => "ceo",
            Self::Cco => "cco",
            Self::Cao => "cao",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Ceo => "CEO — strategie a partneři",
            Self::Cco => "CCO — kultura, obsah a soutěž",
            Self::Cao => "CAO — adopce, přístupnost a podpora",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MandateAction {
    Appoint,
    Suspend,
    Resume,
    Revoke,
}

impl MandateAction {
    pub fn parse(value: &str) -> DaoResult<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "appoint" => Ok(Self::Appoint),
            "suspend" => Ok(Self::Suspend),
            "resume" => Ok(Self::Resume),
            "revoke" => Ok(Self::Revoke),
            other => Err(DaoError::InvalidMandate(format!(
                "unknown mandate action '{other}' — valid: {}",
                MANDATE_ACTIONS.join(", ")
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Appoint => "appoint",
            Self::Suspend => "suspend",
            Self::Resume => "resume",
            Self::Revoke => "revoke",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MandateStatus {
    Active,
    Suspended,
    Revoked,
    Expired,
}

impl MandateStatus {
    pub fn parse(value: &str) -> DaoResult<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "active" => Ok(Self::Active),
            "suspended" => Ok(Self::Suspended),
            "revoked" => Ok(Self::Revoked),
            "expired" => Ok(Self::Expired),
            other => Err(DaoError::InvalidMandate(format!(
                "unknown mandate status '{other}'"
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Suspended => "suspended",
            Self::Revoked => "revoked",
            Self::Expired => "expired",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Mandate {
    pub id: String,
    pub role: String,
    pub holder: String,
    pub scope: String,
    pub status: String,
    pub proposal_id: u64,
    pub effective_from: Option<String>,
    pub effective_to: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

impl Mandate {
    /// True when the mandate is active *and* the current time is inside its
    /// effective window. Expiry is computed, never inferred from a stale row.
    pub fn is_effective_at(&self, now: DateTime<Utc>) -> bool {
        if self.status != MandateStatus::Active.as_str() {
            return false;
        }
        if let Some(from) = self.effective_from.as_deref() {
            if let Ok(start) = DateTime::parse_from_rfc3339(from) {
                if now < start.with_timezone(&Utc) {
                    return false;
                }
            }
        }
        if let Some(to) = self.effective_to.as_deref() {
            if let Ok(end) = DateTime::parse_from_rfc3339(to) {
                if now >= end.with_timezone(&Utc) {
                    return false;
                }
            }
        }
        true
    }

    pub fn effective_status_at(&self, now: DateTime<Utc>) -> &'static str {
        if self.status == MandateStatus::Active.as_str() {
            if let Some(from) = self.effective_from.as_deref() {
                if let Ok(start) = DateTime::parse_from_rfc3339(from) {
                    if now < start.with_timezone(&Utc) {
                        return "scheduled";
                    }
                }
            }
            if let Some(to) = self.effective_to.as_deref() {
                if let Ok(end) = DateTime::parse_from_rfc3339(to) {
                    if now >= end.with_timezone(&Utc) {
                        return MandateStatus::Expired.as_str();
                    }
                }
            }
        }
        match self.status.as_str() {
            "active" => "active",
            "suspended" => "suspended",
            "revoked" => "revoked",
            "expired" => "expired",
            _ => "unknown",
        }
    }
}

/// Input for one mandate mutation. Keeps the mutation rules explicit without
/// long positional argument lists at every call site.
#[derive(Debug, Clone, Copy)]
pub struct MandateMutation<'a> {
    pub proposal_id: u64,
    pub action: &'a str,
    pub role: &'a str,
    pub holder: &'a str,
    pub scope: &'a str,
    pub effective_from: Option<&'a str>,
    pub effective_to: Option<&'a str>,
}

impl<'a> MandateMutation<'a> {
    pub fn validate(&self) -> DaoResult<(MandateAction, MandateRole)> {
        validate_mutation(
            self.action,
            self.role,
            self.holder,
            self.scope,
            self.effective_from,
            self.effective_to,
        )
    }
}

/// Validate an appointment/suspension/resumption/revocation payload before it
/// can become a proposal. Execution re-validates against the live registry.
pub fn validate_mutation(
    action: &str,
    role: &str,
    holder: &str,
    scope: &str,
    effective_from: Option<&str>,
    effective_to: Option<&str>,
) -> DaoResult<(MandateAction, MandateRole)> {
    let action = MandateAction::parse(action)?;
    let role = MandateRole::parse(role)?;
    let holder = holder.trim();
    if holder.is_empty() || holder.len() > MANDATE_HOLDER_MAX {
        return Err(DaoError::InvalidMandate(format!(
            "holder must be 1–{MANDATE_HOLDER_MAX} characters"
        )));
    }
    if !crate::types::is_supported_l1_address(holder) {
        return Err(DaoError::InvalidMandate(
            "holder must be a zion1 or zpq1m65 L1 address".into(),
        ));
    }
    let scope = scope.trim();
    if scope.is_empty() || scope.len() > MANDATE_SCOPE_MAX {
        return Err(DaoError::InvalidMandate(format!(
            "scope must be 1–{MANDATE_SCOPE_MAX} characters"
        )));
    }
    validate_window(effective_from, effective_to)?;
    Ok((action, role))
}

pub fn validate_window(from: Option<&str>, to: Option<&str>) -> DaoResult<()> {
    let start = parse_optional(from, "effective_from")?;
    let end = parse_optional(to, "effective_to")?;
    if let (Some(start), Some(end)) = (start, end) {
        if end <= start {
            return Err(DaoError::InvalidMandate(
                "effective_to must be after effective_from".into(),
            ));
        }
    }
    Ok(())
}

fn parse_optional(value: Option<&str>, name: &str) -> DaoResult<Option<DateTime<Utc>>> {
    let Some(raw) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    DateTime::parse_from_rfc3339(raw)
        .map(|dt| Some(dt.with_timezone(&Utc)))
        .map_err(|_| {
            DaoError::InvalidMandate(format!(
                "{name} must be RFC3339 (e.g. 2027-01-01T00:00:00Z)"
            ))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_and_actions_parse() {
        assert_eq!(MandateRole::parse("CEO").unwrap(), MandateRole::Ceo);
        assert_eq!(
            MandateAction::parse("Appoint").unwrap(),
            MandateAction::Appoint
        );
        assert!(MandateRole::parse("cto").is_err());
        assert!(MandateAction::parse("crown").is_err());
    }

    #[test]
    fn mutation_requires_zion_address_and_scope() {
        assert!(validate_mutation("appoint", "ceo", "zion1abc", "strategie", None, None).is_ok());
        assert!(validate_mutation(
            "appoint",
            "ceo",
            "zpq1m6585j6k5v93j378v7vrfec8jce97rqsge6cxg5fc36pg6y0skx0f70tmudurj",
            "strategie",
            None,
            None
        )
        .is_ok());
        assert!(validate_mutation(
            "appoint",
            "ceo",
            "zpq1m87aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "strategie",
            None,
            None
        )
        .is_err());
        assert!(
            validate_mutation("appoint", "ceo", "cosmos1abc", "strategie", None, None).is_err()
        );
        assert!(validate_mutation("appoint", "ceo", "zion1abc", "", None, None).is_err());
        assert!(validate_mutation("appoint", "cto", "zion1abc", "strategie", None, None).is_err());
    }

    #[test]
    fn effective_window_is_respected() {
        let now = DateTime::parse_from_rfc3339("2027-01-15T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let mandate = Mandate {
            id: "m1".into(),
            role: "ceo".into(),
            holder: "zion1abc".into(),
            scope: "strategie".into(),
            status: "active".into(),
            proposal_id: 1,
            effective_from: Some("2027-01-01T00:00:00Z".into()),
            effective_to: Some("2027-02-01T00:00:00Z".into()),
            created_at: "2027-01-01T00:00:00Z".into(),
            updated_at: "2027-01-01T00:00:00Z".into(),
        };
        assert!(mandate.is_effective_at(now));
        assert_eq!(mandate.effective_status_at(now), "active");

        let after = DateTime::parse_from_rfc3339("2027-02-01T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert!(!mandate.is_effective_at(after));
        assert_eq!(mandate.effective_status_at(after), "expired");
    }

    #[test]
    fn invalid_window_is_rejected() {
        assert!(
            validate_window(Some("2027-02-01T00:00:00Z"), Some("2027-01-01T00:00:00Z")).is_err()
        );
        assert!(validate_window(Some("not-a-date"), None).is_err());
    }
}
