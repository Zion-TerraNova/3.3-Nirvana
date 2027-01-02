//! HTTP side of the assembly elections (rules in `crate::election`).
//!
//! | Method | Path | Who |
//! |---|---|---|
//! | GET  | /api/dao/assembly                    | anyone: seats, members, elections |
//! | POST | /api/dao/assembly/resign             | seat holder |
//! | GET  | /api/dao/elections/:id               | anyone |
//! | GET  | /api/dao/elections/:id/mine          | signed-in: own part |
//! | POST | /api/dao/elections                   | citizen with a field |
//! | POST | /api/dao/elections/:id/stand         | citizen of the field |
//! | POST | /api/dao/elections/:id/step-down     | nominee |
//! | POST | /api/dao/elections/:id/invite        | citizen of the field |
//! | POST | /api/dao/elections/:id/voice         | citizen of the field |
//! | POST | /api/dao/elections/:id/object        | citizen of the field |
//! | POST | /api/dao/elections/:id/hide          | operator key |
//! | POST | /api/dao/objections/:id/withdraw     | its author |
//! | POST | /api/dao/objections/:id/answer       | the proposed person |
//! | POST | /api/dao/objections/:id/view         | the rest of the circle |
//! | POST | /api/dao/recalls                     | citizen of a seated field |
//! | POST | /api/dao/recalls/:id/support         | citizen of the field |
//! | POST | /api/dao/recalls/:id/unsupport       | citizen of the field |
//! | POST | /api/dao/recalls/:id/answer          | seat holder |
//! | POST | /api/dao/recalls/:id/hide            | operator key |

use std::sync::{Arc, Mutex};

use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::Json,
    routing::{get, post},
    Router,
};
use chrono::Utc;
use serde::Deserialize;
use serde_json::json;

use super::community::{citizen, person, refuse, store, with, Answer, Refusal};
use super::{check_auth, ok, AppState};
use crate::db::DaoDb;
use crate::election::{ElectionRules, DISMISS_VIEWS, MAX_INVITES, NAME_CHARS, TEXT_CHARS};

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/dao/assembly", get(assembly))
        .route("/api/dao/assembly/resign", post(resign))
        .route("/api/dao/elections", post(open))
        .route("/api/dao/elections/:id", get(detail))
        .route("/api/dao/elections/:id/mine", get(mine))
        .route("/api/dao/elections/:id/stand", post(stand))
        .route("/api/dao/elections/:id/step-down", post(step_down))
        .route("/api/dao/elections/:id/invite", post(invite))
        .route("/api/dao/elections/:id/voice", post(voice))
        .route("/api/dao/elections/:id/object", post(object))
        .route("/api/dao/elections/:id/hide", post(hide))
        .route("/api/dao/objections/:id/withdraw", post(withdraw))
        .route("/api/dao/objections/:id/answer", post(answer))
        .route("/api/dao/objections/:id/view", post(view))
        .route("/api/dao/recalls", post(open_recall))
        .route("/api/dao/recalls/:id/support", post(support_recall))
        .route("/api/dao/recalls/:id/unsupport", post(unsupport_recall))
        .route("/api/dao/recalls/:id/answer", post(answer_recall))
        .route("/api/dao/recalls/:id/hide", post(hide_recall))
}

/// The store with every due deadline already applied.
pub(super) async fn current(
    state: &AppState,
) -> Result<(Arc<Mutex<DaoDb>>, ElectionRules), Refusal> {
    let store = store(state).await?;
    let rules = state.runtime.lock().await.config().elections.clone();
    with(&store, |db| db.advance_assembly(&rules, Utc::now()))?;
    Ok((store, rules))
}

fn done(store: &Mutex<DaoDb>, id: u64) -> Answer {
    Ok(ok(
        json!({ "election": with(store, |db| db.election(id))? }),
    ))
}

async fn assembly(State(state): State<AppState>) -> Answer {
    let (store, rules) = current(&state).await?;
    let fields = with(&store, |db| db.assembly(&rules, Utc::now()))?;
    Ok(ok(json!({
        "fields": fields,
        "rules": {
            "nomination_days": rules.nomination_days,
            "review_days": rules.review_days,
            "objection_days": rules.objection_days,
            "term_days": rules.term_days,
            "min_members": rules.min_members.max(2),
            "recall_days": rules.recall_days,
            "decision_quorum": rules.decision_quorum,
            "decision_days": rules.decision_days,
            "dismiss_views": DISMISS_VIEWS,
            "max_invites": MAX_INVITES,
            "name_chars": [NAME_CHARS.start(), NAME_CHARS.end()],
            "text_chars": [TEXT_CHARS.start(), TEXT_CHARS.end()],
        },
    })))
}

async fn resign(State(state): State<AppState>, headers: HeaderMap) -> Answer {
    let (store, _) = current(&state).await?;
    let person = person(&state, &headers).await?;
    with(&store, |db| db.resign_seat(&person, Utc::now()))?;
    Ok(ok(json!({ "resigned": true })))
}

async fn open(State(state): State<AppState>, headers: HeaderMap) -> Answer {
    let (store, rules) = current(&state).await?;
    let citizen = citizen(&state, &store, &headers).await?;
    let id = with(&store, |db| db.open_election(&citizen, &rules, Utc::now()))?;
    Ok(ok(json!({ "election_id": id })))
}

async fn detail(State(state): State<AppState>, Path(id): Path<u64>) -> Answer {
    let (store, _) = current(&state).await?;
    done(&store, id)
}

