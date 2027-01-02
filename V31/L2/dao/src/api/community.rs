//! HTTP side of citizens and petitions. Identity comes from the login session
//! and balances from the chain; the request body never says who is calling.
//!
//! | Method | Path | Who |
//! |---|---|---|
//! | GET  | /api/dao/citizens                | anyone: counts and rules, no names |
//! | POST | /api/dao/citizens                | signed-in, no balance needed |
//! | POST | /api/dao/citizens/leave          | citizen |
//! | GET  | /api/dao/petitions[/:id]         | anyone |
//! | POST | /api/dao/petitions               | citizen holding the minimum |
//! | POST | /api/dao/petitions/:id/support   | citizen |
//! | POST | /api/dao/petitions/:id/unsupport | citizen |
//! | POST | /api/dao/petitions/:id/withdraw  | author |
//! | POST | /api/dao/petitions/:id/hide      | operator key |
//!
//! Refusals carry a stable `error` code and an English `message`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::Json,
    routing::{get, post},
    Router,
};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{json, Value};

use super::{audit, check_auth, l1_balance_at_height, l1_chain_height, ok, resolve_caller};
use super::{client_ip, AppState, CallerAuth};
use crate::community::{CommunityError, Person, BODY_CHARS, FIELDS, FIELD_MEMBERS, TITLE_CHARS};
use crate::db::DaoDb;

pub(super) type Refusal = (StatusCode, Json<Value>);
pub(super) type Answer = Result<Json<Value>, Refusal>;

/// The web proxy gives up after 10 s, so the chain has to answer sooner.
const CHAIN_TIMEOUT: Duration = Duration::from_secs(6);

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/dao/citizens", get(citizens).post(sign_up))
        .route("/api/dao/citizens/leave", post(leave))
        .route("/api/dao/petitions", get(list).post(create))
        .route("/api/dao/petitions/:id", get(detail))
        .route("/api/dao/petitions/:id/support", post(support))
        .route("/api/dao/petitions/:id/unsupport", post(unsupport))
        .route("/api/dao/petitions/:id/withdraw", post(withdraw))
        .route("/api/dao/petitions/:id/hide", post(hide))
}

pub(super) fn refuse(status: StatusCode, code: &str, message: &str) -> Refusal {
    (
        status,
        Json(json!({ "success": false, "error": code, "message": message })),
    )
}

impl From<CommunityError> for Refusal {
    fn from(error: CommunityError) -> Self {
        let status = match &error {
            CommunityError::NotFound => StatusCode::NOT_FOUND,
            CommunityError::NotCitizen
            | CommunityError::NotAuthor
            | CommunityError::NotMember
            | CommunityError::NotSeated
            | CommunityError::OtherChamber
            | CommunityError::NotYours => StatusCode::FORBIDDEN,
            CommunityError::UnknownField | CommunityError::InvalidText => StatusCode::BAD_REQUEST,
            CommunityError::Database(cause) => {
                tracing::error!("community store: {cause}");
                return refuse(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal",
                    "internal error",
                );
            }
            _ => StatusCode::CONFLICT,
        };
        refuse(status, error.code(), &error.to_string())
    }
}

struct Rules {
    petition_min_balance: u64,
    needed: u32,
    days: u32,
    max_open: u32,
    rpc_url: String,
}

async fn rules(state: &AppState) -> Rules {
    let runtime = state.runtime.lock().await;
    let config = runtime.config();
    Rules {
        petition_min_balance: config.petition_min_balance,
        // One person alone is never a petition.
        needed: config.petition_support_needed.max(2),
        days: config.petition_days.clamp(1, 365),
        max_open: config.max_open_petitions,
        rpc_url: config.l1_rpc_url.clone(),
    }
}

pub(super) async fn store(state: &AppState) -> Result<Arc<Mutex<DaoDb>>, Refusal> {
    state.runtime.lock().await.db().ok_or_else(|| {
        refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "internal",
            "database not configured",
        )
    })
}

/// Run one short database step. The guard never crosses an await.
pub(super) fn with<T>(
    store: &Mutex<DaoDb>,
    step: impl FnOnce(&DaoDb) -> Result<T, CommunityError>,
) -> Result<T, Refusal> {
    let db = store.lock().map_err(|_| {
        refuse(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "internal error",
        )
    })?;
    step(&db).map_err(Refusal::from)
}

