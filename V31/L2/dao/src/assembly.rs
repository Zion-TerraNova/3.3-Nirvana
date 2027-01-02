//! The assembly decides about supported petitions by consent
//! (`docs/plans/ZION-DAO-PARLAMENT.md` §2).
//!
//! A member of the petition's chamber presents a wording. Seated members then
//! say they have no objection, or raise a reasoned one. After the deadline
//! the wording is decided when enough members responded and no objection
//! stands; otherwise it returns to the chamber, which may present it again.
//! Changing the wording starts the round anew — consent is given to a text,
//! not to an idea.
//!
//! A decision is a public record. Nothing here moves money, changes a
//! parameter or creates a proposal.

use chrono::{DateTime, Duration, Utc};
use rusqlite::{params, OptionalExtension};
use serde::Serialize;

use crate::community::{stamp, CommunityError, Person, Petition, Result, FIELDS};
use crate::db::DaoDb;
use crate::election::{sized, ElectionRules, DISMISS_VIEWS, GROUNDS, TEXT_CHARS};

/// Three neighbouring fields form a chamber.
pub const CHAMBER_FIELDS: usize = 3;
pub const WORDING_CHARS: std::ops::RangeInclusive<usize> = 20..=4_000;

pub(crate) const SCHEMA: &str = r#"
    CREATE TABLE IF NOT EXISTS dao_matters (
        id          INTEGER PRIMARY KEY AUTOINCREMENT,
        petition_id INTEGER NOT NULL,
        accepts     INTEGER NOT NULL,   -- 1 = do it, 0 = turn the petition down
        wording     TEXT NOT NULL,
        user_id     TEXT NOT NULL,      -- who presented it
        name        TEXT NOT NULL,
        round       INTEGER NOT NULL DEFAULT 1,
        status      TEXT NOT NULL DEFAULT 'open',  -- open|decided|objections|few
        hidden      INTEGER NOT NULL DEFAULT 0,
        opened_at   TEXT NOT NULL,
        closes_at   TEXT NOT NULL
    );
    -- One decision per petition, and one attempt at a time.
    CREATE UNIQUE INDEX IF NOT EXISTS idx_dao_matters_live
        ON dao_matters(petition_id) WHERE status IN ('open', 'decided');

    CREATE TABLE IF NOT EXISTS dao_matter_responses (
        id          INTEGER PRIMARY KEY AUTOINCREMENT,
        matter_id   INTEGER NOT NULL,
        round       INTEGER NOT NULL,
        user_id     TEXT NOT NULL,
        field       TEXT NOT NULL,
        name        TEXT NOT NULL,
        ground      TEXT,               -- NULL = no objection
        text        TEXT,
        hidden      INTEGER NOT NULL DEFAULT 0,
        UNIQUE (matter_id, round, user_id)
    );

    CREATE TABLE IF NOT EXISTS dao_matter_views (
        response_id INTEGER NOT NULL,
        user_id     TEXT NOT NULL,
        reasoned    INTEGER NOT NULL,
        PRIMARY KEY (response_id, user_id)
    );
"#;

