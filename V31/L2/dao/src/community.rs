//! Citizens and petitions — the first step of the assembly
//! (`docs/plans/ZION-DAO-PARLAMENT.md`, phase 2).
//!
//! A **citizen** is a signed-in account with a ZION address that has confirmed
//! it wants to take part; no balance is needed, everyone may elect. A
//! **petition** is a citizen's idea for one of the twelve fields; once enough
//! citizens support it, it waits for the chamber. Nothing here decides about
//! money or parameters: a petition never turns into a proposal by itself.
//!
//! Membership is keyed by the login account, not by the address, so it
//! survives the move to a new wallet. Addresses and balances always come from
//! the caller's session and the chain — this module only stores what the API
//! layer has already verified.

use std::collections::BTreeMap;

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use rusqlite::{params, OptionalExtension, Row, Transaction, TransactionBehavior};
use serde::Serialize;
use thiserror::Error;

use crate::db::DaoDb;

/// The twelve fields of the round table, in seat order. Same ids as
/// `apps/dao/src/lib/assembly.ts`.
pub const FIELDS: [&str; 12] = [
    "aid",
    "health",
    "education",
    "technology",
    "science",
    "economy",
    "spirit",
    "arts",
    "culture",
    "politics",
    "security",
    "peace",
];

/// Twelve circles of twelve people.
pub const FIELD_MEMBERS: u32 = 144;

pub const TITLE_CHARS: std::ops::RangeInclusive<usize> = 5..=120;
pub const BODY_CHARS: std::ops::RangeInclusive<usize> = 20..=4_000;

#[derive(Debug, Error)]
pub enum CommunityError {
    #[error("sign up as a citizen first")]
    NotCitizen,
    #[error("unknown field")]
    UnknownField,
    #[error("this field already has {FIELD_MEMBERS} members")]
    FieldFull,
    #[error("this address already belongs to another citizen")]
    AddressTaken,
    #[error("title needs 5–120 characters and text 20–4000")]
    InvalidText,
    #[error("you already have {0} open petitions")]
    TooManyPetitions(u32),
    #[error("petition not found")]
    NotFound,
    #[error("this petition no longer collects support")]
    Closed,
    #[error("you already support this petition")]
    AlreadySupported,
    #[error("only the author can withdraw a petition")]
    NotAuthor,
    #[error("the author cannot take support back, only withdraw the petition")]
    AuthorSupport,
    #[error("resign from your seat first")]
    SeatHeld,
    #[error("choose this field first")]
    NotMember,
    #[error("the field needs at least {0} citizens for an election")]
    TooFewMembers(u32),
    #[error("the seat is taken or an election is already running")]
    SeatNotOpen,
    #[error("this step of the election is over or has not started")]
    WrongPhase,
    #[error("two terms in a row are the limit")]
    TermLimit,
    #[error("no such candidate")]
    NoCandidate,
    #[error("you have already raised an objection")]
    AlreadyObjected,
    #[error("this is not yours to do")]
    NotYours,
    #[error("you have already invited three people")]
    TooManyInvites,
    #[error("a recall or an election is running, or one has just ended")]
    RecallBlocked,
    #[error("the assembly needs at least {0} seated members")]
    TooFewSeats(u32),
    #[error("only seated members decide")]
    NotSeated,
    #[error("another chamber prepares this")]
    OtherChamber,
    #[error("this petition is not waiting for the assembly")]
    NotWaiting,
    #[error("database error: {0}")]
    Database(#[from] rusqlite::Error),
}

impl CommunityError {
    /// Stable code the web translates for people.
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotCitizen => "not_citizen",
            Self::UnknownField => "unknown_field",
            Self::FieldFull => "field_full",
            Self::AddressTaken => "address_taken",
            Self::InvalidText => "invalid_text",
            Self::TooManyPetitions(_) => "too_many_petitions",
            Self::NotFound => "not_found",
            Self::Closed => "petition_closed",
            Self::AlreadySupported => "already_supported",
            Self::NotAuthor => "not_author",
            Self::AuthorSupport => "author_support",
            Self::SeatHeld => "seat_held",
            Self::NotMember => "not_member",
            Self::TooFewMembers(_) => "too_few_members",
            Self::SeatNotOpen => "seat_not_open",
            Self::WrongPhase => "wrong_phase",
            Self::TermLimit => "term_limit",
            Self::NoCandidate => "no_candidate",
            Self::AlreadyObjected => "already_objected",
            Self::NotYours => "not_yours",
            Self::TooManyInvites => "too_many_invites",
            Self::RecallBlocked => "recall_blocked",
            Self::TooFewSeats(_) => "too_few_seats",
            Self::NotSeated => "not_seated",
            Self::OtherChamber => "other_chamber",
            Self::NotWaiting => "not_waiting",
            Self::Database(_) => "internal",
        }
    }
}