/// The signed-in person. An operator key is not a person.
pub(super) async fn person(state: &AppState, headers: &HeaderMap) -> Result<Person, Refusal> {
    let sign_in = || refuse(StatusCode::UNAUTHORIZED, "unauthorized", "sign in first");
    let Some(CallerAuth::Zis(user)) = resolve_caller(state, headers).await else {
        return Err(sign_in());
    };
    if user.id.trim().is_empty() {
        return Err(sign_in());
    }
    let address = user.zion_address().ok_or_else(|| {
        refuse(
            StatusCode::FORBIDDEN,
            "no_address",
            "link a ZION address to your account first",
        )
    })?;
    if state
        .runtime
        .lock()
        .await
        .config()
        .is_excluded_voter(address)
    {
        return Err(refuse(
            StatusCode::FORBIDDEN,
            "excluded_wallet",
            "this address holds project funds and takes no part in decisions",
        ));
    }
    Ok(Person {
        address: address.to_string(),
        user_id: user.id,
    })
}

/// Submitting a petition needs a little ZION, as a brake on spam.
async fn check_balance(rules: &Rules, person: &Person) -> Result<(), Refusal> {
    let check = async {
        let height = l1_chain_height(&rules.rpc_url).await?;
        l1_balance_at_height(&rules.rpc_url, &person.address, height).await
    };
    match tokio::time::timeout(CHAIN_TIMEOUT, check).await {
        Ok(Ok(balance)) if balance >= rules.petition_min_balance => Ok(()),
        Ok(Ok(_)) => Err(refuse(
            StatusCode::FORBIDDEN,
            "low_balance",
            "the address holds less than a petition needs",
        )),
        other => {
            tracing::warn!("balance check failed: {other:?}");
            Err(refuse(
                StatusCode::SERVICE_UNAVAILABLE,
                "chain_unavailable",
                "the balance could not be checked, try again",
            ))
        }
    }
}

/// The signed-in citizen. Keeps the stored address current.
pub(super) async fn citizen(
    state: &AppState,
    store: &Mutex<DaoDb>,
    headers: &HeaderMap,
) -> Result<Person, Refusal> {
    let person = person(state, headers).await?;
    with(store, |db| {
        let citizen = db
            .citizen(&person.user_id)?
            .ok_or(CommunityError::NotCitizen)?;
        if citizen.address != person.address {
            db.save_citizen(&person, citizen.field.as_deref(), Utc::now())?;
        }
        Ok(())
    })?;
    Ok(person)
}

async fn citizens(State(state): State<AppState>) -> Answer {
    let (rules, store) = (rules(&state).await, store(&state).await?);
    let (total, fields) = with(&store, |db| db.citizen_counts())?;
    Ok(ok(json!({
        "total": total,
        "fields": FIELDS.iter().map(|id| json!({
            "id": id, "members": fields.get(*id).copied().unwrap_or(0),
        })).collect::<Vec<_>>(),
        "rules": {
            "petition_min_balance": rules.petition_min_balance,
            "field_members": FIELD_MEMBERS,
            "support_needed": rules.needed,
            "petition_days": rules.days,
            "max_open_petitions": rules.max_open,
            "title_chars": [TITLE_CHARS.start(), TITLE_CHARS.end()],
            "body_chars": [BODY_CHARS.start(), BODY_CHARS.end()],
        },
    })))
}

#[derive(Deserialize)]
struct SignUp {
    field: Option<String>,
}

async fn sign_up(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<SignUp>,
) -> Answer {
    let store = store(&state).await?;
    let person = person(&state, &headers).await?;
    // Signing up costs nothing, so one place cannot create people by the
    // dozen. Changing the field is not a sign-up.
    if let Some(client) = client_ip(&headers) {
        let known = with(&store, |db| db.citizen(&person.user_id))?.is_some();
        if !known && !state.signup_limiter.check(&client).await {
            return Err(refuse(
                StatusCode::TOO_MANY_REQUESTS,
                "signup_limit",
                "too many new citizens from this network today",
            ));
        }
    }
    let citizen = with(&store, |db| {
        db.save_citizen(&person, body.field.as_deref(), Utc::now())
    })?;
    Ok(ok(json!({ "citizen": citizen })))
}

async fn leave(State(state): State<AppState>, headers: HeaderMap) -> Answer {
    let store = store(&state).await?;
    let person = person(&state, &headers).await?;
    with(&store, |db| db.remove_citizen(&person.user_id, Utc::now()))?;
    Ok(ok(json!({ "citizen": null })))
}