async fn mine(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<u64>) -> Answer {
    let (store, _) = current(&state).await?;
    let person = person(&state, &headers).await?;
    Ok(ok(json!(with(&store, |db| db.my_part(id, &person))?)))
}

#[derive(Deserialize)]
struct Introduction {
    name: String,
    statement: String,
}

async fn stand(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Json(body): Json<Introduction>,
) -> Answer {
    let (store, _) = current(&state).await?;
    let citizen = citizen(&state, &store, &headers).await?;
    with(&store, |db| {
        db.stand(id, &citizen, &body.name, &body.statement)
    })?;
    done(&store, id)
}

async fn step_down(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> Answer {
    let (store, rules) = current(&state).await?;
    let citizen = citizen(&state, &store, &headers).await?;
    with(&store, |db| {
        db.step_down(id, &citizen)?;
        db.advance_elections(&rules, Utc::now())
    })?;
    done(&store, id)
}

#[derive(Deserialize)]
struct Invitation {
    address: String,
}

async fn invite(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Json(body): Json<Invitation>,
) -> Answer {
    let (store, _) = current(&state).await?;
    let citizen = citizen(&state, &store, &headers).await?;
    with(&store, |db| db.invite(id, &citizen, &body.address))?;
    Ok(ok(json!({ "invited": true })))
}

#[derive(Deserialize)]
struct Choice {
    nominee: u64,
    reason: String,
}

async fn voice(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Json(body): Json<Choice>,
) -> Answer {
    let (store, _) = current(&state).await?;
    let citizen = citizen(&state, &store, &headers).await?;
    with(&store, |db| {
        db.voice(id, &citizen, body.nominee, &body.reason, Utc::now())
    })?;
    done(&store, id)
}

#[derive(Deserialize)]
struct NewObjection {
    ground: String,
    text: String,
}

async fn object(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Json(body): Json<NewObjection>,
) -> Answer {
    let (store, _) = current(&state).await?;
    let citizen = citizen(&state, &store, &headers).await?;
    with(&store, |db| {
        db.object(id, &citizen, &body.ground, &body.text, Utc::now())
    })?;
    done(&store, id)
}

async fn withdraw(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> Answer {
    let (store, _) = current(&state).await?;
    let citizen = citizen(&state, &store, &headers).await?;
    let election = with(&store, |db| db.withdraw_objection(id, &citizen))?;
    done(&store, election)
}

#[derive(Deserialize)]
struct Reply {
    answer: String,
    #[serde(default)]
    short_term: bool,
}

async fn answer(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Json(body): Json<Reply>,
) -> Answer {
    let (store, _) = current(&state).await?;
    let citizen = citizen(&state, &store, &headers).await?;
    let election = with(&store, |db| {
        db.answer_objection(id, &citizen, &body.answer, body.short_term)
    })?;
    done(&store, election)
}

#[derive(Deserialize)]
struct View {
    reasoned: bool,
}

async fn view(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Json(body): Json<View>,
) -> Answer {
    let (store, _) = current(&state).await?;
    let citizen = citizen(&state, &store, &headers).await?;
    let election = with(&store, |db| db.view_objection(id, &citizen, body.reasoned))?;
    done(&store, election)
}

#[derive(Deserialize)]
struct HiddenText {
    kind: String,
    item: u64,
}

async fn hide(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Json(body): Json<HiddenText>,
) -> Answer {
    check_auth(&state, &headers).map_err(|_| {
        refuse(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "operator key required",
        )
    })?;
    let (store, _) = current(&state).await?;
    with(&store, |db| {
        db.hide_election_text(id, &body.kind, body.item)
    })?;
    Ok(ok(json!({ "hidden": true })))
}

#[derive(Deserialize)]
struct Reason {
    reason: String,
}

async fn open_recall(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Reason>,
) -> Answer {
    let (store, rules) = current(&state).await?;
    let citizen = citizen(&state, &store, &headers).await?;
    let id = with(&store, |db| {
        db.open_recall(&citizen, &body.reason, &rules, Utc::now())
    })?;
    Ok(ok(json!({ "recall_id": id })))
}

async fn set_recall_support(state: AppState, headers: HeaderMap, id: u64, support: bool) -> Answer {
    let (store, rules) = current(&state).await?;
    let citizen = citizen(&state, &store, &headers).await?;
    let election = with(&store, |db| {
        db.support_recall(id, &citizen, support, &rules, Utc::now())
    })?;
    Ok(ok(json!({ "election_id": election })))
}

async fn support_recall(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> Answer {
    set_recall_support(state, headers, id, true).await
}

async fn unsupport_recall(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> Answer {
    set_recall_support(state, headers, id, false).await
}

#[derive(Deserialize)]
struct RecallAnswer {
    answer: String,
}

async fn answer_recall(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Json(body): Json<RecallAnswer>,
) -> Answer {
    let (store, _) = current(&state).await?;
    let citizen = citizen(&state, &store, &headers).await?;
    with(&store, |db| db.answer_recall(id, &citizen, &body.answer))?;
    Ok(ok(json!({ "answered": true })))
}

async fn hide_recall(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> Answer {
    check_auth(&state, &headers).map_err(|_| {
        refuse(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "operator key required",
        )
    })?;
    let (store, _) = current(&state).await?;
    with(&store, |db| db.hide_recall(id))?;
    Ok(ok(json!({ "hidden": true })))
}