pub(crate) type Result<T> = std::result::Result<T, CommunityError>;

/// A verified person: login account and its active ZION address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Person {
    pub user_id: String,
    pub address: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Citizen {
    #[serde(skip)]
    pub user_id: String,
    pub address: String,
    pub field: Option<String>,
    pub registered_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Petition {
    pub id: u64,
    pub author: String,
    #[serde(skip)]
    pub author_user: String,
    pub field: String,
    pub title: String,
    pub body: String,
    /// `open`, `supported`, `expired`, `withdrawn` (hidden ones are not served).
    pub status: String,
    pub supporters: u32,
    pub created_at: String,
    pub closes_at: String,
    pub decided_at: Option<String>,
    /// At the assembly: `open`, `accepted`, `declined` or `returned`.
    pub matter: Option<String>,
}

/// Fixed-width UTC text, so SQL can compare times as strings.
pub(crate) fn stamp(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// Trim and drop control characters (new lines stay in the body).
pub(crate) fn clean(text: &str, multiline: bool) -> String {
    text.replace("\r\n", "\n")
        .chars()
        .filter(|c| !c.is_control() || (multiline && *c == '\n'))
        .collect::<String>()
        .trim()
        .to_string()
}

fn check_field(field: &str) -> Result<()> {
    if FIELDS.contains(&field) {
        Ok(())
    } else {
        Err(CommunityError::UnknownField)
    }
}

/// ?1 is always "now"; an open petition past its deadline reads as expired.
const PETITION_COLUMNS: &str = "p.id, p.author, p.author_user, p.field, p.title, p.body,
    CASE WHEN p.status = 'open' AND p.closes_at <= ?1 THEN 'expired' ELSE p.status END AS state,
    (SELECT COUNT(*) FROM dao_petition_supports s WHERE s.petition_id = p.id) AS supporters,
    p.created_at, p.closes_at, p.decided_at,
    (SELECT CASE WHEN m.status = 'decided' THEN CASE m.accepts WHEN 1 THEN 'accepted' ELSE 'declined' END
        WHEN m.status = 'open' THEN 'open' ELSE 'returned' END
     FROM dao_matters m WHERE m.petition_id = p.id ORDER BY m.id DESC LIMIT 1) AS matter";

fn petition_row(row: &Row<'_>) -> rusqlite::Result<Petition> {
    Ok(Petition {
        id: row.get::<_, i64>(0)? as u64,
        author: row.get(1)?,
        author_user: row.get(2)?,
        field: row.get(3)?,
        title: row.get(4)?,
        body: row.get(5)?,
        status: row.get(6)?,
        supporters: row.get(7)?,
        created_at: row.get(8)?,
        closes_at: row.get(9)?,
        decided_at: row.get(10)?,
        matter: row.get(11)?,
    })
}

pub(crate) const SCHEMA: &str = r#"
    CREATE TABLE IF NOT EXISTS dao_citizens (
        user_id       TEXT PRIMARY KEY,
        address       TEXT NOT NULL UNIQUE,
        field         TEXT,
        registered_at TEXT NOT NULL
    );

    CREATE TABLE IF NOT EXISTS dao_petitions (
        id          INTEGER PRIMARY KEY AUTOINCREMENT,
        author_user TEXT NOT NULL,
        author      TEXT NOT NULL,
        field       TEXT NOT NULL,
        title       TEXT NOT NULL,
        body        TEXT NOT NULL,
        status      TEXT NOT NULL DEFAULT 'open',  -- open|supported|withdrawn|hidden
        created_at  TEXT NOT NULL,
        closes_at   TEXT NOT NULL,
        decided_at  TEXT
    );

    CREATE TABLE IF NOT EXISTS dao_petition_supports (
        petition_id INTEGER NOT NULL REFERENCES dao_petitions(id),
        user_id     TEXT NOT NULL,
        address     TEXT NOT NULL,
        created_at  TEXT NOT NULL,
        PRIMARY KEY (petition_id, user_id),
        UNIQUE (petition_id, address)
    );
"#;

impl DaoDb {
    /// Takes the write lock up front. These steps read before they write, and
    /// the chain scanner writes through a second connection: a transaction
    /// that upgrades later fails at once instead of waiting its turn.
    pub(crate) fn write_transaction(&self) -> rusqlite::Result<Transaction<'_>> {
        Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
    }

    pub fn citizen(&self, user_id: &str) -> Result<Option<Citizen>> {
        Ok(self
            .conn
            .query_row(
                "SELECT user_id, address, field, registered_at FROM dao_citizens WHERE user_id = ?1",
                params![user_id],
                |row| {
                    Ok(Citizen {
                        user_id: row.get(0)?,
                        address: row.get(1)?,
                        field: row.get(2)?,
                        registered_at: row.get(3)?,
                    })
                },
            )
            .optional()?)
    }

    /// Sign up, or change the field / refresh the address of a citizen.
    pub fn save_citizen(
        &self,
        person: &Person,
        field: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<Citizen> {
        let tx = self.write_transaction()?;
        let taken: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM dao_citizens WHERE address = ?1 AND user_id <> ?2)",
            params![person.address, person.user_id],
            |row| row.get(0),
        )?;
        if taken {
            return Err(CommunityError::AddressTaken);
        }
        let before: Option<Option<String>> = tx
            .query_row(
                "SELECT field FROM dao_citizens WHERE user_id = ?1",
                params![person.user_id],
                |row| row.get(0),
            )
            .optional()?;
        if before.flatten().as_deref() != field {
            if self.holds_seat(&person.user_id, now)? {
                return Err(CommunityError::SeatHeld);
            }
            self.leave_elections(&person.user_id)?;
        }
        if let Some(field) = field {
            check_field(field)?;
            let others: u32 = tx.query_row(
                "SELECT COUNT(*) FROM dao_citizens WHERE field = ?1 AND user_id <> ?2",
                params![field, person.user_id],
                |row| row.get(0),
            )?;
            if others >= FIELD_MEMBERS {
                return Err(CommunityError::FieldFull);
            }
        }
        tx.execute(
            "INSERT INTO dao_citizens (user_id, address, field, registered_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(user_id) DO UPDATE SET address = excluded.address, field = excluded.field",
            params![person.user_id, person.address, field, stamp(now)],
        )?;
        tx.commit()?;
        self.citizen(&person.user_id)?
            .ok_or(CommunityError::NotCitizen)
    }

    /// Leave: open petitions are withdrawn and support on open ones dropped.
    /// Anything already decided keeps its record.
    pub fn remove_citizen(&self, user_id: &str, now: DateTime<Utc>) -> Result<()> {
        let now = stamp(now);
        let tx = self.write_transaction()?;
        if tx.execute(
            "DELETE FROM dao_citizens WHERE user_id = ?1",
            params![user_id],
        )? == 0
        {
            return Err(CommunityError::NotCitizen);
        }
        self.leave_elections(user_id)?;
        tx.execute("DELETE FROM dao_seats WHERE user_id = ?1", params![user_id])?;
        tx.execute(
            "UPDATE dao_petitions SET status = 'withdrawn', decided_at = ?2
             WHERE author_user = ?1 AND status = 'open' AND closes_at > ?2",
            params![user_id, now],
        )?;
        tx.execute(
            "DELETE FROM dao_petition_supports WHERE user_id = ?1 AND petition_id IN
             (SELECT id FROM dao_petitions WHERE status = 'open' AND closes_at > ?2)",
            params![user_id, now],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// All citizens, and how many chose each field.
    pub fn citizen_counts(&self) -> Result<(u32, BTreeMap<String, u32>)> {
        let total = self
            .conn
            .query_row("SELECT COUNT(*) FROM dao_citizens", [], |row| row.get(0))?;
        let mut statement = self.conn.prepare(
            "SELECT field, COUNT(*) FROM dao_citizens WHERE field IS NOT NULL GROUP BY field",
        )?;
        let fields = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok((total, fields))
    }

    /// Store a petition; its author is the first supporter.
    #[allow(clippy::too_many_arguments)]
    pub fn create_petition(
        &self,
        person: &Person,
        field: &str,
        title: &str,
        body: &str,
        days: u32,
        max_open: u32,
        now: DateTime<Utc>,
    ) -> Result<u64> {
        check_field(field)?;
        let (title, body) = (clean(title, false), clean(body, true));
        if !TITLE_CHARS.contains(&title.chars().count())
            || !BODY_CHARS.contains(&body.chars().count())
        {
            return Err(CommunityError::InvalidText);
        }
        let closes = stamp(now + Duration::days(i64::from(days)));
        let now = stamp(now);
        let tx = self.write_transaction()?;
        let open: u32 = tx.query_row(
            "SELECT COUNT(*) FROM dao_petitions
             WHERE author_user = ?1 AND status = 'open' AND closes_at > ?2",
            params![person.user_id, now],
            |row| row.get(0),
        )?;
        if open >= max_open {
            return Err(CommunityError::TooManyPetitions(open));
        }
        tx.execute(
            "INSERT INTO dao_petitions (author_user, author, field, title, body, created_at, closes_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![person.user_id, person.address, field, title, body, now, closes],
        )?;
        let id = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO dao_petition_supports (petition_id, user_id, address, created_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![id, person.user_id, person.address, now],
        )?;
        tx.commit()?;
        Ok(id as u64)
    }

    pub fn petition(&self, id: u64, now: DateTime<Utc>) -> Result<Petition> {
        self.conn
            .query_row(
                &format!(
                    "SELECT {PETITION_COLUMNS} FROM dao_petitions p
                     WHERE p.id = ?2 AND p.status <> 'hidden'"
                ),
                params![stamp(now), id as i64],
                petition_row,
            )
            .optional()?
            .ok_or(CommunityError::NotFound)
    }

    /// Newest first, with the total for paging.
    pub fn petitions(
        &self,
        status: Option<&str>,
        field: Option<&str>,
        limit: u32,
        offset: u32,
        now: DateTime<Utc>,
    ) -> Result<(u32, Vec<Petition>)> {
        let source = format!(
            "FROM (SELECT {PETITION_COLUMNS} FROM dao_petitions p WHERE p.status <> 'hidden')
             WHERE (?2 IS NULL OR state = ?2) AND (?3 IS NULL OR field = ?3)"
        );
        let now = stamp(now);
        let total = self.conn.query_row(
            &format!("SELECT COUNT(*) {source}"),
            params![now, status, field],
            |row| row.get(0),
        )?;
        let mut statement = self.conn.prepare(&format!(
            "SELECT * {source} ORDER BY id DESC LIMIT ?4 OFFSET ?5"
        ))?;
        let rows = statement
            .query_map(params![now, status, field, limit, offset], petition_row)?
            .collect::<rusqlite::Result<_>>()?;
        Ok((total, rows))
    }

    /// Visible petitions this account supports, newest first.
    pub fn supported_petitions(&self, user_id: &str) -> Result<Vec<u64>> {
        let mut statement = self.conn.prepare(
            "SELECT s.petition_id FROM dao_petition_supports s JOIN dao_petitions p ON p.id = s.petition_id
             WHERE s.user_id = ?1 AND p.status <> 'hidden' ORDER BY s.petition_id DESC LIMIT 500",
        )?;
        let ids = statement
            .query_map(params![user_id], |row| row.get::<_, i64>(0))?
            .map(|id| id.map(|id| id as u64))
            .collect::<rusqlite::Result<_>>()?;
        Ok(ids)
    }

    /// Add support. Reaching `needed` closes the petition as supported.
    pub fn add_support(
        &self,
        id: u64,
        person: &Person,
        needed: u32,
        now: DateTime<Utc>,
    ) -> Result<Petition> {
        let at = stamp(now);
        let tx = self.write_transaction()?;
        if self.petition(id, now)?.status != "open" {
            return Err(CommunityError::Closed);
        }
        let already: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM dao_petition_supports
             WHERE petition_id = ?1 AND (user_id = ?2 OR address = ?3))",
            params![id as i64, person.user_id, person.address],
            |row| row.get(0),
        )?;
        if already {
            return Err(CommunityError::AlreadySupported);
        }
        tx.execute(
            "INSERT INTO dao_petition_supports (petition_id, user_id, address, created_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![id as i64, person.user_id, person.address, at],
        )?;
        tx.execute(
            "UPDATE dao_petitions SET status = 'supported', decided_at = ?2
             WHERE id = ?1 AND status = 'open' AND
             (SELECT COUNT(*) FROM dao_petition_supports WHERE petition_id = ?1) >= ?3",
            params![id as i64, at, needed],
        )?;
        tx.commit()?;
        self.petition(id, now)
    }

    /// Take support back while the petition is still open.
    pub fn remove_support(&self, id: u64, user_id: &str, now: DateTime<Utc>) -> Result<Petition> {
        let petition = self.petition(id, now)?;
        if petition.status != "open" {
            return Err(CommunityError::Closed);
        }
        if petition.author_user == user_id {
            return Err(CommunityError::AuthorSupport);
        }
        self.conn.execute(
            "DELETE FROM dao_petition_supports WHERE petition_id = ?1 AND user_id = ?2",
            params![id as i64, user_id],
        )?;
        self.petition(id, now)
    }

    /// The author takes an open petition back.
    pub fn withdraw_petition(
        &self,
        id: u64,
        user_id: &str,
        now: DateTime<Utc>,
    ) -> Result<Petition> {
        let petition = self.petition(id, now)?;
        if petition.author_user != user_id {
            return Err(CommunityError::NotAuthor);
        }
        if petition.status != "open" {
            return Err(CommunityError::Closed);
        }
        self.conn.execute(
            "UPDATE dao_petitions SET status = 'withdrawn', decided_at = ?2 WHERE id = ?1",
            params![id as i64, stamp(now)],
        )?;
        self.petition(id, now)
    }

    /// Operator removes spam or unlawful text from public view.
    pub fn hide_petition(&self, id: u64, now: DateTime<Utc>) -> Result<()> {
        self.petition(id, now)?;
        self.conn.execute(
            "UPDATE dao_petitions SET status = 'hidden', decided_at = ?2 WHERE id = ?1",
            params![id as i64, stamp(now)],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "A long enough description of the idea.";

    fn person(n: u32) -> Person {
        Person {
            user_id: format!("user-{n}"),
            address: format!("zpq1-address-{n}"),
        }
    }

    fn db_with(citizens: u32) -> DaoDb {
        let db = DaoDb::in_memory().unwrap();
        for n in 0..citizens {
            db.save_citizen(&person(n), None, Utc::now()).unwrap();
        }
        db
    }

    fn code<T: std::fmt::Debug>(result: Result<T>) -> &'static str {
        result.unwrap_err().code()
    }

    #[test]
    fn citizen_signs_up_once_and_keeps_membership_after_a_wallet_change() {
        let db = db_with(1);
        let first = db.citizen("user-0").unwrap().unwrap();
        let moved = Person {
            address: "zpq1-new".into(),
            ..person(0)
        };
        let later = Utc::now() + Duration::days(3);
        let saved = db.save_citizen(&moved, Some("arts"), later).unwrap();
        assert_eq!(saved.address, "zpq1-new");
        assert_eq!(saved.field.as_deref(), Some("arts"));
        assert_eq!(saved.registered_at, first.registered_at);
        assert_eq!(
            db.citizen_counts().unwrap(),
            (1, BTreeMap::from([("arts".into(), 1)]))
        );
    }

    #[test]
    fn writes_wait_for_the_chain_scanner_instead_of_failing() {
        let path = std::env::temp_dir().join(format!("zion-dao-{}.db", uuid::Uuid::new_v4()));
        let (db, scanner) = (DaoDb::open(&path).unwrap(), DaoDb::open(&path).unwrap());
        let busy = std::thread::spawn(move || {
            // The pause lets the other side in: on a slow disk, writing
            // without a break starves it past SQLite's five seconds.
            for height in 0..300 {
                scanner.set_last_scanned_block(height).unwrap();
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        });
        let results: Vec<_> = (0..150)
            .map(|n| {
                db.save_citizen(&person(n), Some("arts"), Utc::now())
                    .map(|_| ())
            })
            .filter(|result| !matches!(result, Err(CommunityError::FieldFull)))
            .collect();
        busy.join().unwrap();
        drop(db);
        for end in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{end}", path.display()));
        }
        assert_eq!(results.len(), 144);
        for result in results {
            result.unwrap();
        }
    }

    #[test]
    fn one_address_cannot_be_two_citizens() {
        let db = db_with(1);
        let twin = Person {
            user_id: "other-account".into(),
            ..person(0)
        };
        assert_eq!(
            code(db.save_citizen(&twin, None, Utc::now())),
            "address_taken"
        );
    }

    #[test]
    fn a_field_takes_144_people_and_no_more() {
        let db = DaoDb::in_memory().unwrap();
        for n in 0..FIELD_MEMBERS {
            db.save_citizen(&person(n), Some("peace"), Utc::now())
                .unwrap();
        }
        assert_eq!(
            code(db.save_citizen(&person(999), Some("peace"), Utc::now())),
            "field_full"
        );
        // Somebody already inside can save again.
        db.save_citizen(&person(3), Some("peace"), Utc::now())
            .unwrap();
        db.save_citizen(&person(999), Some("arts"), Utc::now())
            .unwrap();
        assert_eq!(
            code(db.save_citizen(&person(5), Some("nonsense"), Utc::now())),
            "unknown_field"
        );
    }

    #[test]
    fn petition_text_is_cleaned_and_measured_in_characters() {
        let db = db_with(1);
        let now = Utc::now();
        let id = db
            .create_petition(
                &person(0),
                "arts",
                "  Žluťoučký\u{0} kůň\n ",
                "První řádek textu.\r\nDruhý řádek.\u{7}",
                30,
                3,
                now,
            )
            .unwrap();
        let petition = db.petition(id, now).unwrap();
        assert_eq!(petition.title, "Žluťoučký kůň");
        assert_eq!(petition.body, "První řádek textu.\nDruhý řádek.");
        for (title, body) in [
            ("abcd", TEXT),
            (&"x".repeat(121), TEXT),
            ("Title", "short"),
            ("Title", &"x".repeat(4_001)),
        ] {
            assert_eq!(
                code(db.create_petition(&person(0), "arts", title, body, 30, 3, now)),
                "invalid_text"
            );
        }
        assert_eq!(
            code(db.create_petition(&person(0), "x", "Title", TEXT, 30, 3, now)),
            "unknown_field"
        );
    }

    #[test]
    fn fifth_supporter_closes_the_petition_and_the_author_is_the_first() {
        let db = db_with(6);
        let now = Utc::now();
        let id = db
            .create_petition(&person(0), "aid", "Title", TEXT, 30, 3, now)
            .unwrap();
        assert_eq!(db.petition(id, now).unwrap().supporters, 1);
        assert_eq!(
            code(db.add_support(id, &person(0), 5, now)),
            "already_supported"
        );
        for n in 1..4 {
            assert_eq!(
                db.add_support(id, &person(n), 5, now).unwrap().status,
                "open"
            );
        }
        let done = db.add_support(id, &person(4), 5, now).unwrap();
        assert_eq!((done.status.as_str(), done.supporters), ("supported", 5));
        assert!(done.decided_at.is_some());
        assert_eq!(
            code(db.add_support(id, &person(5), 5, now)),
            "petition_closed"
        );
        assert_eq!(
            code(db.remove_support(id, "user-2", now)),
            "petition_closed"
        );
        // A decided petition never expires.
        assert_eq!(
            db.petition(id, now + Duration::days(99)).unwrap().status,
            "supported"
        );
    }

    #[test]
    fn same_address_under_another_account_cannot_support_twice() {
        let db = db_with(2);
        let now = Utc::now();
        let id = db
            .create_petition(&person(0), "aid", "Title", TEXT, 30, 3, now)
            .unwrap();
        let twin = Person {
            user_id: "other-account".into(),
            ..person(0)
        };
        assert_eq!(code(db.add_support(id, &twin, 5, now)), "already_supported");
    }

    #[test]
    fn open_petitions_expire_and_free_the_authors_limit() {
        let db = db_with(2);
        let now = Utc::now();
        for _ in 0..3 {
            db.create_petition(&person(0), "aid", "Title", TEXT, 30, 3, now)
                .unwrap();
        }
        assert_eq!(
            code(db.create_petition(&person(0), "aid", "Title", TEXT, 30, 3, now)),
            "too_many_petitions"
        );
        let later = now + Duration::days(31);
        assert_eq!(db.petition(1, later).unwrap().status, "expired");
        assert_eq!(
            code(db.add_support(1, &person(1), 5, later)),
            "petition_closed"
        );
        db.create_petition(&person(0), "arts", "Title", TEXT, 30, 3, later)
            .unwrap();
        let (open, rows) = db.petitions(Some("open"), None, 10, 0, later).unwrap();
        assert_eq!((open, rows[0].id), (1, 4));
        assert_eq!(
            db.petitions(Some("expired"), Some("aid"), 2, 0, later)
                .unwrap()
                .0,
            3
        );
        assert_eq!(db.petitions(None, None, 2, 2, later).unwrap().1.len(), 2);
    }

    #[test]
    fn only_the_author_withdraws_and_hidden_text_is_gone_from_view() {
        let db = db_with(2);
        let now = Utc::now();
        let id = db
            .create_petition(&person(0), "aid", "Title", TEXT, 30, 3, now)
            .unwrap();
        assert_eq!(code(db.withdraw_petition(id, "user-1", now)), "not_author");
        assert_eq!(code(db.remove_support(id, "user-0", now)), "author_support");
        assert_eq!(
            db.withdraw_petition(id, "user-0", now).unwrap().status,
            "withdrawn"
        );
        db.hide_petition(id, now).unwrap();
        assert_eq!(code(db.petition(id, now)), "not_found");
        assert_eq!(db.petitions(None, None, 10, 0, now).unwrap().0, 0);
        assert!(db.supported_petitions("user-0").unwrap().is_empty());
    }

    #[test]
    fn leaving_drops_open_support_but_keeps_decided_records() {
        let db = db_with(3);
        let now = Utc::now();
        let decided = db
            .create_petition(&person(0), "aid", "Title", TEXT, 30, 3, now)
            .unwrap();
        db.add_support(decided, &person(1), 2, now).unwrap();
        let open = db
            .create_petition(&person(2), "aid", "Title", TEXT, 30, 3, now)
            .unwrap();
        db.add_support(open, &person(1), 5, now).unwrap();
        let own = db
            .create_petition(&person(1), "aid", "Title", TEXT, 30, 3, now)
            .unwrap();

        db.remove_citizen("user-1", now).unwrap();
        assert!(db.citizen("user-1").unwrap().is_none());
        assert_eq!(db.petition(decided, now).unwrap().supporters, 2);
        assert_eq!(db.petition(open, now).unwrap().supporters, 1);
        assert_eq!(db.petition(own, now).unwrap().status, "withdrawn");
        assert_eq!(code(db.remove_citizen("user-1", now)), "not_citizen");
    }
}
