//! Sessions shared with friends, by link, or both. The server keeps a copy
//! for [`SHARE_DAYS`] and then deletes it; the driver's own copy stays on
//! their PC.

use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use mulsanne_api::{
    MyLap, MyLaps, MySession, SessionDetail, SessionShared, SessionSummary, ShareSession, SharedLap, SESSION_TYPES,
};
use serde::Deserialize;
use sqlx::types::Json as Jsonb;
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::AuthUser;
use crate::error::{AppError, AppResult};
use crate::friends::slow_down;
use crate::laps::{parse_status, text, valid_livery, EARLIEST_LAP};
use crate::AppState;

pub const SHARE_DAYS: i32 = 90;
/// Largest `PUT /v1/sessions/{id}`; a 24-hour race on a short track fits.
pub const SESSION_BODY_LIMIT: usize = 256 * 1024;
const MAX_LAPS: usize = 1_500;
const MAX_SESSIONS: i64 = 500;
const PURGE_EVERY: Duration = Duration::from_secs(3600);

fn invalid(message: impl Into<String>) -> AppError {
    AppError::new(StatusCode::UNPROCESSABLE_ENTITY, "invalid_session", message)
}

fn not_found() -> AppError {
    AppError::new(StatusCode::NOT_FOUND, "not_found", "This session is no longer shared or the link is wrong")
}

/// Checks a session and fills in the fields the server works out.
fn prepare(req: &ShareSession, now: i64) -> AppResult<SessionSummary> {
    if !req.friends && !req.link {
        return Err(invalid("Choose who to share the session with"));
    }
    let s = &req.session;
    text("track", &s.track)?;
    text("car", &s.car)?;
    text("car class", &s.car_class)?;
    if !valid_livery(&s.veh_file) {
        return Err(invalid("Invalid livery"));
    }
    if !SESSION_TYPES.contains(&s.session_type.as_str()) {
        return Err(invalid("Unknown session type"));
    }
    if !(EARLIEST_LAP..=now + 300).contains(&s.started_at) {
        return Err(invalid("Start time is out of range"));
    }
    if [s.position, s.class_position, s.cars].into_iter().flatten().any(|p| !(1..=200).contains(&p)) {
        return Err(invalid("Invalid position"));
    }
    if req.laps.is_empty() || req.laps.len() > MAX_LAPS {
        return Err(invalid("The session has no laps, or too many"));
    }
    // Out laps can be long: only rule out nonsense.
    let time = |t: f64| t.is_finite() && (0.0..=86_400.0).contains(&t);
    if req.laps.iter().any(|l| !time(l.lap_time) || ![l.s1, l.s2, l.s3].into_iter().flatten().all(time)) {
        return Err(invalid("Invalid lap time"));
    }
    let best = req.laps.iter().filter(|l| l.clean()).map(|l| l.lap_time).min_by(f64::total_cmp);
    Ok(SessionSummary { lap_count: req.laps.len() as i64, best_lap: best, ..s.clone() })
}