#[derive(Debug, Clone, Serialize)]
pub struct Matter {
    pub id: u64,
    pub petition_id: u64,
    pub accepts: bool,
    /// `None` when the operator hid an unlawful text.
    pub wording: Option<String>,
    pub presenter: String,
    pub round: u32,
    pub status: String,
    pub opened_at: String,
    pub closes_at: String,
    pub title: String,
    pub field: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Response {
    pub id: u64,
    pub round: u32,
    pub field: String,
    pub name: String,
    pub ground: Option<String>,
    pub text: Option<String>,
    /// `consent`, `standing` or `set_aside`.
    pub state: String,
    pub reasoned: u32,
    pub unreasoned: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct MatterDetail {
    #[serde(flatten)]
    pub matter: Matter,
    pub petition: Option<Petition>,
    pub responses: Vec<Response>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MyMatter {
    pub seated: bool,
    pub presenter: bool,
    pub response: Option<u64>,
    pub views: Vec<(u64, bool)>,
}

struct Holder {
    field: String,
    name: String,
}

fn chamber(field: &str) -> Option<usize> {
    FIELDS
        .iter()
        .position(|id| *id == field)
        .map(|index| index / CHAMBER_FIELDS)
}

const MATTER_COLUMNS: &str = "m.id, m.petition_id, m.accepts, m.wording, m.name, m.round, m.status,
    m.hidden, m.opened_at, m.closes_at, p.title, p.field, p.status = 'hidden'";

fn matter_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Matter> {
    Ok(Matter {
        id: row.get::<_, i64>(0)? as u64,
        petition_id: row.get::<_, i64>(1)? as u64,
        accepts: row.get(2)?,
        wording: if row.get(7)? { None } else { row.get(3)? },
        presenter: row.get(4)?,
        round: row.get(5)?,
        status: row.get(6)?,
        opened_at: row.get(8)?,
        closes_at: row.get(9)?,
        title: if row.get(12)? {
            "—".into()
        } else {
            row.get(10)?
        },
        field: row.get(11)?,
    })
}

impl DaoDb {
    fn holder(&self, user_id: &str, now: DateTime<Utc>) -> Result<Option<Holder>> {
        Ok(self
            .conn
            .query_row(
                "SELECT field, name FROM dao_seats WHERE user_id = ?1 AND until > ?2",
                params![user_id, stamp(now)],
                |row| {
                    Ok(Holder {
                        field: row.get(0)?,
                        name: row.get(1)?,
                    })
                },
            )
            .optional()?)
    }

    /// The field whose seat this account holds.
    pub fn seat_field(&self, user_id: &str, now: DateTime<Utc>) -> Result<Option<String>> {
        Ok(self.holder(user_id, now)?.map(|holder| holder.field))
    }

    fn matter(&self, id: u64) -> Result<Matter> {
        self.conn
            .query_row(
                &format!(
                    "SELECT {MATTER_COLUMNS} FROM dao_matters m
                     JOIN dao_petitions p ON p.id = m.petition_id WHERE m.id = ?1"
                ),
                params![id as i64],
                matter_row,
            )
            .optional()?
            .ok_or(CommunityError::NotFound)
    }

    fn open_matter(&self, id: u64) -> Result<Matter> {
        let matter = self.matter(id)?;
        if matter.status != "open" {
            return Err(CommunityError::WrongPhase);
        }
        Ok(matter)
    }

    /// Bring a supported petition to the table. Belongs to the chamber of its
    /// field; when nobody of that chamber is seated, to any seated member.
    pub fn present_matter(
        &self,
        petition_id: u64,
        person: &Person,
        accepts: bool,
        wording: &str,
        rules: &ElectionRules,
        now: DateTime<Utc>,
    ) -> Result<u64> {
        let wording = sized(wording, true, &WORDING_CHARS)?;
        let tx = self.write_transaction()?;
        let holder = self
            .holder(&person.user_id, now)?
            .ok_or(CommunityError::NotSeated)?;
        let petition = self.petition(petition_id, now)?;
        let live = self.count(
            "SELECT COUNT(*) FROM dao_matters WHERE petition_id = ?1 AND status IN ('open', 'decided')",
            &[&(petition_id as i64)],
        )?;
        if petition.status != "supported" || live > 0 {
            return Err(CommunityError::NotWaiting);
        }
        let seated: Vec<String> = tx
            .prepare("SELECT field FROM dao_seats WHERE until > ?1")?
            .query_map(params![stamp(now)], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        if (seated.len() as u32) < rules.decision_quorum {
            return Err(CommunityError::TooFewSeats(rules.decision_quorum));
        }
        let home = chamber(&petition.field);
        if chamber(&holder.field) != home && seated.iter().any(|field| chamber(field) == home) {
            return Err(CommunityError::OtherChamber);
        }
        tx.execute(
            "INSERT INTO dao_matters (petition_id, accepts, wording, user_id, name, opened_at, closes_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                petition_id as i64,
                accepts,
                wording,
                person.user_id,
                holder.name,
                stamp(now),
                stamp(now + Duration::days(rules.decision_days.into()))
            ],
        )?;
        let id = tx.last_insert_rowid() as u64;
        self.record_response(id, 1, person, &holder, None)?;
        self.log_event(
            "matter",
            id,
            "matter_opened",
            Some(&person.address),
            serde_json::json!({ "petition": petition_id }),
        );
        tx.commit()?;
        Ok(id)
    }

    /// One response per member and round; a new one replaces the old one,
    /// together with what others thought of it.
    fn record_response(
        &self,
        id: u64,
        round: u32,
        person: &Person,
        holder: &Holder,
        objection: Option<(&str, &str)>,
    ) -> Result<()> {
        let key = params![id as i64, round, person.user_id];
        self.conn.execute(
            "DELETE FROM dao_matter_views WHERE response_id IN
             (SELECT id FROM dao_matter_responses WHERE matter_id = ?1 AND round = ?2 AND user_id = ?3)",
            key,
        )?;
        self.conn.execute(
            "DELETE FROM dao_matter_responses WHERE matter_id = ?1 AND round = ?2 AND user_id = ?3",
            key,
        )?;
        self.conn.execute(
            "INSERT INTO dao_matter_responses (matter_id, round, user_id, field, name, ground, text)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                id as i64,
                round,
                person.user_id,
                holder.field,
                holder.name,
                objection.map(|o| o.0),
                objection.map(|o| o.1)
            ],
        )?;
        Ok(())
    }

    /// The presenter changes the wording; everybody is asked again.
    pub fn amend_matter(
        &self,
        id: u64,
        person: &Person,
        accepts: bool,
        wording: &str,
        rules: &ElectionRules,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let wording = sized(wording, true, &WORDING_CHARS)?;
        let tx = self.write_transaction()?;
        let matter = self.open_matter(id)?;
        let holder = self
            .holder(&person.user_id, now)?
            .ok_or(CommunityError::NotSeated)?;
        let changed = tx.execute(
            "UPDATE dao_matters SET accepts = ?3, wording = ?4, round = round + 1, closes_at = ?5
             WHERE id = ?1 AND user_id = ?2",
            params![
                id as i64,
                person.user_id,
                accepts,
                wording,
                stamp(now + Duration::days(rules.decision_days.into()))
            ],
        )?;
        if changed == 0 {
            return Err(CommunityError::NotYours);
        }
        self.record_response(id, matter.round + 1, person, &holder, None)?;
        tx.commit()?;
        Ok(())
    }

    /// `None` = no objection; otherwise one of the four grounds and why.
    pub fn respond_to_matter(
        &self,
        id: u64,
        person: &Person,
        objection: Option<(&str, &str)>,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let text = match objection {
            Some((ground, text)) if GROUNDS.contains(&ground) => {
                Some((ground, sized(text, true, &TEXT_CHARS)?))
            }
            Some(_) => return Err(CommunityError::InvalidText),
            None => None,
        };
        let tx = self.write_transaction()?;
        let matter = self.open_matter(id)?;
        let holder = self
            .holder(&person.user_id, now)?
            .ok_or(CommunityError::NotSeated)?;
        self.record_response(
            id,
            matter.round,
            person,
            &holder,
            text.as_ref().map(|(ground, text)| (*ground, text.as_str())),
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Is an objection reasoned? For seated members other than its author and
    /// the presenter.
    pub fn view_matter_objection(
        &self,
        response: u64,
        person: &Person,
        reasoned: bool,
        now: DateTime<Utc>,
    ) -> Result<u64> {
        let tx = self.write_transaction()?;
        let (id, author, presenter): (i64, String, String) = tx
            .query_row(
                "SELECT m.id, r.user_id, m.user_id FROM dao_matter_responses r
                 JOIN dao_matters m ON m.id = r.matter_id AND m.round = r.round
                 WHERE r.id = ?1 AND r.ground IS NOT NULL",
                params![response as i64],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?
            .ok_or(CommunityError::NotFound)?;
        self.open_matter(id as u64)?;
        if self.holder(&person.user_id, now)?.is_none() {
            return Err(CommunityError::NotSeated);
        }
        if person.user_id == author || person.user_id == presenter {
            return Err(CommunityError::NotYours);
        }
        tx.execute(
            "INSERT INTO dao_matter_views (response_id, user_id, reasoned) VALUES (?1, ?2, ?3)
             ON CONFLICT(response_id, user_id) DO UPDATE SET reasoned = excluded.reasoned",
            params![response as i64, person.user_id, reasoned],
        )?;
        tx.commit()?;
        Ok(id as u64)
    }

    /// Operator hides the wording, or one response when `response` is given.
    pub fn hide_matter_text(&self, id: u64, response: Option<u64>) -> Result<()> {
        let changed = match response {
            Some(response) => self.conn.execute(
                "UPDATE dao_matter_responses SET hidden = 1 WHERE id = ?1 AND matter_id = ?2",
                params![response as i64, id as i64],
            )?,
            None => self.conn.execute(
                "UPDATE dao_matters SET hidden = 1 WHERE id = ?1",
                params![id as i64],
            )?,
        };
        if changed == 0 {
            return Err(CommunityError::NotFound);
        }
        self.log_event(
            "matter",
            id,
            "matter_text_hidden",
            None,
            serde_json::json!({}),
        );
        Ok(())
    }

    /// Close every matter whose deadline passed. Only people who still hold a
    /// seat count, both as responders and as objectors.
    pub(crate) fn advance_matters(&self, rules: &ElectionRules, now: DateTime<Utc>) -> Result<()> {
        let at = stamp(now);
        let due = "SELECT id FROM dao_matters WHERE status = 'open' AND closes_at <= ?1";
        if self.ids(due, &[&at])?.is_empty() {
            return Ok(());
        }
        let tx = self.write_transaction()?;
        for id in self.ids(due, &[&at])? {
            const SEATED: &str = "r.matter_id = ?1 AND r.round = m.round AND EXISTS
                (SELECT 1 FROM dao_seats s WHERE s.user_id = r.user_id AND s.until > ?2)";
            let from = "FROM dao_matter_responses r JOIN dao_matters m ON m.id = r.matter_id WHERE";
            let key: [&dyn rusqlite::ToSql; 2] = [&(id as i64), &at];
            let responded = self.count(&format!("SELECT COUNT(*) {from} {SEATED}"), &key)?;
            let standing = self.count(
                &format!(
                    "SELECT COUNT(*) {from} {SEATED} AND r.ground IS NOT NULL AND NOT (
                        (SELECT COUNT(*) FROM dao_matter_views v WHERE v.response_id = r.id AND v.reasoned = 0) >= {DISMISS_VIEWS}
                        AND NOT EXISTS (SELECT 1 FROM dao_matter_views v WHERE v.response_id = r.id AND v.reasoned = 1))"
                ),
                &key,
            )?;
            let status = if standing > 0 {
                "objections"
            } else if responded < rules.decision_quorum {
                "few"
            } else {
                "decided"
            };
            tx.execute(
                "UPDATE dao_matters SET status = ?2, closes_at = ?3 WHERE id = ?1",
                params![id as i64, status, at],
            )?;
            let event = if status == "decided" {
                "matter_decided"
            } else {
                "matter_returned"
            };
            self.log_event(
                "matter",
                id,
                event,
                None,
                serde_json::json!({ "status": status }),
            );
        }
        tx.commit()?;
        Ok(())
    }

    /// Newest first; `petition` narrows it to one petition.
    pub fn matters(&self, petition: Option<u64>, limit: u32) -> Result<Vec<Matter>> {
        Ok(self
            .conn
            .prepare(&format!(
                "SELECT {MATTER_COLUMNS} FROM dao_matters m JOIN dao_petitions p ON p.id = m.petition_id
                 WHERE ?1 IS NULL OR m.petition_id = ?1 ORDER BY m.status = 'open' DESC, m.id DESC LIMIT ?2"
            ))?
            .query_map(params![petition.map(|id| id as i64), limit], matter_row)?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn matter_detail(&self, id: u64, now: DateTime<Utc>) -> Result<MatterDetail> {
        let matter = self.matter(id)?;
        let responses = self
            .conn
            .prepare(
                "SELECT r.id, r.round, r.field, r.name, r.ground, r.text, r.hidden,
                    (SELECT COUNT(*) FROM dao_matter_views v WHERE v.response_id = r.id AND v.reasoned = 1),
                    (SELECT COUNT(*) FROM dao_matter_views v WHERE v.response_id = r.id AND v.reasoned = 0)
                 FROM dao_matter_responses r WHERE r.matter_id = ?1 ORDER BY r.round DESC, r.id",
            )?
            .query_map(params![id as i64], |row| {
                let ground: Option<String> = row.get(4)?;
                let (reasoned, unreasoned): (u32, u32) = (row.get(7)?, row.get(8)?);
                let state = if ground.is_none() {
                    "consent"
                } else if unreasoned >= DISMISS_VIEWS && reasoned == 0 {
                    "set_aside"
                } else {
                    "standing"
                };
                Ok(Response {
                    id: row.get::<_, i64>(0)? as u64,
                    round: row.get(1)?,
                    field: row.get(2)?,
                    name: row.get(3)?,
                    ground,
                    text: if row.get(6)? { None } else { row.get(5)? },
                    state: state.into(),
                    reasoned,
                    unreasoned,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(MatterDetail {
            petition: self.petition(matter.petition_id, now).ok(),
            matter,
            responses,
        })
    }

    pub fn my_matter(&self, id: u64, person: &Person, now: DateTime<Utc>) -> Result<MyMatter> {
        let key = params![id as i64, person.user_id];
        let presenter: bool = self
            .conn
            .query_row(
                "SELECT user_id = ?2 FROM dao_matters WHERE id = ?1",
                key,
                |row| row.get(0),
            )
            .optional()?
            .ok_or(CommunityError::NotFound)?;
        Ok(MyMatter {
            seated: self.holder(&person.user_id, now)?.is_some(),
            presenter,
            response: self
                .ids(
                    "SELECT r.id FROM dao_matter_responses r JOIN dao_matters m ON m.id = r.matter_id AND m.round = r.round
                     WHERE m.id = ?1 AND r.user_id = ?2",
                    &[&(id as i64), &person.user_id],
                )?
                .first()
                .copied(),
            views: self
                .conn
                .prepare(
                    "SELECT v.response_id, v.reasoned FROM dao_matter_views v
                     JOIN dao_matter_responses r ON r.id = v.response_id WHERE r.matter_id = ?1 AND v.user_id = ?2",
                )?
                .query_map(key, |row| Ok((row.get::<_, i64>(0)? as u64, row.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "We will write the guide and publish it within a month.";

    fn person(n: usize) -> Person {
        Person {
            user_id: format!("user-{n}"),
            address: format!("zpq1addressofpersonnumber{n}"),
        }
    }

    struct Table {
        db: DaoDb,
        rules: ElectionRules,
        now: DateTime<Utc>,
        petition: u64,
    }

    impl Table {
        /// People 0..n sit in the first n fields; an "aid" petition waits.
        fn new(n: usize) -> Self {
            let (db, now) = (DaoDb::in_memory().unwrap(), Utc::now());
            for (i, field) in FIELDS.iter().enumerate().take(n) {
                db.save_citizen(&person(i), Some(field), now).unwrap();
                db.conn
                    .execute(
                        "INSERT INTO dao_seats VALUES (?1, ?2, ?3, ?4, 1, ?5, ?6)",
                        params![
                            field,
                            person(i).user_id,
                            person(i).address,
                            format!("Name {i}"),
                            stamp(now),
                            stamp(now + Duration::days(180))
                        ],
                    )
                    .unwrap();
            }
            db.save_citizen(&person(90), None, now).unwrap();
            db.save_citizen(&person(91), None, now).unwrap();
            let petition = db
                .create_petition(&person(90), "aid", "A guide", TEXT, 30, 3, now)
                .unwrap();
            db.add_support(petition, &person(91), 2, now).unwrap();
            Self {
                db,
                rules: ElectionRules::default(),
                now,
                petition,
            }
        }

        fn present(&self, n: usize) -> Result<u64> {
            self.db
                .present_matter(self.petition, &person(n), true, TEXT, &self.rules, self.now)
        }

        fn respond(&self, id: u64, n: usize, objection: bool) {
            let objection = objection.then_some(("safety", TEXT));
            self.db
                .respond_to_matter(id, &person(n), objection, self.now)
                .unwrap();
        }

        fn close(&mut self, id: u64) -> String {
            self.now += Duration::days(3);
            self.db.advance_assembly(&self.rules, self.now).unwrap();
            self.db.matter(id).unwrap().status
        }
    }

    fn code<T: std::fmt::Debug>(result: Result<T>) -> &'static str {
        result.unwrap_err().code()
    }

    #[test]
    fn seven_responses_without_objection_decide_and_only_once() {
        let mut t = Table::new(8);
        let id = t.present(1).unwrap();
        assert_eq!(code(t.present(0)), "not_waiting");
        // The presenter is the first of the seven.
        for n in 2..8 {
            t.respond(id, n, false);
        }
        assert_eq!(
            code(t.db.respond_to_matter(id, &person(90), None, t.now)),
            "not_seated"
        );
        let state = |t: &Table| t.db.petition(t.petition, t.now).unwrap().matter;
        assert_eq!(state(&t).as_deref(), Some("open"));
        assert_eq!(t.close(id), "decided");
        assert_eq!(state(&t).as_deref(), Some("accepted"));
        assert_eq!(
            code(t.db.respond_to_matter(id, &person(2), None, t.now)),
            "wrong_phase"
        );
        assert_eq!(code(t.present(0)), "not_waiting");
    }

    #[test]
    fn six_are_not_enough_and_the_petition_waits_again() {
        let mut t = Table::new(7);
        let id = t.present(0).unwrap();
        for n in 1..6 {
            t.respond(id, n, false);
        }
        assert_eq!(t.close(id), "few");
        let again = t.present(0).unwrap();
        for n in 1..7 {
            t.respond(again, n, false);
        }
        // Somebody who lost the seat meanwhile no longer counts.
        t.db.resign_seat(&person(6), t.now).unwrap();
        assert_eq!(t.close(again), "few");
        assert_eq!(code(t.present(0)), "too_few_seats");
    }

    #[test]
    fn one_defended_objection_returns_the_matter_whatever_the_majority() {
        for (defended, expected) in [(true, "objections"), (false, "decided")] {
            let mut t = Table::new(12);
            let id = t.present(0).unwrap();
            for n in 1..11 {
                t.respond(id, n, false);
            }
            t.respond(id, 11, true);
            let objection =
                t.db.my_matter(id, &person(11), t.now)
                    .unwrap()
                    .response
                    .unwrap();
            for n in 1..5 {
                t.db.view_matter_objection(objection, &person(n), false, t.now)
                    .unwrap();
            }
            if defended {
                t.db.view_matter_objection(objection, &person(5), true, t.now)
                    .unwrap();
            }
            for n in [0, 11] {
                assert_eq!(
                    code(t.db.view_matter_objection(objection, &person(n), false, t.now)),
                    "not_yours"
                );
            }
            assert_eq!(
                code(t.db.view_matter_objection(objection, &person(90), true, t.now)),
                "not_seated"
            );
            assert_eq!(t.close(id), expected);
        }
    }

    #[test]
    fn a_new_wording_asks_everybody_again() {
        let mut t = Table::new(7);
        let id = t.present(0).unwrap();
        for n in 1..6 {
            t.respond(id, n, false);
        }
        t.respond(id, 6, true);
        t.now += Duration::days(2);
        assert_eq!(
            code(t.db.amend_matter(id, &person(1), true, TEXT, &t.rules, t.now)),
            "not_yours"
        );
        t.db.amend_matter(
            id,
            &person(0),
            false,
            "We cannot do this now, let us return to it in spring.",
            &t.rules,
            t.now,
        )
        .unwrap();
        // Old responses stay on record but do not count.
        let detail = t.db.matter_detail(id, t.now).unwrap();
        assert_eq!((detail.matter.round, detail.responses.len()), (2, 8));
        assert!(!detail.matter.accepts);
        t.now += Duration::days(2);
        t.db.advance_assembly(&t.rules, t.now).unwrap();
        assert_eq!(t.db.matter(id).unwrap().status, "open");
        // An objection can be taken back by consenting.
        t.respond(id, 6, true);
        for n in 1..7 {
            t.respond(id, n, false);
        }
        assert_eq!(t.close(id), "decided");
    }

    #[test]
    fn the_matter_belongs_to_its_chamber_unless_that_is_empty() {
        let t = Table::new(7);
        assert_eq!(code(t.present(3)), "other_chamber");
        assert_eq!(code(t.present(90)), "not_seated");
        t.present(2).unwrap();
        // Chamber "repair" has no one seated, so anybody may present.
        let other =
            t.db.create_petition(&person(90), "peace", "Disputes", TEXT, 30, 3, t.now)
                .unwrap();
        let present = |t: &Table| {
            t.db.present_matter(other, &person(0), true, TEXT, &t.rules, t.now)
        };
        assert_eq!(code(present(&t)), "not_waiting");
        t.db.add_support(other, &person(91), 2, t.now).unwrap();
        present(&t).unwrap();
        assert_eq!(t.db.matters(Some(other), 10).unwrap().len(), 1);
        assert_eq!(t.db.matters(None, 10).unwrap().len(), 2);
    }

    #[test]
    fn hidden_texts_and_accounts_are_not_public() {
        let t = Table::new(7);
        let id = t.present(0).unwrap();
        t.respond(id, 1, true);
        let response =
            t.db.my_matter(id, &person(1), t.now)
                .unwrap()
                .response
                .unwrap();
        t.db.hide_matter_text(id, None).unwrap();
        t.db.hide_matter_text(id, Some(response)).unwrap();
        assert_eq!(
            code(t.db.hide_matter_text(id + 1, Some(response))),
            "not_found"
        );
        t.db.hide_petition(t.petition, t.now).unwrap();
        let public = serde_json::to_string(&t.db.matter_detail(id, t.now).unwrap()).unwrap();
        for secret in ["user-", "guide"] {
            assert!(!public.contains(secret), "{public}");
        }
    }
}
