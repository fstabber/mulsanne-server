//! Friends. There is no directory and no search: the only way to become
//! friends is a one-time invite passed on privately. Friendships are mutual,
//! but each side decides on its own what it shares.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use mulsanne_api::{
    AcceptInvite, Friend, FriendBoardEntry, FriendRecord, FriendSession, Friends, InviteCreated, SessionDetail,
    SessionSummary, SharedLap, SyncRecords,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use sqlx::types::Json as Jsonb;
use sqlx::{PgPool, QueryBuilder};
use uuid::Uuid;

use crate::auth::AuthUser;
use crate::error::{AppError, AppResult};
use crate::laps::{text, valid_livery, EARLIEST_LAP};
use crate::AppState;

pub const INVITE_DAYS: i32 = 7;
pub const MAX_OPEN_INVITES: i64 = 20;
pub const MAX_FRIENDS: i64 = 200;
/// Records one driver can share: every car on every track, with room to spare.
pub const MAX_RECORDS: i64 = 2_000;
/// Records in one sync; the app sends more in several requests.
const MAX_SYNC: usize = 200;

fn not_found(message: &str) -> AppError {
    AppError::new(StatusCode::NOT_FOUND, "not_found", message)
}

fn unprocessable(code: &'static str, message: impl Into<String>) -> AppError {
    AppError::new(StatusCode::UNPROCESSABLE_ENTITY, code, message)
}

pub(crate) fn slow_down(message: &str) -> AppError {
    AppError::new(StatusCode::TOO_MANY_REQUESTS, "rate_limited", message)
}