/// `PUT /v1/sessions/{id}`: the app picks the id. Sharing again updates the
/// session and who sees it, and keeps the link and the expiry date.
pub async fn share(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<ShareSession>,
) -> AppResult<Json<SessionShared>> {
    let summary = prepare(&req, crate::unix_now())?;
    if !state.session_shares.check(user.id) {
        return Err(slow_down("Too many sessions shared; the rest will be sent later"));
    }
    let others: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM shared_sessions WHERE user_id = $1 AND id <> $2 AND expires_at > now()",
    )
    .bind(user.id)
    .bind(id)
    .fetch_one(&state.db)
    .await?;
    if others >= MAX_SESSIONS {
        return Err(invalid("You're sharing too many sessions; stop sharing some first"));
    }
    // Someone else's id updates nothing and returns no row.
    let row: Option<(Option<String>, i64)> = sqlx::query_as(
        "INSERT INTO shared_sessions (id, user_id, friends, link_id, started_at, summary, laps, expires_at)
         VALUES ($1, $2, $3, $4, to_timestamp($5), $6, $7, now() + make_interval(days => $8))
         ON CONFLICT (id) DO UPDATE SET friends = EXCLUDED.friends, started_at = EXCLUDED.started_at,
             link_id = CASE WHEN EXCLUDED.link_id IS NULL THEN NULL
                            ELSE COALESCE(shared_sessions.link_id, EXCLUDED.link_id) END,
             summary = EXCLUDED.summary, laps = EXCLUDED.laps
         WHERE shared_sessions.user_id = EXCLUDED.user_id
         RETURNING link_id, EXTRACT(EPOCH FROM expires_at)::BIGINT",
    )
    .bind(id)
    .bind(user.id)
    .bind(req.friends)
    // Not the session's id: friends know that one.
    .bind(req.link.then(|| Uuid::new_v4().simple().to_string()))
    .bind(summary.started_at as f64)
    .bind(Jsonb(&summary))
    .bind(Jsonb(&req.laps))
    .bind(SHARE_DAYS)
    .fetch_optional(&state.db)
    .await?;
    let (link_id, expires_at) = row.ok_or_else(not_found)?;
    Ok(Json(SessionShared { link_id, expires_at }))
}