#[derive(Deserialize)]
struct ListQuery {
    status: Option<String>,
    field: Option<String>,
    limit: Option<u32>,
    offset: Option<u32>,
}

async fn list(State(state): State<AppState>, Query(query): Query<ListQuery>) -> Answer {
    let (rules, store) = (rules(&state).await, store(&state).await?);
    let (limit, offset) = (
        query.limit.unwrap_or(20).clamp(1, 100),
        query.offset.unwrap_or(0),
    );
    let (total, petitions) = with(&store, |db| {
        db.petitions(
            query.status.as_deref(),
            query.field.as_deref(),
            limit,
            offset,
            Utc::now(),
        )
    })?;
    Ok(ok(json!({
        "total": total, "limit": limit, "offset": offset,
        "support_needed": rules.needed, "petitions": petitions,
    })))
}

async fn detail(State(state): State<AppState>, Path(id): Path<u64>) -> Answer {
    let (rules, store) = (rules(&state).await, store(&state).await?);
    let petition = with(&store, |db| db.petition(id, Utc::now()))?;
    Ok(ok(
        json!({ "support_needed": rules.needed, "petition": petition }),
    ))
}

#[derive(Deserialize)]
struct NewPetition {
    field: String,
    title: String,
    body: String,
}

async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<NewPetition>,
) -> Answer {
    let (rules, store) = (rules(&state).await, store(&state).await?);
    let author = citizen(&state, &store, &headers).await?;
    check_balance(&rules, &author).await?;
    let id = with(&store, |db| {
        let id = db.create_petition(
            &author,
            &body.field,
            &body.title,
            &body.body,
            rules.days,
            rules.max_open,
            Utc::now(),
        )?;
        // No title here: the log cannot be edited, a hidden petition can.
        audit(
            db,
            &format!("petition:{id}"),
            "petition_created",
            Some(&author.address),
            json!({ "field": body.field }),
        );
        Ok(id)
    })?;
    Ok(ok(json!({ "petition_id": id })))
}

async fn support(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<u64>) -> Answer {
    let (rules, store) = (rules(&state).await, store(&state).await?);
    let citizen = citizen(&state, &store, &headers).await?;
    let petition = with(&store, |db| {
        let petition = db.add_support(id, &citizen, rules.needed, Utc::now())?;
        if petition.status == "supported" {
            audit(
                db,
                &format!("petition:{id}"),
                "petition_supported",
                None,
                json!({ "supporters": petition.supporters }),
            );
        }
        Ok(petition)
    })?;
    Ok(ok(json!({ "petition": petition })))
}

async fn unsupport(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> Answer {
    let store = store(&state).await?;
    let person = person(&state, &headers).await?;
    let petition = with(&store, |db| {
        db.remove_support(id, &person.user_id, Utc::now())
    })?;
    Ok(ok(json!({ "petition": petition })))
}

async fn withdraw(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> Answer {
    let store = store(&state).await?;
    let person = person(&state, &headers).await?;
    let petition = with(&store, |db| {
        let petition = db.withdraw_petition(id, &person.user_id, Utc::now())?;
        audit(
            db,
            &format!("petition:{id}"),
            "petition_withdrawn",
            Some(&person.address),
            json!({}),
        );
        Ok(petition)
    })?;
    Ok(ok(json!({ "petition": petition })))
}

async fn hide(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<u64>) -> Answer {
    check_auth(&state, &headers).map_err(|_| {
        refuse(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "operator key required",
        )
    })?;
    let store = store(&state).await?;
    with(&store, |db| {
        db.hide_petition(id, Utc::now())?;
        audit(
            db,
            &format!("petition:{id}"),
            "petition_hidden",
            None,
            json!({}),
        );
        Ok(())
    })?;
    Ok(ok(json!({ "petition_id": id, "hidden": true })))
}

/// Citizen part of `/me`: membership, supported petitions, invitations.
pub(super) async fn profile(state: &AppState, person: &Person) -> Value {
    let petition_min_balance = rules(state).await.petition_min_balance;
    let Ok(store) = store(state).await else {
        return json!({});
    };
    with(&store, |db| {
        Ok(json!({
            "citizen": db.citizen(&person.user_id)?,
            "supported_petitions": db.supported_petitions(&person.user_id)?,
            "invitations": db.invitations(person)?,
            "seat": db.seat_field(&person.user_id, Utc::now())?,
            "supported_recalls": db.supported_recalls(&person.user_id)?,
            "petition_min_balance": petition_min_balance,
        }))
    })
    .unwrap_or_else(|_| json!({}))
}
