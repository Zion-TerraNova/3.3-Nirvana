//! HTTP side of the assembly's decisions (rules in `crate::assembly`).
//!
//! | Method | Path | Who |
//! |---|---|---|
//! | GET  | /api/dao/matters[?petition=&limit=] | anyone |
//! | GET  | /api/dao/matters/:id                | anyone |
//! | GET  | /api/dao/matters/:id/mine           | signed-in: own part |
//! | POST | /api/dao/petitions/:id/present      | seated member of the chamber |
//! | POST | /api/dao/matters/:id/amend          | who presented it |
//! | POST | /api/dao/matters/:id/respond        | seated member |
//! | POST | /api/dao/responses/:id/view         | seated member |
//! | POST | /api/dao/matters/:id/hide           | operator key |

use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::Json,
    routing::{get, post},
    Router,
};
use chrono::Utc;
use serde::Deserialize;
use serde_json::json;

use super::community::{citizen, person, refuse, with, Answer};
use super::election::current;
use super::{check_auth, ok, AppState};

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/dao/matters", get(list))
        .route("/api/dao/matters/:id", get(detail))
        .route("/api/dao/matters/:id/mine", get(mine))
        .route("/api/dao/petitions/:id/present", post(present))
        .route("/api/dao/matters/:id/amend", post(amend))
        .route("/api/dao/matters/:id/respond", post(respond))
        .route("/api/dao/responses/:id/view", post(view))
        .route("/api/dao/matters/:id/hide", post(hide))
}

#[derive(Deserialize)]
struct ListQuery {
    petition: Option<u64>,
    limit: Option<u32>,
}

async fn list(State(state): State<AppState>, Query(query): Query<ListQuery>) -> Answer {
    let (store, _) = current(&state).await?;
    let matters = with(&store, |db| {
        db.matters(query.petition, query.limit.unwrap_or(20).clamp(1, 100))
    })?;
    Ok(ok(json!({ "matters": matters })))
}

async fn detail(State(state): State<AppState>, Path(id): Path<u64>) -> Answer {
    let (store, _) = current(&state).await?;
    Ok(ok(
        json!({ "matter": with(&store, |db| db.matter_detail(id, Utc::now()))? }),
    ))
}

async fn mine(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<u64>) -> Answer {
    let (store, _) = current(&state).await?;
    let person = person(&state, &headers).await?;
    Ok(ok(json!(with(&store, |db| db.my_matter(
        id,
        &person,
        Utc::now()
    ))?)))
}

#[derive(Deserialize)]
struct Wording {
    accepts: bool,
    wording: String,
}

async fn present(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Json(body): Json<Wording>,
) -> Answer {
    let (store, rules) = current(&state).await?;
    let citizen = citizen(&state, &store, &headers).await?;
    let matter = with(&store, |db| {
        db.present_matter(
            id,
            &citizen,
            body.accepts,
            &body.wording,
            &rules,
            Utc::now(),
        )
    })?;
    Ok(ok(json!({ "matter_id": matter })))
}

async fn amend(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Json(body): Json<Wording>,
) -> Answer {
    let (store, rules) = current(&state).await?;
    let citizen = citizen(&state, &store, &headers).await?;
    with(&store, |db| {
        db.amend_matter(
            id,
            &citizen,
            body.accepts,
            &body.wording,
            &rules,
            Utc::now(),
        )
    })?;
    detail(State(state), Path(id)).await
}

/// No ground means "I have no objection".
#[derive(Deserialize)]
struct NewResponse {
    ground: Option<String>,
    text: Option<String>,
}

async fn respond(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Json(body): Json<NewResponse>,
) -> Answer {
    let (store, _) = current(&state).await?;
    let citizen = citizen(&state, &store, &headers).await?;
    let objection = body
        .ground
        .as_deref()
        .map(|ground| (ground, body.text.as_deref().unwrap_or_default()));
    with(&store, |db| {
        db.respond_to_matter(id, &citizen, objection, Utc::now())
    })?;
    detail(State(state), Path(id)).await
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
    let matter = with(&store, |db| {
        db.view_matter_objection(id, &citizen, body.reasoned, Utc::now())
    })?;
    detail(State(state), Path(matter)).await
}

#[derive(Deserialize)]
struct HiddenText {
    response: Option<u64>,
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
    with(&store, |db| db.hide_matter_text(id, body.response))?;
    Ok(ok(json!({ "hidden": true })))
}
