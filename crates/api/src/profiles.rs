//! Optional public profiles: one page with what the rankings already show
//! under a driver's name. Friends-only sessions and records never appear on
//! it, and neither do anonymous laps.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use mulsanne_api::{Me, Profile, ProfileLap};
use uuid::Uuid;

use crate::auth::AuthUser;
use crate::error::{AppError, AppResult};
use crate::laps::RECORDED_DAY;
use crate::AppState;

/// `PUT /v1/me/profile`: turns the profile on; keeps the link if it already is.
pub async fn enable(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Me>> {
    let updated = sqlx::query(
        "UPDATE users SET profile_id = COALESCE(profile_id, $2) WHERE id = $1 AND display_name IS NOT NULL",
    )
    .bind(user.id)
    .bind(Uuid::new_v4().simple().to_string())
    .execute(&state.db)
    .await?;
    if updated.rows_affected() == 0 {
        return Err(AppError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "no_name",
            "A public profile needs a display name; set one first",
        ));
    }
    crate::users::me(State(state), user).await
}

/// `DELETE /v1/me/profile`: the link stops working for good.
pub async fn disable(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Me>> {
    sqlx::query("UPDATE users SET profile_id = NULL WHERE id = $1").bind(user.id).execute(&state.db).await?;
    crate::users::me(State(state), user).await
}

#[derive(sqlx::FromRow)]
struct Row {
    track: String,
    car_class: String,
    car: String,
    vehicle_name: String,
    lap_time: f64,
    rank: i64,
    drivers: i64,
    recorded_at: i64,
}

/// `GET /v1/profiles/{id}`: public.
pub async fn get(State(state): State<AppState>, Path(id): Path<String>) -> AppResult<Json<Profile>> {
    let user: Option<(Uuid, String)> =
        sqlx::query_as("SELECT id, display_name FROM users WHERE profile_id = $1 AND display_name IS NOT NULL")
            .bind(id)
            .fetch_optional(&state.db)
            .await?;
    let (user, name) = user.ok_or_else(|| {
        AppError::new(StatusCode::NOT_FOUND, "not_found", "This profile isn't public any more or the link is wrong")
    })?;
    // Exactly the rows the leaderboards show under this name. A slower named
    // lap behind an anonymous best is left out, since listing it here would
    // give away that the driver has an anonymous one.
    let rows: Vec<Row> = sqlx::query_as(&format!(
        "WITH mine AS (SELECT DISTINCT track, car_class FROM laps WHERE user_id = $1 AND status = 'ranked'),
         best AS (
             SELECT DISTINCT ON (l.track, l.car_class, l.user_id) l.*
             FROM laps l JOIN mine m ON m.track = l.track AND m.car_class = l.car_class
             WHERE l.status = 'ranked'
             ORDER BY l.track, l.car_class, l.user_id, l.lap_time, l.recorded_at
         ), r AS (
             SELECT b.*, RANK() OVER w AS rank, COUNT(*) OVER (PARTITION BY b.track, b.car_class) AS drivers
             FROM best b WINDOW w AS (PARTITION BY b.track, b.car_class ORDER BY b.lap_time)
         )
         SELECT r.track, r.car_class, r.car, r.vehicle_name, r.lap_time, r.rank, r.drivers, {RECORDED_DAY} AS recorded_at
         FROM r WHERE r.user_id = $1 AND NOT r.anonymous ORDER BY r.track, r.car_class"
    ))
    .bind(user)
    .fetch_all(&state.db)
    .await?;
    let laps = rows
        .into_iter()
        .map(|r| ProfileLap {
            track: r.track,
            car_class: r.car_class,
            car: r.car,
            vehicle_name: r.vehicle_name,
            lap_time: r.lap_time,
            rank: r.rank,
            drivers: r.drivers,
            recorded_at: r.recorded_at,
        })
        .collect();
    Ok(Json(Profile { name, laps }))
}