fn hash(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

/// `POST /v1/invites`.
pub async fn invite(State(state): State<AppState>, user: AuthUser) -> AppResult<(StatusCode, Json<InviteCreated>)> {
    if !state.invites.check(user.id) {
        return Err(slow_down("Too many invites; try again later"));
    }
    let open: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM friend_invites WHERE user_id = $1 AND expires_at > now()")
        .bind(user.id)
        .fetch_one(&state.db)
        .await?;
    if open >= MAX_OPEN_INVITES {
        return Err(unprocessable("too_many_invites", "You have too many unused invites; cancel them first"));
    }
    // 122 random bits, shorter than hex in the link.
    let token = URL_SAFE_NO_PAD.encode(Uuid::new_v4().as_bytes());
    let expires_at: i64 = sqlx::query_scalar(
        "INSERT INTO friend_invites (token_hash, user_id, expires_at) VALUES ($1, $2, now() + make_interval(days => $3))
         RETURNING EXTRACT(EPOCH FROM expires_at)::BIGINT",
    )
    .bind(hash(&token))
    .bind(user.id)
    .bind(INVITE_DAYS)
    .fetch_one(&state.db)
    .await?;
    Ok((StatusCode::CREATED, Json(InviteCreated { token, expires_at })))
}

/// `DELETE /v1/invites`: cancels every unused invite.
pub async fn cancel_invites(State(state): State<AppState>, user: AuthUser) -> AppResult<StatusCode> {
    sqlx::query("DELETE FROM friend_invites WHERE user_id = $1").bind(user.id).execute(&state.db).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /v1/friends`: accepts an invite, which uses it up.
pub async fn accept(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<AcceptInvite>,
) -> AppResult<Json<Friend>> {
    if !state.accepts.check(user.id) {
        return Err(slow_down("Too many attempts; try again later"));
    }
    let token = hash(req.token.trim());
    // Rolled back unless it all works, so a refused invite can still be used.
    let mut tx = state.db.begin().await?;
    let inviter: Option<Uuid> =
        sqlx::query_scalar("DELETE FROM friend_invites WHERE token_hash = $1 AND expires_at > now() RETURNING user_id")
            .bind(&token)
            .fetch_optional(&mut *tx)
            .await?;
    let Some(inviter) = inviter else {
        return Err(not_found("This invite has expired, was already used, or is wrong"));
    };
    if inviter == user.id {
        return Err(unprocessable("own_invite", "This is your own invite; send it to a friend"));
    }
    let full: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM unnest(ARRAY[$1, $2]) AS u
                        WHERE (SELECT COUNT(*) FROM friendships WHERE user_a = u OR user_b = u) >= $3)",
    )
    .bind(user.id)
    .bind(inviter)
    .bind(MAX_FRIENDS)
    .fetch_one(&mut *tx)
    .await?;
    if full {
        return Err(unprocessable("too_many_friends", "One of you has too many friends"));
    }
    // Already friends: keeps the friendship as it is.
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO friendships (user_a, user_b) VALUES (LEAST($1, $2), GREATEST($1, $2))
         ON CONFLICT (user_a, user_b) DO UPDATE SET created_at = friendships.created_at
         RETURNING id",
    )
    .bind(user.id)
    .bind(inviter)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    let friend = load(&state, user.id, Some(id)).await?.pop();
    friend.map(Json).ok_or_else(|| not_found("Friend not found"))
}

#[derive(sqlx::FromRow)]
struct FriendRow {
    id: Uuid,
    name: Option<String>,
    sessions: i64,
    records: i64,
    live: Option<String>,
}

/// The driver's friends, or only the friendship `id`.
async fn load(state: &AppState, me: Uuid, id: Option<Uuid>) -> AppResult<Vec<Friend>> {
    let rows: Vec<FriendRow> = sqlx::query_as(
        "SELECT f.id, u.display_name AS name,
                (SELECT COUNT(*) FROM shared_sessions s
                 WHERE s.user_id = u.id AND s.friends AND s.expires_at > now()) AS sessions,
                (SELECT COUNT(*) FROM friend_records r WHERE r.user_id = u.id) AS records,
                (SELECT l.id FROM live_shares l
                 WHERE l.user_id = u.id AND l.friends AND l.ended_at IS NULL AND l.expires_at > now()
                 ORDER BY l.created_at DESC LIMIT 1) AS live
         FROM friendships f JOIN users u ON u.id = CASE WHEN f.user_a = $1 THEN f.user_b ELSE f.user_a END
         WHERE (f.user_a = $1 OR f.user_b = $1) AND ($2::uuid IS NULL OR f.id = $2)
         ORDER BY lower(u.display_name) NULLS LAST, f.created_at",
    )
    .bind(me)
    .bind(id)
    .fetch_all(&state.db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| Friend {
            id: r.id.to_string(),
            name: r.name,
            sessions: r.sessions,
            records: r.records,
            // The table can lag behind a share that just timed out.
            live: r.live.filter(|id| state.live.contains(id)),
        })
        .collect())
}

/// `GET /v1/friends`.
pub async fn list(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Friends>> {
    let friends = load(&state, user.id, None).await?;
    let open_invites =
        sqlx::query_scalar("SELECT COUNT(*) FROM friend_invites WHERE user_id = $1 AND expires_at > now()")
            .bind(user.id)
            .fetch_one(&state.db)
            .await?;
    Ok(Json(Friends { friends, open_invites }))
}

/// `DELETE /v1/friends/{id}`: ends the friendship for both sides.
pub async fn remove(State(state): State<AppState>, user: AuthUser, Path(id): Path<Uuid>) -> AppResult<StatusCode> {
    let removed = sqlx::query("DELETE FROM friendships WHERE id = $1 AND (user_a = $2 OR user_b = $2)")
        .bind(id)
        .bind(user.id)
        .execute(&state.db)
        .await?;
    if removed.rows_affected() == 0 {
        return Err(not_found("Friend not found"));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// The driver on the other side of one of `me`'s friendships. Everything a
/// friend can read goes through this.
async fn friend(db: &PgPool, me: Uuid, id: Uuid) -> AppResult<Uuid> {
    sqlx::query_scalar(
        "SELECT CASE WHEN user_a = $2 THEN user_b ELSE user_a END FROM friendships
         WHERE id = $1 AND (user_a = $2 OR user_b = $2)",
    )
    .bind(id)
    .bind(me)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| not_found("Friend not found"))
}

/// `GET /v1/friends/{id}/sessions`: newest first.
pub async fn sessions(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<Vec<FriendSession>>> {
    let friend = friend(&state.db, user.id, id).await?;
    let rows: Vec<(Uuid, Jsonb<SessionSummary>)> = sqlx::query_as(
        "SELECT id, summary FROM shared_sessions
         WHERE user_id = $1 AND friends AND expires_at > now() ORDER BY started_at DESC",
    )
    .bind(friend)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(rows.into_iter().map(|(id, s)| FriendSession { id: id.to_string(), session: s.0 }).collect()))
}

/// `GET /v1/friends/{id}/sessions/{session}`: with its laps.
pub async fn session(
    State(state): State<AppState>,
    user: AuthUser,
    Path((id, session)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<SessionDetail>> {
    let friend = friend(&state.db, user.id, id).await?;
    let row: Option<(Jsonb<SessionSummary>, Jsonb<Vec<SharedLap>>)> = sqlx::query_as(
        "SELECT summary, laps FROM shared_sessions WHERE id = $1 AND user_id = $2 AND friends AND expires_at > now()",
    )
    .bind(session)
    .bind(friend)
    .fetch_optional(&state.db)
    .await?;
    let (session, laps) = row.ok_or_else(|| not_found("This session is no longer shared"))?;
    Ok(Json(SessionDetail { session: session.0, laps: laps.0 }))
}

/// Noon UTC of the day, which falls on the same date nearly everywhere.
const RECORD_COLUMNS: &str = "r.track, r.car, r.car_class, r.veh_file, r.lap_time, r.s1, r.s2, r.s3,
     EXTRACT(EPOCH FROM r.recorded_on + interval '12 hours')::BIGINT AS recorded_at";

#[derive(sqlx::FromRow)]
struct RecordRow {
    track: String,
    car: String,
    car_class: String,
    veh_file: String,
    lap_time: f64,
    s1: Option<f64>,
    s2: Option<f64>,
    s3: Option<f64>,
    recorded_at: i64,
}

impl From<RecordRow> for FriendRecord {
    fn from(r: RecordRow) -> Self {
        FriendRecord {
            track: r.track,
            car: r.car,
            car_class: r.car_class,
            veh_file: r.veh_file,
            lap_time: r.lap_time,
            s1: r.s1,
            s2: r.s2,
            s3: r.s3,
            recorded_at: r.recorded_at,
        }
    }
}

/// `GET /v1/friends/{id}/records`.
pub async fn records(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<Vec<FriendRecord>>> {
    let friend = friend(&state.db, user.id, id).await?;
    let rows: Vec<RecordRow> = sqlx::query_as(&format!(
        "SELECT {RECORD_COLUMNS} FROM friend_records r WHERE r.user_id = $1 ORDER BY r.track, r.lap_time"
    ))
    .bind(friend)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

#[derive(Deserialize)]
pub struct BoardQuery {
    pub track: String,
    pub car_class: String,
}

#[derive(sqlx::FromRow)]
struct BoardRow {
    friend: Uuid,
    name: Option<String>,
    #[sqlx(flatten)]
    record: RecordRow,
}

/// `GET /v1/friend-records?track&car_class`: each friend's best shared lap,
/// fastest first. Ranked laps are deliberately not mixed in: with only a few
/// friends, an anonymous one would name its driver.
pub async fn board(
    State(state): State<AppState>,
    user: AuthUser,
    Query(q): Query<BoardQuery>,
) -> AppResult<Json<Vec<FriendBoardEntry>>> {
    let rows: Vec<BoardRow> = sqlx::query_as(&format!(
        "SELECT * FROM (
             SELECT DISTINCT ON (f.id) f.id AS friend, u.display_name AS name, {RECORD_COLUMNS}
             FROM friendships f
             JOIN users u ON u.id = CASE WHEN f.user_a = $1 THEN f.user_b ELSE f.user_a END
             JOIN friend_records r ON r.user_id = u.id AND r.track = $2 AND r.car_class = $3
             WHERE f.user_a = $1 OR f.user_b = $1
             ORDER BY f.id, r.lap_time
         ) best ORDER BY lap_time"
    ))
    .bind(user.id)
    .bind(&q.track)
    .bind(&q.car_class)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(
        rows.into_iter()
            .map(|r| FriendBoardEntry { friend: r.friend.to_string(), name: r.name, record: r.record.into() })
            .collect(),
    ))
}

fn check_record(r: &FriendRecord, now: i64) -> AppResult<()> {
    text("track", &r.track)?;
    text("car", &r.car)?;
    text("car class", &r.car_class)?;
    let sectors = [r.s1, r.s2, r.s3].into_iter().flatten().all(|s| s.is_finite() && s > 0.0);
    if !valid_livery(&r.veh_file) || !(20.0..=1_800.0).contains(&r.lap_time) || !sectors {
        return Err(unprocessable("invalid_record", "Invalid record"));
    }
    if !(EARLIEST_LAP..=now + 300).contains(&r.recorded_at) {
        return Err(unprocessable("invalid_record", "Recording time is out of range"));
    }
    Ok(())
}

/// `PUT /v1/me/records`.
pub async fn sync_records(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<SyncRecords>,
) -> AppResult<StatusCode> {
    if req.records.len() > MAX_SYNC || req.removed.len() > MAX_SYNC {
        return Err(unprocessable("too_many_records", format!("Send at most {MAX_SYNC} records at a time")));
    }
    let now = crate::unix_now();
    for r in &req.records {
        check_record(r, now)?;
    }
    if !state.record_syncs.check(user.id) {
        return Err(slow_down("Records are synced too often; the rest will be sent later"));
    }
    // One row per track and car, or ON CONFLICT would touch a row twice.
    let mut records: std::collections::HashMap<(&str, &str), &FriendRecord> = Default::default();
    for r in &req.records {
        let best = records.entry((&r.track, &r.car)).or_insert(r);
        if r.lap_time < best.lap_time {
            *best = r;
        }
    }

    let mut tx = state.db.begin().await?;
    if !req.removed.is_empty() {
        let (tracks, cars): (Vec<_>, Vec<_>) = req.removed.iter().map(|k| (k.track.as_str(), k.car.as_str())).unzip();
        sqlx::query(
            "DELETE FROM friend_records r USING unnest($2::text[], $3::text[]) AS k(track, car)
             WHERE r.user_id = $1 AND r.track = k.track AND r.car = k.car",
        )
        .bind(user.id)
        .bind(tracks)
        .bind(cars)
        .execute(&mut *tx)
        .await?;
    }
    if !records.is_empty() {
        let mut insert = QueryBuilder::new(
            "INSERT INTO friend_records (user_id, track, car, car_class, veh_file, lap_time, s1, s2, s3, recorded_on) ",
        );
        insert.push_values(records.into_values(), |mut row, r| {
            row.push_bind(user.id)
                .push_bind(&r.track)
                .push_bind(&r.car)
                .push_bind(&r.car_class)
                .push_bind(&r.veh_file)
                .push_bind(r.lap_time)
                .push_bind(r.s1)
                .push_bind(r.s2)
                .push_bind(r.s3)
                .push("(to_timestamp(")
                .push_bind_unseparated(r.recorded_at as f64)
                .push_unseparated(") AT TIME ZONE 'UTC')::date");
        });
        insert.push(
            " ON CONFLICT (user_id, track, car) DO UPDATE SET car_class = EXCLUDED.car_class,
                 veh_file = EXCLUDED.veh_file, lap_time = EXCLUDED.lap_time, s1 = EXCLUDED.s1, s2 = EXCLUDED.s2,
                 s3 = EXCLUDED.s3, recorded_on = EXCLUDED.recorded_on
              WHERE EXCLUDED.lap_time < friend_records.lap_time",
        );
        insert.build().execute(&mut *tx).await?;
        let total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM friend_records WHERE user_id = $1")
            .bind(user.id)
            .fetch_one(&mut *tx)
            .await?;
        if total > MAX_RECORDS {
            return Err(unprocessable("too_many_records", "Too many records"));
        }
    }
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /v1/me/records`: friends no longer see any records.
pub async fn clear_records(State(state): State<AppState>, user: AuthUser) -> AppResult<StatusCode> {
    sqlx::query("DELETE FROM friend_records WHERE user_id = $1").bind(user.id).execute(&state.db).await?;
    Ok(StatusCode::NO_CONTENT)
}
