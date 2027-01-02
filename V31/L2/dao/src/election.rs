//! Sociocratic elections to the twelve seats
//! (`docs/plans/ZION-DAO-PARLAMENT.md` §2).
//!
//! Every citizen of a field takes part, whatever their balance. Nobody is
//! outvoted: the person with the most support is *proposed* and takes the seat
//! once no reasoned objection stands.
//!
//! ```text
//! nomination ─► review ─► objection ─► elected
//!                            │  ▲
//!                            ▼  │ next candidate
//!                         resolving ─► elected / failed
//! ```
//!
//! An objection stands until its author takes it back. The circle can set one
//! aside only when three people find it unreasoned and nobody defends it, so
//! a single ally is enough to keep it — numbers alone never beat an objection.
//!
//! **Recall:** citizens of a field may call an early election at any time. The
//! holder stays seated meanwhile, may stand again, and if chosen again keeps
//! the original term.
//!
//! Deadlines are moved by [`DaoDb::advance_assembly`], called before every
//! election request and from the daemon's periodic pass. Accounts are private;
//! names, reasons and addresses in an election are public on purpose.

use chrono::{DateTime, Duration, Utc};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::community::{clean, stamp, CommunityError, Person, Result, FIELDS};
use crate::db::DaoDb;

/// People who must find an undefended objection unreasoned to set it aside.
pub const DISMISS_VIEWS: u32 = 3;
/// A new election may start this long before the term ends.
pub const RENEWAL_DAYS: i64 = 14;
pub const MAX_INVITES: u32 = 3;
pub const NAME_CHARS: std::ops::RangeInclusive<usize> = 2..=40;
pub const TEXT_CHARS: std::ops::RangeInclusive<usize> = 10..=1_000;
/// The four grounds of a reasoned objection (sociocratic protocol §2).
pub const GROUNDS: [&str; 4] = ["safety", "agreement", "mandate", "better"];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ElectionRules {
    pub nomination_days: u32,
    pub review_days: u32,
    pub objection_days: u32,
    pub term_days: u32,
    /// Citizens in the field needed to start, and voices needed to finish.
    pub min_members: u32,
    /// How long a recall collects support, and the pause after one ended.
    pub recall_days: u32,
    /// Seated members who must respond before the assembly decides.
    pub decision_quorum: u32,
    pub decision_days: u32,
}

impl ElectionRules {
    /// A third of the field, and never fewer than an election needs.
    pub fn recall_needed(&self, members: u32) -> u32 {
        members.div_ceil(3).max(self.min_members).max(2)
    }
}

impl Default for ElectionRules {
    fn default() -> Self {
        Self {
            nomination_days: 7,
            review_days: 3,
            objection_days: 3,
            term_days: 180,
            min_members: 3,
            recall_days: 14,
            decision_quorum: 7,
            decision_days: 3,
        }
    }
}

pub(crate) const SCHEMA: &str = r#"
    CREATE TABLE IF NOT EXISTS dao_elections (
        id            INTEGER PRIMARY KEY AUTOINCREMENT,
        field         TEXT NOT NULL,
        status        TEXT NOT NULL,  -- nomination|review|objection|resolving|elected|failed
        round         INTEGER NOT NULL DEFAULT 0,
        candidate     INTEGER,        -- dao_election_nominees.id
        opened_at     TEXT NOT NULL,
        phase_ends_at TEXT NOT NULL,
        outcome       TEXT,           -- why it failed, or 'confirmed' after a recall
        recall        INTEGER NOT NULL DEFAULT 0
    );
    CREATE UNIQUE INDEX IF NOT EXISTS idx_dao_elections_running
        ON dao_elections(field) WHERE status NOT IN ('elected', 'failed');

    CREATE TABLE IF NOT EXISTS dao_election_nominees (
        id          INTEGER PRIMARY KEY AUTOINCREMENT,
        election_id INTEGER NOT NULL,
        user_id     TEXT NOT NULL,
        address     TEXT NOT NULL,
        name        TEXT NOT NULL,
        statement   TEXT NOT NULL,
        short_term  INTEGER NOT NULL DEFAULT 0,
        rejected    INTEGER NOT NULL DEFAULT 0,
        hidden      INTEGER NOT NULL DEFAULT 0,
        UNIQUE (election_id, user_id)
    );

    CREATE TABLE IF NOT EXISTS dao_election_invites (
        election_id INTEGER NOT NULL,
        address     TEXT NOT NULL,
        by_user     TEXT NOT NULL,
        PRIMARY KEY (election_id, address)
    );

    CREATE TABLE IF NOT EXISTS dao_election_voices (
        id          INTEGER PRIMARY KEY AUTOINCREMENT,
        election_id INTEGER NOT NULL,
        user_id     TEXT NOT NULL,
        address     TEXT NOT NULL,
        nominee_id  INTEGER NOT NULL,
        reason      TEXT NOT NULL,
        hidden      INTEGER NOT NULL DEFAULT 0,
        updated_at  TEXT NOT NULL,
        UNIQUE (election_id, user_id)
    );

    CREATE TABLE IF NOT EXISTS dao_election_objections (
        id          INTEGER PRIMARY KEY AUTOINCREMENT,
        election_id INTEGER NOT NULL,
        round       INTEGER NOT NULL,
        user_id     TEXT NOT NULL,
        address     TEXT NOT NULL,
        ground      TEXT NOT NULL,
        text        TEXT NOT NULL,
        answer      TEXT,
        withdrawn   INTEGER NOT NULL DEFAULT 0,
        hidden      INTEGER NOT NULL DEFAULT 0,
        created_at  TEXT NOT NULL,
        UNIQUE (election_id, round, user_id)
    );

    CREATE TABLE IF NOT EXISTS dao_objection_views (
        objection_id INTEGER NOT NULL,
        user_id      TEXT NOT NULL,
        reasoned     INTEGER NOT NULL,
        PRIMARY KEY (objection_id, user_id)
    );

    CREATE TABLE IF NOT EXISTS dao_seats (
        field       TEXT PRIMARY KEY,
        user_id     TEXT NOT NULL UNIQUE,
        address     TEXT NOT NULL,
        name        TEXT NOT NULL,
        election_id INTEGER NOT NULL,
        since       TEXT NOT NULL,
        until       TEXT NOT NULL
    );

    CREATE TABLE IF NOT EXISTS dao_recalls (
        id          INTEGER PRIMARY KEY AUTOINCREMENT,
        field       TEXT NOT NULL,
        holder      TEXT NOT NULL,      -- user_id
        address     TEXT NOT NULL,      -- who asked for it
        reason      TEXT NOT NULL,
        answer      TEXT,
        hidden      INTEGER NOT NULL DEFAULT 0,
        status      TEXT NOT NULL DEFAULT 'open',  -- open|passed|ended
        opened_at   TEXT NOT NULL,
        closes_at   TEXT NOT NULL
    );
    CREATE UNIQUE INDEX IF NOT EXISTS idx_dao_recalls_open
        ON dao_recalls(field) WHERE status = 'open';

    CREATE TABLE IF NOT EXISTS dao_recall_supports (
        recall_id INTEGER NOT NULL,
        user_id   TEXT NOT NULL,
        PRIMARY KEY (recall_id, user_id)
    );
"#;

/// Objections `o` of election `e` that still stand in the current round.
const STANDING: &str = "o.withdrawn = 0 AND o.round = e.round AND NOT (
    (SELECT COUNT(*) FROM dao_objection_views v WHERE v.objection_id = o.id AND v.reasoned = 0) >= 3
    AND NOT EXISTS (SELECT 1 FROM dao_objection_views v WHERE v.objection_id = o.id AND v.reasoned = 1))";

#[derive(Debug, Clone, Serialize)]
pub struct Election {
    pub id: u64,
    pub field: String,
    pub status: String,
    pub round: u32,
    pub candidate: Option<u64>,
    pub opened_at: String,
    pub phase_ends_at: String,
    pub outcome: Option<String>,
    pub recall: bool,
}