/// `DELETE /v1/sessions/{id}`: stops sharing, for friends and the link.
pub async fn unshare(State(state): State<AppState>, user: AuthUser, Path(id): Path<Uuid>) -> AppResult<StatusCode> {
    let deleted = sqlx::query("DELETE FROM shared_sessions WHERE id = $1 AND user_id = $2")
        .bind(id)
        .bind(user.id)
        .execute(&state.db)
        .await?;
    if deleted.rows_affected() == 0 {
        return Err(not_found());
    }
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /v1/shared/{link}`: public. Doesn't say who shared it.
pub async fn by_link(State(state): State<AppState>, Path(link): Path<String>) -> AppResult<impl IntoResponse> {
    let row: Option<(Jsonb<SessionSummary>, Jsonb<Vec<SharedLap>>)> =
        sqlx::query_as("SELECT summary, laps FROM shared_sessions WHERE link_id = $1 AND expires_at > now()")
            .bind(link)
            .fetch_optional(&state.db)
            .await?;
    let (session, laps) = row.ok_or_else(not_found)?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(SessionDetail { session: session.0, laps: laps.0 })))
}

#[derive(sqlx::FromRow)]
struct MySessionRow {
    id: Uuid,
    friends: bool,
    link_id: Option<String>,
    expires_at: i64,
    summary: Jsonb<SessionSummary>,
}

/// `GET /v1/me/sessions`: everything the driver is sharing.
pub async fn mine(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Vec<MySession>>> {
    let rows: Vec<MySessionRow> = sqlx::query_as(
        "SELECT id, friends, link_id, EXTRACT(EPOCH FROM expires_at)::BIGINT AS expires_at, summary
         FROM shared_sessions WHERE user_id = $1 AND expires_at > now() ORDER BY started_at DESC",
    )
    .bind(user.id)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(
        rows.into_iter()
            .map(|r| MySession {
                id: r.id.to_string(),
                friends: r.friends,
                link_id: r.link_id,
                expires_at: r.expires_at,
                session: r.summary.0,
            })
            .collect(),
    ))
}

#[derive(Deserialize)]
pub struct Page {
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

#[derive(sqlx::FromRow)]
struct MyLapRow {
    id: Uuid,
    track: String,
    car: String,
    car_class: String,
    session_type: String,
    lap_time: f64,
    anonymous: bool,
    status: String,
    has_trace: bool,
    recorded_at: i64,
    total: i64,
}

/// `GET /v1/me/laps`: every lap the driver uploaded, newest first. Lets the
/// app remove laps whose local copy is gone.
pub async fn my_laps(
    State(state): State<AppState>,
    user: AuthUser,
    Query(page): Query<Page>,
) -> AppResult<Json<MyLaps>> {
    let rows: Vec<MyLapRow> = sqlx::query_as(
        "SELECT id, track, car, car_class, session_type, lap_time, anonymous, status, has_trace,
                EXTRACT(EPOCH FROM recorded_at)::BIGINT AS recorded_at, COUNT(*) OVER () AS total
         FROM laps WHERE user_id = $1 ORDER BY laps.recorded_at DESC, id LIMIT $2 OFFSET $3",
    )
    .bind(user.id)
    .bind(page.limit.unwrap_or(100).clamp(1, 200))
    .bind(page.offset.unwrap_or(0).max(0))
    .fetch_all(&state.db)
    .await?;
    let total = rows.first().map_or(0, |r| r.total);
    let laps = rows
        .into_iter()
        .map(|r| MyLap {
            id: r.id.to_string(),
            track: r.track,
            car: r.car,
            car_class: r.car_class,
            session_type: r.session_type,
            lap_time: r.lap_time,
            anonymous: r.anonymous,
            status: parse_status(&r.status),
            has_trace: r.has_trace,
            recorded_at: r.recorded_at,
        })
        .collect();
    Ok(Json(MyLaps { laps, total }))
}

/// Deletes expired sessions and invites. Reads skip them before that.
pub async fn purge(db: &PgPool) -> sqlx::Result<u64> {
    let sessions = sqlx::query("DELETE FROM shared_sessions WHERE expires_at <= now()").execute(db).await?;
    sqlx::query("DELETE FROM friend_invites WHERE expires_at <= now()").execute(db).await?;
    Ok(sessions.rows_affected())
}

pub async fn purge_forever(db: PgPool) {
    let mut tick = tokio::time::interval(PURGE_EVERY);
    loop {
        tick.tick().await;
        match purge(&db).await {
            Ok(0) => {}
            Ok(n) => tracing::info!("deleted {n} expired shared sessions"),
            Err(e) => tracing::warn!("deleting expired shared sessions: {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_790_000_000;

    fn lap(number: i32, lap_time: f64, valid: bool) -> SharedLap {
        SharedLap { number, lap_time, s1: Some(30.0), s2: None, s3: None, valid, out_lap: number == 1, in_lap: false }
    }

    fn request() -> ShareSession {
        ShareSession {
            friends: true,
            link: false,
            session: SessionSummary {
                track: "Spa".into(),
                session_type: "Race".into(),
                car: "Ferrari 499P".into(),
                car_class: "Hypercar".into(),
                veh_file: "50_26_FERR45066807".into(),
                started_at: NOW - 3600,
                position: Some(4),
                class_position: Some(2),
                cars: Some(22),
                lap_count: 99,
                best_lap: Some(1.0),
            },
            laps: vec![lap(1, 90.0, true), lap(2, 130.5, true), lap(3, 129.0, false), lap(4, 131.0, true)],
        }
    }

    #[test]
    fn works_out_the_summary_itself() {
        let s = prepare(&request(), NOW).unwrap();
        assert_eq!(s.lap_count, 4);
        // Not the out lap or the invalid one.
        assert_eq!(s.best_lap, Some(130.5));
    }

    #[test]
    fn rejects_nonsense() {
        let rejects = |change: &dyn Fn(&mut ShareSession)| {
            let mut r = request();
            change(&mut r);
            prepare(&r, NOW).is_err()
        };
        assert!(rejects(&|r| r.friends = false));
        assert!(rejects(&|r| r.laps.clear()));
        assert!(rejects(&|r| r.laps[0].lap_time = f64::NAN));
        assert!(rejects(&|r| r.laps[0].s1 = Some(-1.0)));
        assert!(rejects(&|r| r.session.track = "".into()));
        assert!(rejects(&|r| r.session.session_type = "Hotlap".into()));
        assert!(rejects(&|r| r.session.veh_file = "../x".into()));
        assert!(rejects(&|r| r.session.position = Some(0)));
        assert!(rejects(&|r| r.session.started_at = NOW + 3600));
    }
}