impl Election {
    fn running(&self) -> bool {
        !matches!(self.status.as_str(), "elected" | "failed")
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Nominee {
    pub id: u64,
    pub address: String,
    /// `None` when the operator hid an unlawful text.
    pub name: Option<String>,
    pub statement: Option<String>,
    pub short_term: bool,
    pub rejected: bool,
    pub voices: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct Voice {
    pub id: u64,
    pub nominee: u64,
    pub address: String,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Objection {
    pub id: u64,
    pub round: u32,
    pub address: String,
    pub ground: String,
    pub text: Option<String>,
    pub answer: Option<String>,
    /// `standing`, `withdrawn` or `set_aside`.
    pub state: String,
    pub reasoned: u32,
    pub unreasoned: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct ElectionDetail {
    #[serde(flatten)]
    pub election: Election,
    pub members: u32,
    pub nominees: Vec<Nominee>,
    pub voices: Vec<Voice>,
    pub objections: Vec<Objection>,
}

/// What one citizen has done in an election.
#[derive(Debug, Clone, Default, Serialize)]
pub struct MyPart {
    pub member: bool,
    pub invited: bool,
    pub nominee: Option<u64>,
    pub voice: Option<u64>,
    pub objections: Vec<u64>,
    pub views: Vec<(u64, bool)>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Seat {
    pub name: String,
    pub address: String,
    pub election_id: u64,
    pub since: String,
    pub until: String,
}

/// A request for an early election; who supports it stays private.
#[derive(Debug, Clone, Serialize)]
pub struct Recall {
    pub id: u64,
    pub address: String,
    pub reason: Option<String>,
    pub answer: Option<String>,
    pub supporters: u32,
    pub needed: u32,
    pub closes_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct FieldState {
    pub field: String,
    pub members: u32,
    pub seat: Option<Seat>,
    /// The running election, or the last one.
    pub election: Option<Election>,
    pub recall: Option<Recall>,
}

pub(crate) fn sized(
    text: &str,
    multiline: bool,
    range: &std::ops::RangeInclusive<usize>,
) -> Result<String> {
    let text = clean(text, multiline);
    if range.contains(&text.chars().count()) {
        Ok(text)
    } else {
        Err(CommunityError::InvalidText)
    }
}

const ELECTION_COLUMNS: &str =
    "e.id, e.field, e.status, e.round, e.candidate, e.opened_at, e.phase_ends_at, e.outcome, e.recall";

fn election_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Election> {
    Ok(Election {
        id: row.get::<_, i64>(0)? as u64,
        field: row.get(1)?,
        status: row.get(2)?,
        round: row.get(3)?,
        candidate: row.get::<_, Option<i64>>(4)?.map(|id| id as u64),
        opened_at: row.get(5)?,
        phase_ends_at: row.get(6)?,
        outcome: row.get(7)?,
        recall: row.get(8)?,
    })
}

impl DaoDb {
    fn election_row(&self, id: u64) -> Result<Election> {
        self.conn
            .query_row(
                &format!("SELECT {ELECTION_COLUMNS} FROM dao_elections e WHERE e.id = ?1"),
                params![id as i64],
                election_row,
            )
            .optional()?
            .ok_or(CommunityError::NotFound)
    }

    pub(crate) fn count(&self, sql: &str, args: &[&dyn rusqlite::ToSql]) -> Result<u32> {
        Ok(self.conn.query_row(sql, args, |row| row.get(0))?)
    }

    fn field_members(&self, field: &str) -> Result<u32> {
        self.count(
            "SELECT COUNT(*) FROM dao_citizens WHERE field = ?1",
            &[&field],
        )
    }

    /// Public log entry; a failed log never blocks the step it records.
    pub(crate) fn log_event(
        &self,
        kind: &str,
        id: u64,
        event: &str,
        actor: Option<&str>,
        data: serde_json::Value,
    ) {
        let subject = format!("{kind}:{id}");
        if let Err(error) = self.insert_event(&subject, event, actor, &data.to_string()) {
            tracing::warn!("{event} on {subject}: {error}");
        }
    }

    fn log_election(&self, id: u64, event: &str, actor: Option<&str>, data: serde_json::Value) {
        self.log_event("election", id, event, actor, data);
    }

    pub(crate) fn holds_seat(&self, user_id: &str, now: DateTime<Utc>) -> Result<bool> {
        Ok(self.count(
            "SELECT COUNT(*) FROM dao_seats WHERE user_id = ?1 AND until > ?2",
            &[&user_id, &stamp(now)],
        )? > 0)
    }

    /// Forget a person in running elections: they left the field. Runs inside
    /// the caller's transaction. A vanished candidate is replaced on the next
    /// [`Self::advance_elections`].
    pub(crate) fn leave_elections(&self, user_id: &str) -> Result<()> {
        const RUNNING: &str =
            "(SELECT id FROM dao_elections WHERE status NOT IN ('elected', 'failed'))";
        for sql in [
            "DELETE FROM dao_recall_supports WHERE user_id = ?1 AND recall_id IN
             (SELECT id FROM dao_recalls WHERE status = 'open')"
                .to_string(),
            format!("DELETE FROM dao_objection_views WHERE user_id = ?1 AND objection_id IN
                     (SELECT id FROM dao_election_objections WHERE election_id IN {RUNNING})"),
            format!("DELETE FROM dao_election_objections WHERE user_id = ?1 AND election_id IN {RUNNING}"),
            format!("DELETE FROM dao_election_voices WHERE election_id IN {RUNNING} AND (user_id = ?1 OR nominee_id IN
                     (SELECT id FROM dao_election_nominees WHERE user_id = ?1))"),
            format!("DELETE FROM dao_election_nominees WHERE user_id = ?1 AND election_id IN {RUNNING}"),
        ] {
            self.conn.execute(&sql, params![user_id])?;
        }
        Ok(())
    }

    /// The running election in one of `phases`, for a citizen of its field.
    fn take_part(&self, id: u64, person: &Person, phases: &[&str]) -> Result<Election> {
        let election = self.election_row(id)?;
        let member = self.citizen(&person.user_id)?.and_then(|c| c.field);
        if member.as_deref() != Some(election.field.as_str()) {
            return Err(CommunityError::NotMember);
        }
        if !phases.contains(&election.status.as_str()) {
            return Err(CommunityError::WrongPhase);
        }
        Ok(election)
    }

    /// Start an election for the seat of the citizen's own field.
    pub fn open_election(
        &self,
        person: &Person,
        rules: &ElectionRules,
        now: DateTime<Utc>,
    ) -> Result<u64> {
        let tx = self.write_transaction()?;
        let field = self
            .citizen(&person.user_id)?
            .ok_or(CommunityError::NotCitizen)?
            .field
            .ok_or(CommunityError::NotMember)?;
        let min = rules.min_members.max(2);
        if self.field_members(&field)? < min {
            return Err(CommunityError::TooFewMembers(min));
        }
        let taken = self.count(
            "SELECT (SELECT COUNT(*) FROM dao_seats WHERE field = ?1 AND until > ?2)
                  + (SELECT COUNT(*) FROM dao_elections WHERE field = ?1 AND status NOT IN ('elected', 'failed'))",
            &[&field, &stamp(now + Duration::days(RENEWAL_DAYS))],
        )?;
        if taken > 0 {
            return Err(CommunityError::SeatNotOpen);
        }
        let id = self.start_election(&field, false, rules, now)?;
        tx.commit()?;
        Ok(id)
    }

    /// Runs inside the caller's transaction.
    fn start_election(
        &self,
        field: &str,
        recall: bool,
        rules: &ElectionRules,
        now: DateTime<Utc>,
    ) -> Result<u64> {
        self.conn.execute(
            "INSERT INTO dao_elections (field, status, opened_at, phase_ends_at, recall)
             VALUES (?1, 'nomination', ?2, ?3, ?4)",
            params![
                field,
                stamp(now),
                stamp(now + Duration::days(rules.nomination_days.into())),
                recall
            ],
        )?;
        let id = self.conn.last_insert_rowid() as u64;
        self.log_election(
            id,
            "election_opened",
            None,
            serde_json::json!({ "field": field, "recall": recall }),
        );
        Ok(id)
    }

    // ── Recall ───────────────────────────────────────────────────────────────

    /// The open recall, for a citizen of its field.
    fn open_recall_of(&self, id: u64, person: &Person) -> Result<(String, String)> {
        let (field, holder, status): (String, String, String) = self
            .conn
            .query_row(
                "SELECT field, holder, status FROM dao_recalls WHERE id = ?1",
                params![id as i64],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?
            .ok_or(CommunityError::NotFound)?;
        if self
            .citizen(&person.user_id)?
            .and_then(|c| c.field)
            .as_deref()
            != Some(&field)
        {
            return Err(CommunityError::NotMember);
        }
        if status != "open" {
            return Err(CommunityError::Closed);
        }
        Ok((field, holder))
    }

    /// Ask for an early election in one's own field, with a public reason.
    pub fn open_recall(
        &self,
        person: &Person,
        reason: &str,
        rules: &ElectionRules,
        now: DateTime<Utc>,
    ) -> Result<u64> {
        let reason = sized(reason, true, &TEXT_CHARS)?;
        let tx = self.write_transaction()?;
        let field = self
            .citizen(&person.user_id)?
            .ok_or(CommunityError::NotCitizen)?
            .field
            .ok_or(CommunityError::NotMember)?;
        let holder: String = tx
            .query_row(
                "SELECT user_id FROM dao_seats WHERE field = ?1 AND until > ?2",
                params![field, stamp(now)],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(CommunityError::NoCandidate)?;
        if holder == person.user_id {
            return Err(CommunityError::NotYours);
        }
        // One at a time, not during an election, and a pause after the last.
        let blocked = self.count(
            "SELECT (SELECT COUNT(*) FROM dao_recalls WHERE field = ?1 AND holder = ?2 AND (status = 'open' OR closes_at > ?3))
                  + (SELECT COUNT(*) FROM dao_elections WHERE field = ?1 AND (status NOT IN ('elected', 'failed') OR (recall = 1 AND phase_ends_at > ?3)))",
            &[&field, &holder, &stamp(now - Duration::days(rules.recall_days.into()))],
        )?;
        if blocked > 0 {
            return Err(CommunityError::RecallBlocked);
        }
        tx.execute(
            "INSERT INTO dao_recalls (field, holder, address, reason, opened_at, closes_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![field, holder, person.address, reason, stamp(now), stamp(now + Duration::days(rules.recall_days.into()))],
        )?;
        let id = tx.last_insert_rowid() as u64;
        tx.execute(
            "INSERT INTO dao_recall_supports (recall_id, user_id) VALUES (?1, ?2)",
            params![id as i64, person.user_id],
        )?;
        self.log_event(
            "recall",
            id,
            "recall_opened",
            Some(&person.address),
            serde_json::json!({ "field": field }),
        );
        tx.commit()?;
        Ok(id)
    }

    /// Support a recall or take the support back. Enough people open the
    /// election at once; returns its id.
    pub fn support_recall(
        &self,
        id: u64,
        person: &Person,
        support: bool,
        rules: &ElectionRules,
        now: DateTime<Utc>,
    ) -> Result<Option<u64>> {
        let tx = self.write_transaction()?;
        let (field, holder) = self.open_recall_of(id, person)?;
        if holder == person.user_id {
            return Err(CommunityError::NotYours);
        }
        tx.execute(
            if support {
                "INSERT OR IGNORE INTO dao_recall_supports (recall_id, user_id) VALUES (?1, ?2)"
            } else {
                "DELETE FROM dao_recall_supports WHERE recall_id = ?1 AND user_id = ?2"
            },
            params![id as i64, person.user_id],
        )?;
        let supporters = self.count(
            "SELECT COUNT(*) FROM dao_recall_supports WHERE recall_id = ?1",
            &[&(id as i64)],
        )?;
        let mut election = None;
        if support && supporters >= rules.recall_needed(self.field_members(&field)?) {
            tx.execute(
                "UPDATE dao_recalls SET status = 'passed', closes_at = ?2 WHERE id = ?1",
                params![id as i64, stamp(now)],
            )?;
            self.log_event(
                "recall",
                id,
                "recall_passed",
                None,
                serde_json::json!({ "field": field }),
            );
            election = Some(self.start_election(&field, true, rules, now)?);
        }
        tx.commit()?;
        Ok(election)
    }

    /// The seat holder's public answer to a recall.
    pub fn answer_recall(&self, id: u64, person: &Person, answer: &str) -> Result<()> {
        let answer = sized(answer, true, &TEXT_CHARS)?;
        let tx = self.write_transaction()?;
        let (_, holder) = self.open_recall_of(id, person)?;
        if holder != person.user_id {
            return Err(CommunityError::NotYours);
        }
        tx.execute(
            "UPDATE dao_recalls SET answer = ?2 WHERE id = ?1",
            params![id as i64, answer],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn hide_recall(&self, id: u64) -> Result<()> {
        if self.conn.execute(
            "UPDATE dao_recalls SET hidden = 1 WHERE id = ?1",
            params![id as i64],
        )? == 0
        {
            return Err(CommunityError::NotFound);
        }
        self.log_event("recall", id, "recall_hidden", None, serde_json::json!({}));
        Ok(())
    }

    /// A recall ends with its deadline, or when the holder is gone.
    fn close_recalls(&self, now: DateTime<Utc>) -> Result<()> {
        self.conn.execute(
            "UPDATE dao_recalls SET status = 'ended', closes_at = MIN(closes_at, ?1)
             WHERE status = 'open' AND (closes_at <= ?1 OR NOT EXISTS
                (SELECT 1 FROM dao_seats s WHERE s.field = dao_recalls.field AND s.user_id = dao_recalls.holder AND s.until > ?1))",
            params![stamp(now)],
        )?;
        Ok(())
    }

    fn running_recall(
        &self,
        field: &str,
        members: u32,
        rules: &ElectionRules,
    ) -> Result<Option<Recall>> {
        Ok(self
            .conn
            .query_row(
                "SELECT r.id, r.address, r.reason, r.answer, r.hidden, r.closes_at,
                    (SELECT COUNT(*) FROM dao_recall_supports s WHERE s.recall_id = r.id)
                 FROM dao_recalls r WHERE r.field = ?1 AND r.status = 'open'",
                params![field],
                |row| {
                    let shown = !row.get::<_, bool>(4)?;
                    Ok(Recall {
                        id: row.get::<_, i64>(0)? as u64,
                        address: row.get(1)?,
                        reason: shown.then(|| row.get(2)).transpose()?,
                        answer: if shown { row.get(3)? } else { None },
                        supporters: row.get(6)?,
                        needed: rules.recall_needed(members),
                        closes_at: row.get(5)?,
                    })
                },
            )
            .optional()?)
    }

    /// Open recalls this account supports.
    pub fn supported_recalls(&self, user_id: &str) -> Result<Vec<u64>> {
        self.ids(
            "SELECT s.recall_id FROM dao_recall_supports s JOIN dao_recalls r ON r.id = s.recall_id
             WHERE s.user_id = ?1 AND r.status = 'open'",
            &[&user_id],
        )
    }

    pub(crate) fn ids(&self, sql: &str, args: &[&dyn rusqlite::ToSql]) -> Result<Vec<u64>> {
        Ok(self
            .conn
            .prepare(sql)?
            .query_map(args, |row| row.get::<_, i64>(0))?
            .map(|id| id.map(|id| id as u64))
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Apply every due deadline of recalls, elections and decisions.
    pub fn advance_assembly(&self, rules: &ElectionRules, now: DateTime<Utc>) -> Result<()> {
        self.close_recalls(now)?;
        self.advance_elections(rules, now)?;
        self.advance_matters(rules, now)
    }

    // ── Steps of an election ─────────────────────────────────────────────────

    /// Stand for the seat, or edit one's own introduction.
    pub fn stand(&self, id: u64, person: &Person, name: &str, statement: &str) -> Result<()> {
        let (name, statement) = (
            sized(name, false, &NAME_CHARS)?,
            sized(statement, true, &TEXT_CHARS)?,
        );
        let tx = self.write_transaction()?;
        let election = self.take_part(id, person, &["nomination"])?;
        // A recall asks about the sitting person, so they may always stand in
        // it, and being confirmed is not another term.
        let last_two = self.count(
            "SELECT COUNT(*) FROM (SELECT candidate FROM dao_elections
                WHERE field = ?1 AND status = 'elected' AND outcome IS NULL ORDER BY id DESC LIMIT 2) last
             JOIN dao_election_nominees n ON n.id = last.candidate
             WHERE n.user_id = ?2 AND NOT (?3 AND EXISTS
                (SELECT 1 FROM dao_seats s WHERE s.field = ?1 AND s.user_id = ?2))",
            &[&election.field, &person.user_id, &election.recall],
        )?;
        if last_two >= 2 {
            return Err(CommunityError::TermLimit);
        }
        tx.execute(
            "INSERT INTO dao_election_nominees (election_id, user_id, address, name, statement) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(election_id, user_id) DO UPDATE SET name = excluded.name, statement = excluded.statement",
            params![id as i64, person.user_id, person.address, name, statement],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Ask somebody to stand. The answer never says whether the address
    /// belongs to a citizen; only its owner sees the invitation.
    pub fn invite(&self, id: u64, person: &Person, address: &str) -> Result<()> {
        let address = address.trim();
        if !(address.starts_with("zion1") || address.starts_with("zpq1"))
            || !(20..=100).contains(&address.len())
            || !address.chars().all(|c| c.is_ascii_alphanumeric())
        {
            return Err(CommunityError::InvalidText);
        }
        let tx = self.write_transaction()?;
        self.take_part(id, person, &["nomination"])?;
        let sent = self.count(
            "SELECT COUNT(*) FROM dao_election_invites WHERE election_id = ?1 AND by_user = ?2",
            &[&(id as i64), &person.user_id],
        )?;
        if sent >= MAX_INVITES {
            return Err(CommunityError::TooManyInvites);
        }
        tx.execute(
            "INSERT OR IGNORE INTO dao_election_invites (election_id, address, by_user) VALUES (?1, ?2, ?3)",
            params![id as i64, address, person.user_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Stop standing, at any point before the election ends.
    pub fn step_down(&self, id: u64, person: &Person) -> Result<()> {
        let tx = self.write_transaction()?;
        self.take_part(
            id,
            person,
            &["nomination", "review", "objection", "resolving"],
        )?;
        tx.execute(
            "DELETE FROM dao_election_voices WHERE election_id = ?1 AND nominee_id IN
             (SELECT id FROM dao_election_nominees WHERE election_id = ?1 AND user_id = ?2)",
            params![id as i64, person.user_id],
        )?;
        let gone = tx.execute(
            "DELETE FROM dao_election_nominees WHERE election_id = ?1 AND user_id = ?2",
            params![id as i64, person.user_id],
        )?;
        if gone == 0 {
            return Err(CommunityError::NoCandidate);
        }
        tx.commit()?;
        Ok(())
    }

    /// Say who should take the seat and why. Can be changed until the end of
    /// the second round.
    pub fn voice(
        &self,
        id: u64,
        person: &Person,
        nominee: u64,
        reason: &str,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let reason = sized(reason, true, &TEXT_CHARS)?;
        let tx = self.write_transaction()?;
        self.take_part(id, person, &["nomination", "review"])?;
        if self.count(
            "SELECT COUNT(*) FROM dao_election_nominees WHERE id = ?1 AND election_id = ?2",
            &[&(nominee as i64), &(id as i64)],
        )? == 0
        {
            return Err(CommunityError::NoCandidate);
        }
        tx.execute(
            "INSERT INTO dao_election_voices (election_id, user_id, address, nominee_id, reason, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(election_id, user_id) DO UPDATE SET nominee_id = excluded.nominee_id,
                reason = excluded.reason, hidden = 0, updated_at = excluded.updated_at",
            params![id as i64, person.user_id, person.address, nominee as i64, reason, stamp(now)],
        )?;
        tx.commit()?;
        Ok(())
    }

    fn nominee_user(&self, nominee: Option<u64>) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT user_id FROM dao_election_nominees WHERE id = ?1",
                params![nominee.map(|id| id as i64)],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Raise a reasoned objection to the proposed person, once per round.
    pub fn object(
        &self,
        id: u64,
        person: &Person,
        ground: &str,
        text: &str,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let text = sized(text, true, &TEXT_CHARS)?;
        if !GROUNDS.contains(&ground) {
            return Err(CommunityError::InvalidText);
        }
        let tx = self.write_transaction()?;
        let election = self.take_part(id, person, &["objection"])?;
        if self.nominee_user(election.candidate)?.as_deref() == Some(person.user_id.as_str()) {
            return Err(CommunityError::NotYours);
        }
        let added = tx.execute(
            "INSERT OR IGNORE INTO dao_election_objections (election_id, round, user_id, address, ground, text, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![id as i64, election.round, person.user_id, person.address, ground, text, stamp(now)],
        )?;
        if added == 0 {
            return Err(CommunityError::AlreadyObjected);
        }
        tx.commit()?;
        Ok(())
    }

    /// Objection of the current round, its author, and the election.
    fn live_objection(&self, objection: u64, person: &Person) -> Result<(String, Election)> {
        let (id, round, author): (i64, u32, String) = self
            .conn
            .query_row(
                "SELECT election_id, round, user_id FROM dao_election_objections WHERE id = ?1",
                params![objection as i64],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?
            .ok_or(CommunityError::NotFound)?;
        let election = self.take_part(id as u64, person, &["objection", "resolving"])?;
        if election.round != round {
            return Err(CommunityError::WrongPhase);
        }
        Ok((author, election))
    }

    pub fn withdraw_objection(&self, objection: u64, person: &Person) -> Result<u64> {
        let tx = self.write_transaction()?;
        let (author, election) = self.live_objection(objection, person)?;
        if author != person.user_id {
            return Err(CommunityError::NotYours);
        }
        tx.execute(
            "UPDATE dao_election_objections SET withdrawn = 1 WHERE id = ?1",
            params![objection as i64],
        )?;
        tx.commit()?;
        Ok(election.id)
    }

    /// The proposed person answers, and may offer half the term to settle it.
    pub fn answer_objection(
        &self,
        objection: u64,
        person: &Person,
        answer: &str,
        short_term: bool,
    ) -> Result<u64> {
        let answer = sized(answer, true, &TEXT_CHARS)?;
        let tx = self.write_transaction()?;
        let (_, election) = self.live_objection(objection, person)?;
        if self.nominee_user(election.candidate)?.as_deref() != Some(person.user_id.as_str()) {
            return Err(CommunityError::NotYours);
        }
        tx.execute(
            "UPDATE dao_election_objections SET answer = ?2 WHERE id = ?1",
            params![objection as i64, answer],
        )?;
        // An offer once made stays: others may have relied on it.
        tx.execute(
            "UPDATE dao_election_nominees SET short_term = MAX(short_term, ?2) WHERE id = ?1",
            params![election.candidate.map(|id| id as i64), short_term],
        )?;
        tx.commit()?;
        Ok(election.id)
    }

    /// Does the circle find the objection reasoned? Not for the two involved.
    pub fn view_objection(&self, objection: u64, person: &Person, reasoned: bool) -> Result<u64> {
        let tx = self.write_transaction()?;
        let (author, election) = self.live_objection(objection, person)?;
        if author == person.user_id
            || self.nominee_user(election.candidate)?.as_deref() == Some(person.user_id.as_str())
        {
            return Err(CommunityError::NotYours);
        }
        tx.execute(
            "INSERT INTO dao_objection_views (objection_id, user_id, reasoned) VALUES (?1, ?2, ?3)
             ON CONFLICT(objection_id, user_id) DO UPDATE SET reasoned = excluded.reasoned",
            params![objection as i64, person.user_id, reasoned],
        )?;
        tx.commit()?;
        Ok(election.id)
    }

    /// The seat holder gives the seat back.
    pub fn resign_seat(&self, person: &Person, now: DateTime<Utc>) -> Result<()> {
        let tx = self.write_transaction()?;
        let election: Option<i64> = tx
            .query_row(
                "SELECT election_id FROM dao_seats WHERE user_id = ?1 AND until > ?2",
                params![person.user_id, stamp(now)],
                |row| row.get(0),
            )
            .optional()?;
        let election = election.ok_or(CommunityError::NotYours)?;
        tx.execute(
            "DELETE FROM dao_seats WHERE user_id = ?1",
            params![person.user_id],
        )?;
        self.log_election(
            election as u64,
            "seat_resigned",
            Some(&person.address),
            serde_json::json!({}),
        );
        tx.commit()?;
        Ok(())
    }

    /// Operator hides an unlawful text; the act itself keeps its effect.
    pub fn hide_election_text(&self, id: u64, kind: &str, item: u64) -> Result<()> {
        let table = match kind {
            "nominee" => "dao_election_nominees",
            "voice" => "dao_election_voices",
            "objection" => "dao_election_objections",
            _ => return Err(CommunityError::NotFound),
        };
        let changed = self.conn.execute(
            &format!("UPDATE {table} SET hidden = 1 WHERE id = ?1 AND election_id = ?2"),
            params![item as i64, id as i64],
        )?;
        if changed == 0 {
            return Err(CommunityError::NotFound);
        }
        if kind == "nominee" {
            self.conn.execute(
                "UPDATE dao_seats SET name = '—' WHERE election_id = ?1 AND user_id =
                 (SELECT user_id FROM dao_election_nominees WHERE id = ?2)",
                params![id as i64, item as i64],
            )?;
        }
        self.log_election(
            id,
            "election_text_hidden",
            None,
            serde_json::json!({ "kind": kind }),
        );
        Ok(())
    }

    /// Move every election whose deadline passed, or whose candidate left.
    /// The next phase always gets its full length, even after an outage.
    pub fn advance_elections(&self, rules: &ElectionRules, now: DateTime<Utc>) -> Result<u32> {
        let due = format!(
            "SELECT {ELECTION_COLUMNS} FROM dao_elections e
             WHERE e.status NOT IN ('elected', 'failed') AND (e.phase_ends_at <= ?1 OR
                (e.candidate IS NOT NULL AND NOT EXISTS
                    (SELECT 1 FROM dao_election_nominees n WHERE n.id = e.candidate)))"
        );
        let at = stamp(now);
        // Cheap read first: this runs on every page view.
        if self
            .conn
            .query_row(&due, params![at], election_row)
            .optional()?
            .is_none()
        {
            return Ok(0);
        }
        let tx = self.write_transaction()?;
        let elections: Vec<Election> = tx
            .prepare(&due)?
            .query_map(params![at], election_row)?
            .collect::<rusqlite::Result<_>>()?;
        for election in &elections {
            self.advance(election, rules, now)?;
        }
        tx.commit()?;
        Ok(elections.len() as u32)
    }

    fn advance(
        &self,
        election: &Election,
        rules: &ElectionRules,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let id = election.id as i64;
        let phase = |status: &str, days: u32| -> Result<()> {
            self.conn.execute(
                "UPDATE dao_elections SET status = ?2, phase_ends_at = ?3 WHERE id = ?1",
                params![id, status, stamp(now + Duration::days(days.into()))],
            )?;
            Ok(())
        };
        match election.status.as_str() {
            "nomination" => {
                if self.count(
                    "SELECT COUNT(*) FROM dao_election_nominees WHERE election_id = ?1",
                    &[&id],
                )? == 0
                {
                    return self.fail(election, "no_candidates", now);
                }
                phase("review", rules.review_days)
            }
            "review" => {
                let voices = self.count(
                    "SELECT COUNT(*) FROM dao_election_voices WHERE election_id = ?1",
                    &[&id],
                )?;
                if voices < rules.min_members.max(2) {
                    return self.fail(election, "few_voices", now);
                }
                self.propose_next(election, rules, now)
            }
            _ => {
                let Some(user_id) = self.nominee_user(election.candidate)? else {
                    return self.propose_next(election, rules, now);
                };
                let standing = self.count(
                    &format!(
                        "SELECT COUNT(*) FROM dao_election_objections o JOIN dao_elections e ON e.id = o.election_id
                         WHERE e.id = ?1 AND {STANDING}"
                    ),
                    &[&id],
                )?;
                if standing == 0 {
                    self.seat(election, &user_id, rules, now)
                } else if election.status == "objection" {
                    phase("resolving", rules.objection_days)
                } else {
                    self.conn.execute(
                        "UPDATE dao_election_nominees SET rejected = 1 WHERE id = ?1",
                        params![election.candidate.map(|id| id as i64)],
                    )?;
                    self.propose_next(election, rules, now)
                }
            }
        }
    }

    /// Propose the most supported person who has not been turned down. Equal
    /// support goes to whoever stood first.
    fn propose_next(
        &self,
        election: &Election,
        rules: &ElectionRules,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let next: Option<(i64, String)> = self
            .conn
            .query_row(
                "SELECT n.id, n.address FROM dao_election_nominees n
                 JOIN dao_election_voices v ON v.nominee_id = n.id
                 WHERE n.election_id = ?1 AND n.rejected = 0
                 GROUP BY n.id ORDER BY COUNT(*) DESC, n.id LIMIT 1",
                params![election.id as i64],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((candidate, address)) = next else {
            return self.fail(election, "objections", now);
        };
        self.conn.execute(
            "UPDATE dao_elections SET status = 'objection', round = round + 1, candidate = ?2, phase_ends_at = ?3
             WHERE id = ?1",
            params![election.id as i64, candidate, stamp(now + Duration::days(rules.objection_days.into()))],
        )?;
        self.log_election(
            election.id,
            "election_candidate",
            Some(&address),
            serde_json::json!({}),
        );
        Ok(())
    }

    fn fail(&self, election: &Election, outcome: &str, now: DateTime<Utc>) -> Result<()> {
        self.conn.execute(
            "UPDATE dao_elections SET status = 'failed', outcome = ?2, candidate = NULL, phase_ends_at = ?3 WHERE id = ?1",
            params![election.id as i64, outcome, stamp(now)],
        )?;
        self.log_election(
            election.id,
            "election_failed",
            None,
            serde_json::json!({ "outcome": outcome }),
        );
        Ok(())
    }

    fn seat(
        &self,
        election: &Election,
        user_id: &str,
        rules: &ElectionRules,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let (address, name, short, hidden): (String, String, bool, bool) = self.conn.query_row(
            "SELECT address, name, short_term, hidden FROM dao_election_nominees WHERE id = ?1",
            params![election.candidate.map(|id| id as i64)],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
        let confirmed = election.recall
            && self.count(
                "SELECT COUNT(*) FROM dao_seats WHERE field = ?1 AND user_id = ?2 AND until > ?3",
                &[&election.field, &user_id, &stamp(now)],
            )? > 0;
        if confirmed {
            self.conn.execute(
                "UPDATE dao_elections SET status = 'elected', outcome = 'confirmed', phase_ends_at = ?2 WHERE id = ?1",
                params![election.id as i64, stamp(now)],
            )?;
            self.log_election(
                election.id,
                "seat_confirmed",
                Some(&address),
                serde_json::json!({ "field": election.field }),
            );
            return Ok(());
        }
        let days = if short {
            rules.term_days / 2
        } else {
            rules.term_days
        };
        self.conn.execute(
            "DELETE FROM dao_seats WHERE field = ?1 OR user_id = ?2",
            params![election.field, user_id],
        )?;
        self.conn.execute(
            "INSERT INTO dao_seats (field, user_id, address, name, election_id, since, until)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                election.field,
                user_id,
                address,
                if hidden { "—" } else { &name },
                election.id as i64,
                stamp(now),
                stamp(now + Duration::days(days.max(1).into()))
            ],
        )?;
        self.conn.execute(
            "UPDATE dao_elections SET status = 'elected', phase_ends_at = ?2 WHERE id = ?1",
            params![election.id as i64, stamp(now)],
        )?;
        self.log_election(
            election.id,
            "election_elected",
            Some(&address),
            serde_json::json!({ "field": election.field }),
        );
        Ok(())
    }

    /// All twelve fields in seat order.
    pub fn assembly(&self, rules: &ElectionRules, now: DateTime<Utc>) -> Result<Vec<FieldState>> {
        FIELDS
            .iter()
            .map(|field| {
                let members = self.field_members(field)?;
                Ok(FieldState {
                    field: (*field).to_string(),
                    members,
                    recall: self.running_recall(field, members, rules)?,
                    seat: self
                        .conn
                        .query_row(
                            "SELECT name, address, election_id, since, until FROM dao_seats WHERE field = ?1 AND until > ?2",
                            params![field, stamp(now)],
                            |row| {
                                Ok(Seat {
                                    name: row.get(0)?,
                                    address: row.get(1)?,
                                    election_id: row.get::<_, i64>(2)? as u64,
                                    since: row.get(3)?,
                                    until: row.get(4)?,
                                })
                            },
                        )
                        .optional()?,
                    election: self
                        .conn
                        .query_row(
                            &format!("SELECT {ELECTION_COLUMNS} FROM dao_elections e WHERE e.field = ?1 ORDER BY e.id DESC LIMIT 1"),
                            params![field],
                            election_row,
                        )
                        .optional()?,
                })
            })
            .collect()
    }

    pub fn election(&self, id: u64) -> Result<ElectionDetail> {
        let election = self.election_row(id)?;
        let key = params![id as i64];
        let nominees = self
            .conn
            .prepare(
                "SELECT n.id, n.address, n.name, n.statement, n.short_term, n.rejected, n.hidden,
                    (SELECT COUNT(*) FROM dao_election_voices v WHERE v.nominee_id = n.id) AS voices
                 FROM dao_election_nominees n WHERE n.election_id = ?1 ORDER BY voices DESC, n.id",
            )?
            .query_map(key, |row| {
                let shown = !row.get::<_, bool>(6)?;
                Ok(Nominee {
                    id: row.get::<_, i64>(0)? as u64,
                    address: row.get(1)?,
                    name: shown.then(|| row.get(2)).transpose()?,
                    statement: shown.then(|| row.get(3)).transpose()?,
                    short_term: row.get(4)?,
                    rejected: row.get(5)?,
                    voices: row.get(7)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        let voices = self
            .conn
            .prepare(
                "SELECT id, nominee_id, address, reason, hidden FROM dao_election_voices WHERE election_id = ?1 ORDER BY id",
            )?
            .query_map(key, |row| {
                Ok(Voice {
                    id: row.get::<_, i64>(0)? as u64,
                    nominee: row.get::<_, i64>(1)? as u64,
                    address: row.get(2)?,
                    reason: (!row.get::<_, bool>(4)?).then(|| row.get(3)).transpose()?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        let objections = self
            .conn
            .prepare(
                "SELECT o.id, o.round, o.address, o.ground, o.text, o.answer, o.hidden, o.withdrawn,
                    (SELECT COUNT(*) FROM dao_objection_views v WHERE v.objection_id = o.id AND v.reasoned = 1),
                    (SELECT COUNT(*) FROM dao_objection_views v WHERE v.objection_id = o.id AND v.reasoned = 0)
                 FROM dao_election_objections o WHERE o.election_id = ?1 ORDER BY o.id",
            )?
            .query_map(key, |row| {
                let shown = !row.get::<_, bool>(6)?;
                let (reasoned, unreasoned): (u32, u32) = (row.get(8)?, row.get(9)?);
                let state = if row.get(7)? {
                    "withdrawn"
                } else if unreasoned >= DISMISS_VIEWS && reasoned == 0 {
                    "set_aside"
                } else {
                    "standing"
                };
                Ok(Objection {
                    id: row.get::<_, i64>(0)? as u64,
                    round: row.get(1)?,
                    address: row.get(2)?,
                    ground: row.get(3)?,
                    text: if shown { row.get(4)? } else { None },
                    answer: if shown { row.get(5)? } else { None },
                    state: state.into(),
                    reasoned,
                    unreasoned,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(ElectionDetail {
            members: self.field_members(&election.field)?,
            election,
            nominees,
            voices,
            objections,
        })
    }

    pub fn my_part(&self, id: u64, person: &Person) -> Result<MyPart> {
        let election = self.election_row(id)?;
        let field = self.citizen(&person.user_id)?.and_then(|c| c.field);
        let ids = |sql: &str| -> Result<Vec<u64>> {
            Ok(self
                .conn
                .prepare(sql)?
                .query_map(params![id as i64, person.user_id], |row| {
                    row.get::<_, i64>(0)
                })?
                .map(|id| id.map(|id| id as u64))
                .collect::<rusqlite::Result<_>>()?)
        };
        let nominee =
            ids("SELECT id FROM dao_election_nominees WHERE election_id = ?1 AND user_id = ?2")?;
        let views = self
            .conn
            .prepare(
                "SELECT v.objection_id, v.reasoned FROM dao_objection_views v
                 JOIN dao_election_objections o ON o.id = v.objection_id WHERE o.election_id = ?1 AND v.user_id = ?2",
            )?
            .query_map(params![id as i64, person.user_id], |row| {
                Ok((row.get::<_, i64>(0)? as u64, row.get(1)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(MyPart {
            member: field.as_deref() == Some(election.field.as_str()),
            invited: election.running()
                && nominee.is_empty()
                && self.count(
                    "SELECT COUNT(*) FROM dao_election_invites WHERE election_id = ?1 AND address = ?2",
                    &[&(id as i64), &person.address],
                )? > 0,
            nominee: nominee.first().copied(),
            voice: ids("SELECT nominee_id FROM dao_election_voices WHERE election_id = ?1 AND user_id = ?2")?
                .first()
                .copied(),
            objections: ids("SELECT id FROM dao_election_objections WHERE election_id = ?1 AND user_id = ?2")?,
            views,
        })
    }

    /// Running elections in which this address was asked to stand and has not.
    pub fn invitations(&self, person: &Person) -> Result<Vec<u64>> {
        Ok(self
            .conn
            .prepare(
                "SELECT e.id FROM dao_elections e JOIN dao_election_invites i ON i.election_id = e.id
                 WHERE e.status = 'nomination' AND i.address = ?1 AND NOT EXISTS
                 (SELECT 1 FROM dao_election_nominees n WHERE n.election_id = e.id AND n.user_id = ?2)",
            )?
            .query_map(params![person.address, person.user_id], |row| row.get::<_, i64>(0))?
            .map(|id| id.map(|id| id as u64))
            .collect::<rusqlite::Result<_>>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WHY: &str = "Because they have helped everybody here.";

    fn person(n: u32) -> Person {
        Person {
            user_id: format!("user-{n}"),
            address: format!("zpq1addressofpersonnumber{n}"),
        }
    }

    struct Circle {
        db: DaoDb,
        rules: ElectionRules,
        now: DateTime<Utc>,
        id: u64,
    }

    impl Circle {
        /// `n` citizens of "arts" with a running election.
        fn new(n: u32) -> Self {
            let (db, rules, now) = (
                DaoDb::in_memory().unwrap(),
                ElectionRules::default(),
                Utc::now(),
            );
            for i in 0..n {
                db.save_citizen(&person(i), Some("arts"), now).unwrap();
            }
            let id = db.open_election(&person(0), &rules, now).unwrap();
            Self { db, rules, now, id }
        }

        fn stand(&self, n: u32) -> u64 {
            self.db
                .stand(self.id, &person(n), &format!("Name {n}"), WHY)
                .unwrap();
            self.db
                .my_part(self.id, &person(n))
                .unwrap()
                .nominee
                .unwrap()
        }

        fn voice(&self, n: u32, nominee: u64) {
            self.db
                .voice(self.id, &person(n), nominee, WHY, self.now)
                .unwrap();
        }

        /// Let `days` pass and return the new status.
        fn pass(&mut self, days: i64) -> String {
            self.now += Duration::days(days);
            self.db.advance_elections(&self.rules, self.now).unwrap();
            self.db.election(self.id).unwrap().election.status
        }

        fn object(&self, n: u32) -> u64 {
            self.db
                .object(self.id, &person(n), "safety", WHY, self.now)
                .unwrap();
            self.db
                .my_part(self.id, &person(n))
                .unwrap()
                .objections
                .pop()
                .unwrap()
        }

        fn holder(&self) -> Option<Seat> {
            self.db
                .assembly(&self.rules, self.now)
                .unwrap()
                .into_iter()
                .find(|f| f.field == "arts")
                .unwrap()
                .seat
        }
    }

    fn code<T: std::fmt::Debug>(result: Result<T>) -> &'static str {
        result.unwrap_err().code()
    }

    #[test]
    fn without_objection_the_most_supported_person_takes_the_seat_for_half_a_year() {
        let mut c = Circle::new(4);
        let (a, b) = (c.stand(0), c.stand(1));
        c.voice(0, a);
        c.voice(2, a);
        c.voice(1, b);
        assert_eq!(c.pass(6), "nomination");
        assert_eq!(c.pass(1), "review");
        assert_eq!(
            code(c.db.stand(c.id, &person(2), "Late", WHY)),
            "wrong_phase"
        );
        // Reading the reasons changes a mind.
        c.voice(2, b);
        assert_eq!(c.pass(3), "objection");
        assert_eq!(c.db.election(c.id).unwrap().election.candidate, Some(b));
        assert_eq!(
            code(c.db.voice(c.id, &person(2), a, WHY, c.now)),
            "wrong_phase"
        );
        assert!(c.holder().is_none());
        assert_eq!(c.pass(3), "elected");
        let seat = c.holder().unwrap();
        assert_eq!(
            (seat.name.as_str(), seat.until),
            ("Name 1", stamp(c.now + Duration::days(180)))
        );
        c.now += Duration::days(181);
        assert!(c.holder().is_none());
    }

    #[test]
    fn a_standing_objection_beats_any_number_of_supporters() {
        let mut c = Circle::new(9);
        let (a, b) = (c.stand(0), c.stand(1));
        for n in 0..7 {
            c.voice(n, a);
        }
        c.voice(7, b);
        c.pass(7);
        assert_eq!(c.pass(3), "objection");
        let objection = c.object(8);
        // Everyone else finds it unreasoned, one person defends it: it stands.
        for n in 1..7 {
            c.db.view_objection(objection, &person(n), false).unwrap();
        }
        c.db.view_objection(objection, &person(7), true).unwrap();
        assert_eq!(c.pass(3), "resolving");
        assert_eq!(
            code(c.db.object(c.id, &person(2), "safety", WHY, c.now)),
            "wrong_phase"
        );
        assert_eq!(c.pass(3), "objection");
        let detail = c.db.election(c.id).unwrap();
        assert_eq!(
            (detail.election.candidate, detail.election.round),
            (Some(b), 2)
        );
        // The old objection does not follow the next person.
        assert_eq!(c.pass(3), "elected");
        assert_eq!(c.holder().unwrap().name, "Name 1");
    }

    #[test]
    fn an_undefended_objection_is_set_aside_by_three_people_not_two() {
        for (views, expected) in [(2, "resolving"), (3, "elected")] {
            let mut c = Circle::new(6);
            let a = c.stand(0);
            for n in 0..4 {
                c.voice(n, a);
            }
            c.pass(7);
            c.pass(3);
            let objection = c.object(5);
            for n in 1..=views {
                c.db.view_objection(objection, &person(n), false).unwrap();
            }
            assert_eq!(c.pass(3), expected);
        }
    }

    #[test]
    fn an_answer_with_a_shorter_term_can_settle_an_objection() {
        let mut c = Circle::new(4);
        let a = c.stand(0);
        for n in 0..3 {
            c.voice(n, a);
        }
        c.pass(7);
        c.pass(3);
        let objection = c.object(3);
        assert_eq!(
            code(c.db.object(c.id, &person(3), "safety", WHY, c.now)),
            "already_objected"
        );
        assert_eq!(
            code(c.db.object(c.id, &person(0), "safety", WHY, c.now)),
            "not_yours"
        );
        assert_eq!(
            code(c.db.object(c.id, &person(1), "dislike", WHY, c.now)),
            "invalid_text"
        );
        assert_eq!(
            code(c.db.view_objection(objection, &person(3), true)),
            "not_yours"
        );
        assert_eq!(
            code(c.db.view_objection(objection, &person(0), false)),
            "not_yours"
        );
        assert_eq!(
            code(c.db.answer_objection(objection, &person(1), WHY, true)),
            "not_yours"
        );
        assert_eq!(
            code(c.db.withdraw_objection(objection, &person(1))),
            "not_yours"
        );
        c.db.answer_objection(objection, &person(0), WHY, true)
            .unwrap();
        assert_eq!(c.pass(3), "resolving");
        c.db.withdraw_objection(objection, &person(3)).unwrap();
        assert_eq!(c.pass(3), "elected");
        assert_eq!(c.holder().unwrap().until, stamp(c.now + Duration::days(90)));
    }

    #[test]
    fn elections_without_people_or_voices_fail_and_can_be_repeated() {
        let mut c = Circle::new(3);
        assert_eq!(
            code(c.db.open_election(&person(1), &c.rules, c.now)),
            "seat_not_open"
        );
        assert_eq!(c.pass(7), "failed");
        assert_eq!(
            c.db.election(c.id).unwrap().election.outcome.as_deref(),
            Some("no_candidates")
        );
        c.id = c.db.open_election(&person(1), &c.rules, c.now).unwrap();
        let a = c.stand(0);
        c.voice(0, a);
        c.voice(1, a);
        c.pass(7);
        assert_eq!(c.pass(3), "failed");
        assert_eq!(
            c.db.election(c.id).unwrap().election.outcome.as_deref(),
            Some("few_voices")
        );
    }

    #[test]
    fn only_citizens_of_the_field_take_part_and_leaving_removes_their_voice() {
        let mut c = Circle::new(5);
        let (a, b) = (c.stand(0), c.stand(1));
        c.db.save_citizen(&person(9), Some("peace"), c.now).unwrap();
        assert_eq!(
            code(c.db.voice(c.id, &person(9), a, WHY, c.now)),
            "not_member"
        );
        assert_eq!(
            code(c.db.voice(c.id, &person(8), a, WHY, c.now)),
            "not_member"
        );
        assert_eq!(
            code(c.db.open_election(&person(9), &c.rules, c.now)),
            "too_few_members"
        );
        assert_eq!(
            code(c.db.voice(c.id, &person(2), 999, WHY, c.now)),
            "no_candidate"
        );
        for n in 0..4 {
            c.voice(n, a);
        }
        c.voice(4, b);
        c.db.save_citizen(&person(3), Some("peace"), c.now).unwrap();
        assert_eq!(c.db.election(c.id).unwrap().voices.len(), 4);
        c.pass(7);
        c.pass(3);
        // The proposed person leaves: the next one is proposed at once.
        c.db.remove_citizen("user-0", c.now).unwrap();
        assert_eq!(c.pass(0), "objection");
        assert_eq!(c.db.election(c.id).unwrap().election.candidate, Some(b));
        c.db.step_down(c.id, &person(1)).unwrap();
        assert_eq!(c.pass(0), "failed");
    }

    /// Elect person 0 without objections; returns with the seat taken.
    fn elect(c: &mut Circle) {
        let a = c.stand(0);
        for n in 0..3 {
            c.voice(n, a);
        }
        for days in [7, 3, 3] {
            c.pass(days);
        }
        assert_eq!(c.holder().unwrap().name, "Name 0");
    }

    #[test]
    fn two_terms_in_a_row_are_the_limit_and_renewal_opens_two_weeks_early() {
        let mut c = Circle::new(3);
        elect(&mut c);
        c.now += Duration::days(165);
        assert_eq!(
            code(c.db.open_election(&person(1), &c.rules, c.now)),
            "seat_not_open"
        );
        c.now += Duration::days(2);
        c.id = c.db.open_election(&person(1), &c.rules, c.now).unwrap();
        elect(&mut c);
        c.now += Duration::days(170);
        c.id = c.db.open_election(&person(1), &c.rules, c.now).unwrap();
        assert_eq!(
            code(c.db.stand(c.id, &person(0), "Name 0", WHY)),
            "term_limit"
        );
        c.stand(1);
    }

    #[test]
    fn a_seat_holder_resigns_before_changing_field_and_leaving_frees_the_seat() {
        let mut c = Circle::new(3);
        elect(&mut c);
        assert_eq!(
            code(c.db.save_citizen(&person(0), Some("peace"), c.now)),
            "seat_held"
        );
        assert_eq!(code(c.db.resign_seat(&person(1), c.now)), "not_yours");
        // A new wallet alone changes nothing.
        c.db.save_citizen(&person(0), Some("arts"), c.now).unwrap();
        c.db.resign_seat(&person(0), c.now).unwrap();
        assert!(c.holder().is_none());
        c.db.save_citizen(&person(0), Some("peace"), c.now).unwrap();
        c.db.save_citizen(&person(0), Some("arts"), c.now).unwrap();
        c.id = c.db.open_election(&person(1), &c.rules, c.now).unwrap();
        elect(&mut c);
        c.db.remove_citizen("user-0", c.now).unwrap();
        assert!(c.holder().is_none());
    }

    #[test]
    fn invitations_reach_only_the_invited_and_reveal_nothing() {
        let c = Circle::new(3);
        c.db.invite(c.id, &person(0), &person(1).address).unwrap();
        // Not a citizen at all: same answer.
        c.db.invite(c.id, &person(0), &person(77).address).unwrap();
        assert_eq!(
            code(c.db.invite(c.id, &person(0), "0x1234567890123456789012345")),
            "invalid_text"
        );
        c.db.invite(c.id, &person(0), &person(78).address).unwrap();
        assert_eq!(
            code(c.db.invite(c.id, &person(0), &person(79).address)),
            "too_many_invites"
        );
        assert!(c.db.my_part(c.id, &person(1)).unwrap().invited);
        assert!(!c.db.my_part(c.id, &person(2)).unwrap().invited);
        assert_eq!(c.db.invitations(&person(1)).unwrap(), vec![c.id]);
        c.stand(1);
        assert!(c.db.invitations(&person(1)).unwrap().is_empty());
        let public = serde_json::to_string(&c.db.election(c.id).unwrap()).unwrap();
        assert!(
            !public.contains("user-") && !public.contains(&person(77).address),
            "{public}"
        );
    }

    #[test]
    fn hidden_text_disappears_but_the_voice_still_counts() {
        let c = Circle::new(3);
        let a = c.stand(0);
        c.voice(1, a);
        let voice = c.db.election(c.id).unwrap().voices[0].id;
        c.db.hide_election_text(c.id, "voice", voice).unwrap();
        c.db.hide_election_text(c.id, "nominee", a).unwrap();
        assert_eq!(
            code(c.db.hide_election_text(c.id + 1, "voice", voice)),
            "not_found"
        );
        let detail = c.db.election(c.id).unwrap();
        assert!(detail.voices[0].reason.is_none() && detail.nominees[0].name.is_none());
        assert_eq!(detail.nominees[0].voices, 1);
    }

    #[test]
    fn a_third_of_the_field_calls_an_early_election_and_the_holder_stays_meanwhile() {
        let mut c = Circle::new(12);
        elect(&mut c);
        let until = c.holder().unwrap().until;
        assert_eq!(
            code(c.db.open_recall(&person(0), WHY, &c.rules, c.now)),
            "not_yours"
        );
        let recall = c.db.open_recall(&person(1), WHY, &c.rules, c.now).unwrap();
        assert_eq!(
            code(c.db.open_recall(&person(2), WHY, &c.rules, c.now)),
            "recall_blocked"
        );
        assert_eq!(
            code(c.db.support_recall(recall, &person(0), true, &c.rules, c.now)),
            "not_yours"
        );
        assert_eq!(
            code(c.db.answer_recall(recall, &person(1), WHY)),
            "not_yours"
        );
        c.db.answer_recall(recall, &person(0), WHY).unwrap();
        // 12 people: four are needed; changing one's mind is possible.
        for n in [2, 3, 3] {
            assert_eq!(
                c.db.support_recall(recall, &person(n), true, &c.rules, c.now)
                    .unwrap(),
                None
            );
        }
        c.db.support_recall(recall, &person(3), false, &c.rules, c.now)
            .unwrap();
        assert_eq!(
            c.db.support_recall(recall, &person(4), true, &c.rules, c.now)
                .unwrap(),
            None
        );
        c.id =
            c.db.support_recall(recall, &person(5), true, &c.rules, c.now)
                .unwrap()
                .unwrap();
        assert_eq!(
            code(c.db.support_recall(recall, &person(6), true, &c.rules, c.now)),
            "petition_closed"
        );
        assert_eq!(c.holder().unwrap().until, until);
        // Another person wins and gets a full term.
        let b = c.stand(1);
        for n in 1..4 {
            c.voice(n, b);
        }
        for days in [7, 3, 3] {
            c.pass(days);
        }
        let seat = c.holder().unwrap();
        assert_eq!(
            (seat.name.as_str(), seat.until),
            ("Name 1", stamp(c.now + Duration::days(180)))
        );
    }

    #[test]
    fn a_confirmed_holder_keeps_the_original_term_and_it_is_not_a_new_one() {
        let mut c = Circle::new(3);
        elect(&mut c);
        c.now += Duration::days(167);
        c.id = c.db.open_election(&person(1), &c.rules, c.now).unwrap();
        elect(&mut c);
        let until = c.holder().unwrap().until;
        // Second term in a row: no third one, but a recall may confirm it.
        c.db.save_citizen(&person(3), Some("arts"), c.now).unwrap();
        let recall = c.db.open_recall(&person(1), WHY, &c.rules, c.now).unwrap();
        c.db.support_recall(recall, &person(2), true, &c.rules, c.now)
            .unwrap();
        c.id =
            c.db.support_recall(recall, &person(3), true, &c.rules, c.now)
                .unwrap()
                .unwrap();
        elect(&mut c);
        assert_eq!(c.holder().unwrap().until, until);
        assert_eq!(
            c.db.election(c.id).unwrap().election.outcome.as_deref(),
            Some("confirmed")
        );
        // Right after that nobody can start again.
        assert_eq!(
            code(c.db.open_recall(&person(1), WHY, &c.rules, c.now)),
            "recall_blocked"
        );
        c.now += Duration::days(15);
        c.db.open_recall(&person(1), WHY, &c.rules, c.now).unwrap();
    }

    #[test]
    fn a_recall_ends_with_its_deadline_or_with_the_holder() {
        let mut c = Circle::new(3);
        elect(&mut c);
        let state = |c: &Circle| {
            c.db.assembly(&c.rules, c.now)
                .unwrap()
                .into_iter()
                .find(|f| f.field == "arts")
                .unwrap()
                .recall
        };
        let recall = c.db.open_recall(&person(1), WHY, &c.rules, c.now).unwrap();
        assert_eq!(state(&c).unwrap().supporters, 1);
        c.db.hide_recall(recall).unwrap();
        assert!(state(&c).unwrap().reason.is_none());
        c.db.resign_seat(&person(0), c.now).unwrap();
        c.db.advance_assembly(&c.rules, c.now).unwrap();
        assert!(state(&c).is_none());
        assert_eq!(
            code(c.db.open_recall(&person(1), WHY, &c.rules, c.now)),
            "no_candidate"
        );
        c.id = c.db.open_election(&person(1), &c.rules, c.now).unwrap();
        elect(&mut c);
        c.now += Duration::days(15);
        let recall = c.db.open_recall(&person(1), WHY, &c.rules, c.now).unwrap();
        // Leaving the field takes the support away.
        c.db.save_citizen(&person(1), Some("peace"), c.now).unwrap();
        assert_eq!(state(&c).unwrap().supporters, 0);
        c.now += Duration::days(14);
        c.db.advance_assembly(&c.rules, c.now).unwrap();
        assert_eq!(
            code(c.db.support_recall(recall, &person(2), true, &c.rules, c.now)),
            "petition_closed"
        );
    }

    #[test]
    fn nobody_waits_shorter_after_an_outage() {
        let mut c = Circle::new(3);
        c.stand(0);
        assert_eq!(c.pass(40), "review");
        assert_eq!(
            c.db.election(c.id).unwrap().election.phase_ends_at,
            stamp(c.now + Duration::days(3))
        );
    }
}
