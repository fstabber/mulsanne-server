//! Request-level tests. Tests that touch the database are ignored by
//! default; run them with a disposable Postgres:
//! `DATABASE_URL=postgres://… cargo test -- --include-ignored`

use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use axum::Router;
use ed25519_dalek::SigningKey;
use mulsanne_api::signing::{self, HEADER_KEY, HEADER_SIGNATURE, HEADER_TIMESTAMP};
use mulsanne_api::{ApiError, Me};
use mulsanne_server::{app, AppState};
use serde_json::{json, Value};
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;
use tower::ServiceExt;

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64
}

/// App whose pool never connects; for requests rejected before any query.
fn offline_app() -> Router {
    let db = PgPoolOptions::new().connect_lazy("postgres://localhost/unused").unwrap();
    app(AppState::new(db))
}

fn signed(key: &SigningKey, method: &str, path: &str, body: Option<Value>, timestamp: i64) -> Request<Body> {
    let body = body.map(|b| b.to_string()).unwrap_or_default();
    let (k, t, s) = signing::sign(key, method, path, timestamp, body.as_bytes());
    Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .header(HEADER_KEY, k)
        .header(HEADER_TIMESTAMP, t)
        .header(HEADER_SIGNATURE, s)
        .body(Body::from(body))
        .unwrap()
}

async fn send(app: &Router, req: Request<Body>) -> (StatusCode, Value) {
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[tokio::test]
async fn health() {
    let req = Request::get("/healthz").body(Body::empty()).unwrap();
    let res = offline_app().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
}

#[tokio::test]
async fn unknown_paths_are_not_found() {
    let req = Request::get("/v1/nope").body(Body::empty()).unwrap();
    let res = offline_app().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn version() {
    let req = Request::get("/v1/version").body(Body::empty()).unwrap();
    let res = offline_app().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body = to_bytes(res.into_body(), usize::MAX).await.unwrap();
    assert_eq!(String::from_utf8_lossy(&body), mulsanne_server::version());
}

#[tokio::test]
async fn rejects_unsigned_stale_and_tampered_requests() {
    let app = offline_app();
    let key = SigningKey::from_bytes(&[1; 32]);

    let (status, body) = send(&app, Request::get("/v1/me").body(Body::empty()).unwrap()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(serde_json::from_value::<ApiError>(body).unwrap().code, "unauthorized");

    let (status, _) = send(&app, signed(&key, "GET", "/v1/me", None, now() - 120)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Signed for one path, sent to another.
    let mut req = signed(&key, "GET", "/v1/me", None, now());
    *req.uri_mut() = "/v1/me?x=1".parse().unwrap();
    let (status, _) = send(&app, req).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn rejects_oversized_bodies() {
    let key = SigningKey::from_bytes(&[1; 32]);
    let name = "x".repeat(mulsanne_server::BODY_LIMIT);
    let (status, _) =
        send(&offline_app(), signed(&key, "POST", "/v1/users", Some(json!({ "display_name": name })), now())).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[sqlx::test(migrations = "../../migrations")]
#[ignore = "needs DATABASE_URL"]
async fn user_lifecycle(db: PgPool) {
    let app = app(AppState::new(db));
    let key = SigningKey::from_bytes(&[2; 32]);

    // Unknown keys can't use /v1/me.
    let (status, _) = send(&app, signed(&key, "GET", "/v1/me", None, now())).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, body) =
        send(&app, signed(&key, "POST", "/v1/users", Some(json!({ "display_name": " Szymon " })), now())).await;
    assert_eq!(status, StatusCode::CREATED);
    let me: Me = serde_json::from_value(body).unwrap();
    assert_eq!(me.display_name.as_deref(), Some("Szymon"));

    // Registering again returns the same user.
    let (status, body) = send(&app, signed(&key, "POST", "/v1/users", Some(json!({})), now())).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(serde_json::from_value::<Me>(body).unwrap().id, me.id);

    let (status, _) = send(&app, signed(&key, "PATCH", "/v1/me", Some(json!({ "display_name": "x" })), now())).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, body) =
        send(&app, signed(&key, "PATCH", "/v1/me", Some(json!({ "display_name": null })), now())).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(serde_json::from_value::<Me>(body).unwrap().display_name, None);

    let (status, _) = send(&app, signed(&key, "DELETE", "/v1/me", None, now())).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = send(&app, signed(&key, "GET", "/v1/me", None, now())).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

fn lap_json(time: f64, recorded_at: i64, anonymous: bool) -> Value {
    json!({
        "track": "Spa", "track_length": 7004.0, "car": "Ferrari 296 LMGT3", "vehicle_name": "Ferrari #55", "veh_file": "397_25_963",
        "car_class": "GT3", "session_type": "Practice", "lap_time": time,
        "s1": time * 0.3, "s2": time * 0.4, "s3": time * 0.3,
        "max_speed": 75.0, "recorded_at": recorded_at, "app_version": "0.5.0", "anonymous": anonymous,
    })
}

#[sqlx::test(migrations = "../../migrations")]
#[ignore = "needs DATABASE_URL"]
async fn lap_upload_and_leaderboard(db: PgPool) {
    let app = app(AppState::new(db));
    let alice = SigningKey::from_bytes(&[3; 32]);
    let bob = SigningKey::from_bytes(&[4; 32]);
    for (key, name) in [(&alice, "Alice"), (&bob, "Bob")] {
        send(&app, signed(key, "POST", "/v1/users", Some(json!({ "display_name": name })), now())).await;
    }
    let t = now() - 600;

    let (status, body) = send(&app, signed(&alice, "POST", "/v1/laps", Some(lap_json(140.0, t, false)), now())).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["status"], "ranked");
    // Same lap again: stored once.
    let (status, again) = send(&app, signed(&alice, "POST", "/v1/laps", Some(lap_json(140.0, t, false)), now())).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(again["id"], body["id"]);
    // Alice's slower lap doesn't replace her best.
    send(&app, signed(&alice, "POST", "/v1/laps", Some(lap_json(141.0, t + 200, false)), now())).await;
    // Sent by an app that predates liveries.
    let mut old_app = lap_json(139.0, t, true);
    old_app.as_object_mut().unwrap().remove("veh_file");
    let (_, bob_lap) = send(&app, signed(&bob, "POST", "/v1/laps", Some(old_app), now())).await;

    // More than 3% faster than the record: held.
    let (_, held) = send(&app, signed(&bob, "POST", "/v1/laps", Some(lap_json(120.0, t + 300, false)), now())).await;
    assert_eq!(held["status"], "held");

    let req = Request::get("/v1/leaderboards?track=Spa&car_class=GT3").body(Body::empty()).unwrap();
    let (status, board) = send(&app, req).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(board["total"], 2);
    assert_eq!(board["entries"][0]["driver"], Value::Null, "Bob uploaded anonymously");
    assert_eq!(board["entries"][0]["lap_time"], 139.0);
    assert_eq!(board["entries"][1]["driver"], "Alice");
    assert_eq!(board["entries"][1]["lap_time"], 140.0);
    assert_eq!(board["entries"][0]["veh_file"], "");
    assert_eq!(board["entries"][1]["veh_file"], "397_25_963");

    // Only the owner can delete a lap.
    let path = format!("/v1/laps/{}", bob_lap["id"].as_str().unwrap());
    let (status, _) = send(&app, signed(&alice, "DELETE", &path, None, now())).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = send(&app, signed(&bob, "DELETE", &path, None, now())).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let req = Request::get("/v1/leaderboards/boards").body(Body::empty()).unwrap();
    let (_, boards) = send(&app, req).await;
    assert_eq!(boards[0]["drivers"], 1);
}

async fn register(app: &Router, seed: u8) -> SigningKey {
    let key = SigningKey::from_bytes(&[seed; 32]);
    send(app, signed(&key, "POST", "/v1/users", Some(json!({})), now())).await;
    key
}

/// A lap on a track with no official length, so only the consensus and
/// verified lengths apply.
fn with_length(time: f64, recorded_at: i64, length: f64) -> Value {
    let mut lap = lap_json(time, recorded_at, false);
    lap["track"] = json!("Test Raceway");
    lap["track_length"] = json!(length);
    lap
}

#[sqlx::test(migrations = "../../migrations")]
#[ignore = "needs DATABASE_URL"]
async fn track_lengths(db: PgPool) {
    let app = app(AppState::new(db.clone()));
    let t = now() - 600;

    // A first upload with a wrong length decides nothing on its own.
    let wrong = register(&app, 10).await;
    let (_, body) = send(&app, signed(&wrong, "POST", "/v1/laps", Some(with_length(150.0, t, 6500.0)), now())).await;
    assert_eq!(body["status"], "ranked");

    // Three more drivers agree on the real length; the outlier doesn't block them.
    for seed in 11..14 {
        let key = register(&app, seed).await;
        let (_, body) = send(&app, signed(&key, "POST", "/v1/laps", Some(with_length(150.0, t, 7004.0)), now())).await;
        assert_eq!(body["status"], "ranked");
    }

    // Now the consensus holds mismatching laps instead of ranking them.
    let late = register(&app, 14).await;
    let (_, body) = send(&app, signed(&late, "POST", "/v1/laps", Some(with_length(149.0, t, 6500.0)), now())).await;
    assert_eq!(body["status"], "held");

    // An admin-verified length re-checks existing laps and rejects new mismatches.
    let (held, ranked) = mulsanne_server::tracks::set_length(&db, "Test Raceway", 6500.0).await.unwrap();
    assert_eq!((held, ranked), (3, 1));
    let (held, ranked) = mulsanne_server::tracks::set_length(&db, "Test Raceway", 7004.0).await.unwrap();
    assert_eq!((held, ranked), (2, 3));
    let (status, _) =
        send(&app, signed(&late, "POST", "/v1/laps", Some(with_length(149.0, t + 1, 6500.0)), now())).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[sqlx::test(migrations = "../../migrations")]
#[ignore = "needs DATABASE_URL"]
async fn official_track_lengths(db: PgPool) {
    let app = app(AppState::new(db));
    let key = register(&app, 30).await;
    let t = now() - 600;

    // "Spa" is the main layout of a known circuit (7004 m): 7% short is held
    // even with no other drivers, a couple of percent off is fine.
    let mut short = lap_json(150.0, t, false);
    short["track_length"] = json!(6500.0);
    let (_, body) = send(&app, signed(&key, "POST", "/v1/laps", Some(short), now())).await;
    assert_eq!(body["status"], "held");
    let mut close = lap_json(150.0, t + 1, false);
    close["track_length"] = json!(7100.0);
    let (_, body) = send(&app, signed(&key, "POST", "/v1/laps", Some(close), now())).await;
    assert_eq!(body["status"], "ranked");
}

#[sqlx::test(migrations = "../../migrations")]
#[ignore = "needs DATABASE_URL"]
async fn lap_upload_rate_limit(db: PgPool) {
    let app = app(AppState::with_lap_limit(db, 2));
    let key = register(&app, 20).await;
    let t = now() - 600;
    for i in 0..2 {
        let (status, _) =
            send(&app, signed(&key, "POST", "/v1/laps", Some(lap_json(140.0, t + i, false)), now())).await;
        assert_eq!(status, StatusCode::CREATED);
    }
    // Re-uploading a stored lap is free.
    let (status, _) = send(&app, signed(&key, "POST", "/v1/laps", Some(lap_json(140.0, t, false)), now())).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = send(&app, signed(&key, "POST", "/v1/laps", Some(lap_json(140.0, t + 5, false)), now())).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    // Other drivers aren't affected.
    let other = register(&app, 21).await;
    let (status, _) = send(&app, signed(&other, "POST", "/v1/laps", Some(lap_json(140.0, t, false)), now())).await;
    assert_eq!(status, StatusCode::CREATED);
}

/// A plausible trace for `lap_json(time, …)`: 7004 m, top speed 75 m/s.
fn trace_gz(time: f64) -> Vec<u8> {
    use std::io::Write;
    let n = 1001;
    let t: Vec<f64> = (0..n).map(|i| time * i as f64 / (n - 1) as f64).collect();
    let d: Vec<f64> = (0..n).map(|i| 7000.0 * i as f64 / (n - 1) as f64).collect();
    let speed: Vec<f64> = (0..n).map(|i| 30.0 + 45.0 * i as f64 / (n - 1) as f64).collect();
    let json = json!({ "t": t, "d": d, "speed": speed, "throttle": vec![1.0; n] }).to_string();
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(json.as_bytes()).unwrap();
    enc.finish().unwrap()
}

fn signed_bytes(key: &SigningKey, method: &str, path: &str, body: Vec<u8>) -> Request<Body> {
    let (k, t, s) = signing::sign(key, method, path, now(), &body);
    Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/gzip")
        .header(HEADER_KEY, k)
        .header(HEADER_TIMESTAMP, t)
        .header(HEADER_SIGNATURE, s)
        .body(Body::from(body))
        .unwrap()
}

#[sqlx::test(migrations = "../../migrations")]
#[ignore = "needs DATABASE_URL"]
async fn traces_keep_only_the_best_lap(db: PgPool) {
    let store = std::sync::Arc::new(object_store::memory::InMemory::new());
    let app = app(AppState::new(db).with_traces(Some(store.clone())));
    let key = register(&app, 40).await;
    let t = now() - 600;
    let id = |v: &Value| v["id"].as_str().unwrap().to_owned();

    let (_, slow) = send(&app, signed(&key, "POST", "/v1/laps", Some(lap_json(141.0, t, false)), now())).await;
    let (_, fast) = send(&app, signed(&key, "POST", "/v1/laps", Some(lap_json(140.0, t + 1, false)), now())).await;
    let path = |v: &Value| format!("/v1/laps/{}/trace", id(v));

    // Not the driver's best: no trace kept.
    let (status, _) = send(&app, signed_bytes(&key, "PUT", &path(&slow), trace_gz(141.0))).await;
    assert_eq!(status, StatusCode::CONFLICT);
    // A trace that doesn't match the lap.
    let (status, _) = send(&app, signed_bytes(&key, "PUT", &path(&fast), trace_gz(120.0))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, _) = send(&app, signed_bytes(&key, "PUT", &path(&fast), trace_gz(140.0))).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // Public download, and the leaderboard says it's there.
    let res = app.clone().oneshot(Request::get(path(&fast)).body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(to_bytes(res.into_body(), usize::MAX).await.unwrap().to_vec(), trace_gz(140.0));
    let (_, board) =
        send(&app, Request::get("/v1/leaderboards?track=Spa&car_class=GT3").body(Body::empty()).unwrap()).await;
    assert_eq!(board["entries"][0]["has_trace"], true);

    // A new best replaces the old trace.
    let (_, best) = send(&app, signed(&key, "POST", "/v1/laps", Some(lap_json(139.0, t + 2, false)), now())).await;
    let (status, _) = send(&app, signed_bytes(&key, "PUT", &path(&best), trace_gz(139.0))).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let res = app.clone().oneshot(Request::get(path(&fast)).body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    assert_eq!(stored_traces(&store).await, 1);

    // Deleting the user deletes the stored trace.
    let (status, _) = send(&app, signed(&key, "DELETE", "/v1/me", None, now())).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(stored_traces(&store).await, 0);
}

async fn stored_traces(store: &object_store::memory::InMemory) -> usize {
    use object_store::ObjectStore;
    let prefix = object_store::path::Path::from("traces");
    store.list_with_delimiter(Some(&prefix)).await.unwrap().objects.len()
}

#[tokio::test]
async fn unknown_live_shares_are_not_found_and_allow_cross_origin_reads() {
    let app = offline_app();
    let req = Request::get("/v1/live/nope").header("origin", "https://mulsanne.xyz").body(Body::empty()).unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    assert_eq!(res.headers()["access-control-allow-origin"], "*");

    let req = Request::get("/v1/live/nope/events").body(Body::empty()).unwrap();
    assert_eq!(app.oneshot(req).await.unwrap().status(), StatusCode::NOT_FOUND);
}

#[sqlx::test(migrations = "../../migrations")]
#[ignore = "needs DATABASE_URL"]
async fn live_share_lifecycle(db: PgPool) {
    let state = AppState::new(db);
    let app = app(state.clone());
    let key = register(&app, 40).await;
    let stranger = register(&app, 41).await;

    let (status, body) = send(&app, signed(&key, "POST", "/v1/live", None, now())).await;
    assert_eq!(status, StatusCode::CREATED);
    let id = body["id"].as_str().unwrap().to_owned();
    let frame_path = format!("/v1/live/{id}/frame");
    let share_path = format!("/v1/live/{id}");

    // Nothing sent yet.
    let (status, body) = send(&app, Request::get(&share_path).body(Body::empty()).unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "frame": null, "map": null, "viewers": 0 }));

    let (status, _) = send(&app, signed(&key, "PUT", &frame_path, Some(json!([1])), now())).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // Someone else's key can't push or end it.
    let (status, _) = send(&app, signed(&stranger, "PUT", &frame_path, Some(json!({ "x": 1 })), now())).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = send(&app, signed(&stranger, "DELETE", &share_path, None, now())).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, body) = send(&app, signed(&key, "PUT", &frame_path, Some(json!({ "lap": 3 })), now())).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "viewers": 0, "has_map": false }));
    let (status, _) =
        send(&app, signed(&key, "PUT", &format!("/v1/live/{id}/map"), Some(json!({ "points": [] })), now())).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, body) = send(&app, Request::get(&share_path).body(Body::empty()).unwrap()).await;
    assert_eq!(body["frame"], json!({ "lap": 3 }));
    assert_eq!(body["map"], json!({ "points": [] }));

    // A restart forgets the frames, but the owner's next push brings the
    // share back under the same id.
    state.live.end(&id);
    let (status, _) = send(&app, Request::get(&share_path).body(Body::empty()).unwrap()).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = send(&app, signed(&stranger, "PUT", &frame_path, Some(json!({ "x": 1 })), now())).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = send(&app, signed(&key, "PUT", &frame_path, Some(json!({ "lap": 4 })), now())).await;
    assert_eq!(status, StatusCode::OK);
    let (_, body) = send(&app, Request::get(&share_path).body(Body::empty()).unwrap()).await;
    assert_eq!(body["frame"], json!({ "lap": 4 }));

    // Starting another share ends the first, for good.
    let (_, body) = send(&app, signed(&key, "POST", "/v1/live", None, now())).await;
    let second = body["id"].as_str().unwrap().to_owned();
    assert_ne!(second, id);
    let (status, _) = send(&app, signed(&key, "PUT", &frame_path, Some(json!({ "lap": 5 })), now())).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _) = send(&app, signed(&key, "DELETE", &format!("/v1/live/{second}"), None, now())).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) =
        send(&app, signed(&key, "PUT", &format!("/v1/live/{second}/frame"), Some(json!({ "lap": 6 })), now())).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

const ADMIN_STEAM_ID: &str = "76561197960287930";
const OTHER_STEAM_ID: &str = "76561197960287931";

/// Stands in for Steam's OpenID endpoint: an assertion is valid when its
/// signature is "good".
async fn fake_steam() -> String {
    use axum::routing::post;
    let steam = Router::new().route(
        "/openid/login",
        post(|axum::Form(form): axum::Form<std::collections::HashMap<String, String>>| async move {
            let valid = form.get("openid.mode").map(String::as_str) == Some("check_authentication")
                && form.get("openid.sig").map(String::as_str) == Some("good");
            format!("ns:http://specs.openid.net/auth/2.0\nis_valid:{valid}\n")
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, steam).await.unwrap() });
    format!("http://{addr}/openid/login")
}

fn admin_state(db: PgPool, steam: &str) -> AppState {
    let config =
        mulsanne_server::admin::Config::new(ADMIN_STEAM_ID, "https://api.test", "https://web.test/admin", steam)
            .unwrap();
    AppState::new(db).with_admin(Some(config))
}

fn location(res: &axum::response::Response) -> String {
    res.headers()["location"].to_str().unwrap().to_owned()
}

/// Starts a sign-in and comes back from Steam as `steam_id`; returns where
/// the browser is sent.
async fn steam_sign_in(app: &Router, steam: &str, steam_id: &str, sig: &str) -> String {
    let res = app.clone().oneshot(Request::get("/v1/admin/steam/login").body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(res.status(), StatusCode::SEE_OTHER);
    let to_steam = reqwest::Url::parse(&location(&res)).unwrap();
    let param = |k: &str| to_steam.query_pairs().find(|(n, _)| n == k).unwrap().1.into_owned();
    let return_to = param("openid.return_to");
    assert!(return_to.starts_with("https://api.test/v1/admin/steam/callback?state="));
    assert_eq!(param("openid.realm"), "https://api.test");

    let claimed = format!("https://steamcommunity.com/openid/id/{steam_id}");
    let back = reqwest::Url::parse_with_params(
        &return_to,
        [
            ("openid.ns", "http://specs.openid.net/auth/2.0"),
            ("openid.mode", "id_res"),
            ("openid.op_endpoint", steam),
            ("openid.claimed_id", &claimed),
            ("openid.identity", &claimed),
            ("openid.return_to", &return_to),
            ("openid.response_nonce", "2026-11-22T10:00:00Zabc"),
            ("openid.assoc_handle", "1234567890"),
            ("openid.signed", "signed,op_endpoint,claimed_id,identity,return_to,response_nonce,assoc_handle"),
            ("openid.sig", sig),
        ],
    )
    .unwrap();
    let path = format!("{}?{}", back.path(), back.query().unwrap());
    let res = app.clone().oneshot(Request::get(&path).body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(res.status(), StatusCode::SEE_OTHER);
    let to_web = location(&res);
    // Replaying the same callback doesn't sign in again.
    let res = app.clone().oneshot(Request::get(&path).body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(location(&res), "https://web.test/admin#error=expired");
    to_web
}

fn admin_req(method: &str, path: &str, token: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap()
}

#[tokio::test]
async fn admin_is_off_without_a_steam_id() {
    let res = offline_app().oneshot(Request::get("/v1/admin/steam/login").body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
}

#[sqlx::test(migrations = "../../migrations")]
#[ignore = "needs DATABASE_URL"]
async fn admin_sign_in(db: PgPool) {
    let steam = fake_steam().await;
    let app = app(admin_state(db, &steam));

    assert_eq!(steam_sign_in(&app, &steam, OTHER_STEAM_ID, "good").await, "https://web.test/admin#error=forbidden");
    assert_eq!(steam_sign_in(&app, &steam, ADMIN_STEAM_ID, "forged").await, "https://web.test/admin#error=invalid");
    let to_web = steam_sign_in(&app, &steam, ADMIN_STEAM_ID, "good").await;
    let token = to_web.strip_prefix("https://web.test/admin#token=").expect(&to_web).to_owned();

    let (status, _) = send(&app, admin_req("GET", "/v1/admin/session", "nope")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, body) = send(&app, admin_req("GET", "/v1/admin/session", &token)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["expires_at"].as_i64().unwrap() > now());
    assert!(!body.to_string().contains(ADMIN_STEAM_ID));

    // Preflight from the website.
    let req = Request::builder()
        .method("OPTIONS")
        .uri("/v1/admin/laps/x")
        .header("origin", "https://mulsanne.xyz")
        .header("access-control-request-method", "DELETE")
        .header("access-control-request-headers", "authorization")
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.headers()["access-control-allow-origin"], "*");

    let (status, _) = send(&app, admin_req("DELETE", "/v1/admin/session", &token)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = send(&app, admin_req("GET", "/v1/admin/session", &token)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[sqlx::test(migrations = "../../migrations")]
#[ignore = "needs DATABASE_URL"]
async fn admin_moderation(db: PgPool) {
    let steam = fake_steam().await;
    let state = admin_state(db, &steam);
    let app = app(state.clone());
    let to_web = steam_sign_in(&app, &steam, ADMIN_STEAM_ID, "good").await;
    let token = to_web.rsplit('=').next().unwrap().to_owned();

    let alice = SigningKey::from_bytes(&[50; 32]);
    let bob = SigningKey::from_bytes(&[51; 32]);
    for (key, name) in [(&alice, "Alice"), (&bob, "Rude Name")] {
        send(&app, signed(key, "POST", "/v1/users", Some(json!({ "display_name": name })), now())).await;
    }
    let t = now() - 600;
    send(&app, signed(&alice, "POST", "/v1/laps", Some(lap_json(140.0, t, false)), now())).await;
    send(&app, signed(&alice, "POST", "/v1/laps", Some(lap_json(141.0, t + 1, false)), now())).await;
    let (_, fake) = send(&app, signed(&bob, "POST", "/v1/laps", Some(lap_json(139.0, t, true)), now())).await;

    // Signed requests from the app aren't admin sessions.
    let (status, _) = send(&app, signed(&alice, "GET", "/v1/admin/laps", None, now())).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (_, boards) = send(&app, admin_req("GET", "/v1/admin/boards", &token)).await;
    assert_eq!(
        boards,
        json!([{ "track": "Spa", "car_class": "GT3", "ranked": 3, "held": 0, "drivers": 2, "best_lap": 139.0 }])
    );
    let (_, all) = send(&app, admin_req("GET", "/v1/admin/laps?track=Spa&car_class=GT3", &token)).await;
    assert_eq!(all["total"], 3);
    // The admin sees who uploaded an anonymous lap.
    assert_eq!(all["laps"][0]["driver"], "Rude Name");
    assert_eq!(all["laps"][0]["anonymous"], true);
    let (_, best) = send(&app, admin_req("GET", "/v1/admin/laps?track=Spa&car_class=GT3&best=true", &token)).await;
    assert_eq!(best["total"], 2);

    let path = format!("/v1/admin/laps/{}", fake["id"].as_str().unwrap());
    let (status, _) = send(&app, admin_req("DELETE", &path, &token)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = send(&app, admin_req("DELETE", &path, &token)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let req = Request::get("/v1/leaderboards?track=Spa&car_class=GT3").body(Body::empty()).unwrap();
    let (_, board) = send(&app, req).await;
    assert_eq!(board["total"], 1);

    let (_, users) = send(&app, admin_req("GET", "/v1/admin/users?q=rude", &token)).await;
    assert_eq!(users["total"], 1);
    let bob_id = users["users"][0]["id"].as_str().unwrap().to_owned();
    let (status, _) = send(&app, admin_req("DELETE", &format!("/v1/admin/users/{bob_id}/display_name"), &token)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, me) = send(&app, signed(&bob, "GET", "/v1/me", None, now())).await;
    assert_eq!(me["display_name"], Value::Null);

    // Live shares: one open, one ended.
    let (_, first) = send(&app, signed(&alice, "POST", "/v1/live", None, now())).await;
    send(&app, signed(&alice, "DELETE", &format!("/v1/live/{}", first["id"].as_str().unwrap()), None, now())).await;
    let (_, open) = send(&app, signed(&bob, "POST", "/v1/live", None, now())).await;
    let frame = json!({ "session": { "track": "Spa", "kind": "race" }, "player": { "vehicleName": "Ferrari #55" } });
    send(&app, signed(&bob, "PUT", &format!("/v1/live/{}/frame", open["id"].as_str().unwrap()), Some(frame), now()))
        .await;

    let (status, live) = send(&app, admin_req("GET", "/v1/admin/live", &token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(live["current"].as_array().unwrap().len(), 1);
    assert_eq!(live["current"][0]["id"], open["id"]);
    assert_eq!(live["current"][0]["track"], "Spa");
    assert_eq!(live["current"][0]["session"], "race");
    assert_eq!(live["current"][0]["car"], "Ferrari #55");
    assert_eq!(live["total"], 2);
    assert_eq!(live["history"][0]["live"], true);
    assert_eq!(live["history"][1]["live"], false);
    assert!(live["history"][1]["ended_at"].is_i64());
}

async fn named(app: &Router, seed: u8, name: &str) -> SigningKey {
    let key = SigningKey::from_bytes(&[seed; 32]);
    send(app, signed(&key, "POST", "/v1/users", Some(json!({ "display_name": name })), now())).await;
    key
}

async fn get(app: &Router, path: &str) -> (StatusCode, Value) {
    send(app, Request::get(path).body(Body::empty()).unwrap()).await
}

async fn call(app: &Router, key: &SigningKey, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
    send(app, signed(key, method, path, body, now())).await
}

/// Makes two drivers friends; returns the friendship id.
async fn befriend(app: &Router, a: &SigningKey, b: &SigningKey) -> String {
    let (status, invite) = call(app, a, "POST", "/v1/invites", None).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, friend) = call(app, b, "POST", "/v1/friends", Some(json!({ "token": invite["token"] }))).await;
    assert_eq!(status, StatusCode::OK);
    friend["id"].as_str().unwrap().to_owned()
}

fn session_json(friends: bool, link: bool) -> Value {
    let lap = |number: i32, time: f64| {
        json!({ "number": number, "lap_time": time, "s1": time * 0.3, "s2": time * 0.4, "s3": time * 0.3,
                "valid": true, "out_lap": number == 1, "in_lap": false })
    };
    json!({
        "friends": friends, "link": link,
        "session": {
            "track": "Spa", "session_type": "Race", "car": "Ferrari 499P", "car_class": "Hypercar",
            "veh_file": "50_26_FERR45066807", "started_at": now() - 7200, "position": 4, "class_position": 2, "cars": 22,
        },
        "laps": [lap(1, 150.0), lap(2, 124.5), lap(3, 123.9)],
    })
}

fn record(track: &str, car: &str, time: f64) -> Value {
    json!({ "track": track, "car": car, "car_class": "GT3", "lap_time": time, "s1": null, "s2": null, "s3": null,
            "recorded_at": now() - 600 })
}

const SESSION: &str = "7b0c1a52-3a55-4c0e-9d0f-0d5d1c1b0a01";

#[sqlx::test(migrations = "../../migrations")]
#[ignore = "needs DATABASE_URL"]
async fn invites_work_once(db: PgPool) {
    let app = app(AppState::new(db.clone()));
    let alice = named(&app, 50, "Alice").await;
    let bob = named(&app, 51, "Bob").await;
    let carol = named(&app, 52, "Carol").await;
    let accept = |token: &Value| Some(json!({ "token": token }));

    let (_, invite) = call(&app, &alice, "POST", "/v1/invites", None).await;
    let token = &invite["token"];
    // Only a hash is stored.
    let stored: Vec<Vec<u8>> =
        sqlx::query_scalar("SELECT token_hash FROM friend_invites").fetch_all(&db).await.unwrap();
    assert_ne!(stored[0], token.as_str().unwrap().as_bytes());

    // Trying your own invite doesn't use it up.
    let (status, body) = call(&app, &alice, "POST", "/v1/friends", accept(token)).await;
    assert_eq!((status, &body["code"]), (StatusCode::UNPROCESSABLE_ENTITY, &json!("own_invite")));

    let (status, friend) = call(&app, &bob, "POST", "/v1/friends", accept(token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(friend["name"], "Alice");
    let (status, _) = call(&app, &carol, "POST", "/v1/friends", accept(token)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Mutual, under the same id, and no user id anywhere.
    let (_, list) = call(&app, &alice, "GET", "/v1/friends", None).await;
    assert_eq!(list["friends"][0]["name"], "Bob");
    assert_eq!(list["friends"][0]["id"], friend["id"]);
    let users: Vec<uuid::Uuid> = sqlx::query_scalar("SELECT id FROM users").fetch_all(&db).await.unwrap();
    assert!(users.iter().all(|u| !list.to_string().contains(&u.to_string())));

    // Another invite between friends changes nothing.
    assert_eq!(befriend(&app, &bob, &alice).await, friend["id"].as_str().unwrap());

    // Cancelled and expired invites don't work.
    let (_, cancelled) = call(&app, &alice, "POST", "/v1/invites", None).await;
    let (_, list) = call(&app, &alice, "GET", "/v1/friends", None).await;
    assert_eq!(list["open_invites"], 1);
    call(&app, &alice, "DELETE", "/v1/invites", None).await;
    let (status, _) = call(&app, &carol, "POST", "/v1/friends", accept(&cancelled["token"])).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, expired) = call(&app, &alice, "POST", "/v1/invites", None).await;
    sqlx::query("UPDATE friend_invites SET expires_at = now()").execute(&db).await.unwrap();
    let (status, _) = call(&app, &carol, "POST", "/v1/friends", accept(&expired["token"])).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[sqlx::test(migrations = "../../migrations")]
#[ignore = "needs DATABASE_URL"]
async fn shared_sessions_reach_only_their_audience(db: PgPool) {
    let app = app(AppState::new(db.clone()));
    let alice = named(&app, 50, "Alice").await;
    let bob = named(&app, 51, "Bob").await;
    let carol = named(&app, 52, "Carol").await;
    let bob_id = befriend(&app, &alice, &bob).await;
    let carol_id = befriend(&app, &bob, &carol).await;
    let path = format!("/v1/sessions/{SESSION}");
    let list = format!("/v1/friends/{bob_id}/sessions");
    let detail = format!("{list}/{SESSION}");

    let (status, shared) = call(&app, &alice, "PUT", &path, Some(session_json(true, false))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(shared["link_id"], Value::Null);
    let days = (shared["expires_at"].as_i64().unwrap() - now()) as f64 / 86_400.0;
    assert!((89.9..90.1).contains(&days));

    let (_, sessions) = call(&app, &bob, "GET", &list, None).await;
    assert_eq!(sessions[0]["session"]["best_lap"], 123.9);
    assert_eq!(sessions[0]["session"]["lap_count"], 3);
    let (_, full) = call(&app, &bob, "GET", &detail, None).await;
    assert_eq!(full["laps"].as_array().unwrap().len(), 3);

    // A friend of a friend sees nothing, with either friendship's id.
    for id in [&bob_id, &carol_id] {
        let (_, body) = call(&app, &carol, "GET", &format!("/v1/friends/{id}/sessions"), None).await;
        assert!(!body.to_string().contains("Spa"), "{body}");
        let (status, _) = call(&app, &carol, "GET", &format!("/v1/friends/{id}/sessions/{SESSION}"), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
    // Nobody else can change it, take it over or stop it.
    let (status, _) = call(&app, &bob, "PUT", &path, Some(session_json(false, true))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(&app, &bob, "DELETE", &path, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Adding a link gives it its own id; sharing again keeps it.
    let (_, shared) = call(&app, &alice, "PUT", &path, Some(session_json(true, true))).await;
    let link = shared["link_id"].as_str().unwrap().to_owned();
    assert_ne!(link, SESSION.replace('-', ""));
    let (_, again) = call(&app, &alice, "PUT", &path, Some(session_json(false, true))).await;
    assert_eq!(again["link_id"], link);
    // By link only now: friends no longer list it, and it names nobody.
    let (_, sessions) = call(&app, &bob, "GET", &list, None).await;
    assert_eq!(sessions, json!([]));
    let (status, _) = call(&app, &bob, "GET", &detail, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, public) = get(&app, &format!("/v1/shared/{link}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(public["laps"].as_array().unwrap().len(), 3);
    assert!(!public.to_string().contains("Alice"));
    // The app's own id is no link.
    let (status, _) = get(&app, &format!("/v1/shared/{SESSION}")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Without the link the old one is dead, and a new one is different.
    call(&app, &alice, "PUT", &path, Some(session_json(true, false))).await;
    let (status, _) = get(&app, &format!("/v1/shared/{link}")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, shared) = call(&app, &alice, "PUT", &path, Some(session_json(true, true))).await;
    assert_ne!(shared["link_id"], link);

    let (_, mine) = call(&app, &alice, "GET", "/v1/me/sessions", None).await;
    assert_eq!((&mine[0]["id"], &mine[0]["friends"]), (&json!(SESSION), &json!(true)));

    // Expired sessions are gone at once, and later deleted.
    sqlx::query("UPDATE shared_sessions SET expires_at = now()").execute(&db).await.unwrap();
    let (_, sessions) = call(&app, &bob, "GET", &list, None).await;
    assert_eq!(sessions, json!([]));
    assert_eq!(mulsanne_server::sessions::purge(&db).await.unwrap(), 1);
}

#[sqlx::test(migrations = "../../migrations")]
#[ignore = "needs DATABASE_URL"]
async fn removing_a_friend_cuts_both_off(db: PgPool) {
    let app = app(AppState::new(db));
    let alice = named(&app, 50, "Alice").await;
    let bob = named(&app, 51, "Bob").await;
    let id = befriend(&app, &alice, &bob).await;
    call(&app, &alice, "PUT", &format!("/v1/sessions/{SESSION}"), Some(session_json(true, false))).await;
    call(&app, &alice, "PUT", "/v1/me/records", Some(json!({ "records": [record("Spa", "Ferrari", 138.0)] }))).await;

    let (status, _) = call(&app, &bob, "DELETE", &format!("/v1/friends/{id}"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    for path in ["", "/sessions", "/records"].map(|p| format!("/v1/friends/{id}{p}")).iter().skip(1) {
        let (status, _) = call(&app, &bob, "GET", path, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
    let (_, board) = call(&app, &bob, "GET", "/v1/friend-records?track=Spa&car_class=GT3", None).await;
    assert_eq!(board, json!([]));
    let (_, list) = call(&app, &alice, "GET", "/v1/friends", None).await;
    assert_eq!(list["friends"], json!([]));
}

#[sqlx::test(migrations = "../../migrations")]
#[ignore = "needs DATABASE_URL"]
async fn friend_records_and_rankings_are_separate(db: PgPool) {
    let app = app(AppState::new(db));
    let alice = named(&app, 50, "Alice").await;
    let bob = named(&app, 51, "Bob").await;
    let id = befriend(&app, &alice, &bob).await;
    let records = format!("/v1/friends/{id}/records");
    let board = "/v1/friend-records?track=Spa&car_class=GT3";

    // Ranked laps, named or anonymous, show up nowhere for friends.
    let t = now() - 600;
    call(&app, &alice, "POST", "/v1/laps", Some(lap_json(140.0, t, false))).await;
    call(&app, &alice, "POST", "/v1/laps", Some(lap_json(139.0, t + 200, true))).await;
    assert_eq!(call(&app, &bob, "GET", &records, None).await.1, json!([]));
    assert_eq!(call(&app, &bob, "GET", board, None).await.1, json!([]));

    // Records shared with friends show up nowhere in the rankings.
    let sync = json!({ "records": [record("Spa", "BMW M4 GT3", 137.0), record("Spa", "Ferrari 296 GT3", 136.0),
                                    record("Monza", "BMW M4 GT3", 106.0)] });
    let (status, _) = call(&app, &alice, "PUT", "/v1/me/records", Some(sync)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, public) = get(&app, "/v1/leaderboards?track=Spa&car_class=GT3").await;
    assert_eq!(public["total"], 1);
    assert_eq!(public["entries"][0]["lap_time"], 139.0);
    let (_, boards) = get(&app, "/v1/leaderboards/boards").await;
    assert_eq!(boards.as_array().unwrap().len(), 1, "Monza is only for friends");

    // Best car per friend on the board, everything on their page.
    let (_, entries) = call(&app, &bob, "GET", board, None).await;
    assert_eq!(entries.as_array().unwrap().len(), 1);
    assert_eq!((&entries[0]["name"], &entries[0]["lap_time"]), (&json!("Alice"), &json!(136.0)));
    assert_eq!(call(&app, &bob, "GET", &records, None).await.1.as_array().unwrap().len(), 3);

    // A slower lap doesn't replace a faster one, unless that one was removed.
    let slower = json!({ "records": [record("Spa", "Ferrari 296 GT3", 141.0)] });
    call(&app, &alice, "PUT", "/v1/me/records", Some(slower.clone())).await;
    assert_eq!(call(&app, &bob, "GET", board, None).await.1[0]["lap_time"], 136.0);
    let replace = json!({ "removed": [{ "track": "Spa", "car": "Ferrari 296 GT3" }, { "track": "Spa", "car": "BMW M4 GT3" }],
                          "records": slower["records"] });
    call(&app, &alice, "PUT", "/v1/me/records", Some(replace)).await;
    assert_eq!(call(&app, &bob, "GET", board, None).await.1[0]["lap_time"], 141.0);

    let (status, _) =
        call(&app, &alice, "PUT", "/v1/me/records", Some(json!({ "records": [record("Spa", "x", 1.0)] }))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    call(&app, &alice, "DELETE", "/v1/me/records", None).await;
    assert_eq!(call(&app, &bob, "GET", &records, None).await.1, json!([]));
    assert_eq!(get(&app, "/v1/leaderboards?track=Spa&car_class=GT3").await.1["total"], 1);
}

#[sqlx::test(migrations = "../../migrations")]
#[ignore = "needs DATABASE_URL"]
async fn friends_see_a_live_share_only_when_it_is_opened_to_them(db: PgPool) {
    let state = AppState::new(db);
    let app = app(state.clone());
    let alice = named(&app, 50, "Alice").await;
    let bob = named(&app, 51, "Bob").await;
    befriend(&app, &alice, &bob).await;
    let live = || async { call(&app, &bob, "GET", "/v1/friends", None).await.1["friends"][0]["live"].clone() };

    let (_, share) = call(&app, &alice, "POST", "/v1/live", None).await;
    let id = share["id"].as_str().unwrap();
    let path = format!("/v1/live/{id}");
    assert_eq!(live().await, Value::Null);

    let (status, _) = call(&app, &bob, "PATCH", &path, Some(json!({ "friends": true }))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(&app, &alice, "PATCH", &path, Some(json!({ "friends": true }))).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(live().await, id);
    call(&app, &alice, "PATCH", &path, Some(json!({ "friends": false }))).await;
    assert_eq!(live().await, Value::Null);

    // One that timed out in memory isn't live, whatever the table says.
    call(&app, &alice, "PATCH", &path, Some(json!({ "friends": true }))).await;
    state.live.end(id);
    assert_eq!(live().await, Value::Null);
}

#[sqlx::test(migrations = "../../migrations")]
#[ignore = "needs DATABASE_URL"]
async fn public_profiles_show_what_the_rankings_show(db: PgPool) {
    let app = app(AppState::new(db));
    let alice = named(&app, 50, "Alice").await;
    let bob = named(&app, 51, "Bob").await;
    let anonymous = register(&app, 52).await;
    let t = now() - 90_000;
    let on = |track: &str, time: f64, at: i64, anonymous: bool| {
        let mut lap = lap_json(time, at, anonymous);
        lap["track"] = json!(track);
        lap["track_length"] = json!(5000.0);
        Some(lap)
    };
    call(&app, &bob, "POST", "/v1/laps", on("Test Raceway", 90.0, t, false)).await;
    call(&app, &alice, "POST", "/v1/laps", on("Test Raceway", 91.0, t, false)).await;
    // Her best lap here is anonymous, so the slower named one stays hidden too.
    call(&app, &alice, "POST", "/v1/laps", on("Other Raceway", 81.0, t + 200, false)).await;
    call(&app, &alice, "POST", "/v1/laps", on("Other Raceway", 80.0, t + 400, true)).await;
    call(&app, &alice, "PUT", "/v1/me/records", Some(json!({ "records": [record("Secret", "x", 60.0)] }))).await;

    let board = "/v1/leaderboards?track=Test%20Raceway&car_class=GT3";
    assert!(get(&app, board).await.1["entries"][1].get("profile").is_none());
    let (status, _) = call(&app, &anonymous, "PUT", "/v1/me/profile", None).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "needs a name");

    let (_, me) = call(&app, &alice, "PUT", "/v1/me/profile", None).await;
    let id = me["profile_id"].as_str().unwrap().to_owned();
    assert_eq!(call(&app, &alice, "PUT", "/v1/me/profile", None).await.1["profile_id"], id);
    let path = format!("/v1/profiles/{id}");
    let (_, profile) = get(&app, &path).await;
    assert_eq!(profile["name"], "Alice");
    assert_eq!(profile["laps"].as_array().unwrap().len(), 1, "{profile}");
    assert_eq!((&profile["laps"][0]["rank"], &profile["laps"][0]["drivers"]), (&json!(2), &json!(2)));

    // The rankings link to it from named laps only, and show the day, not the time.
    let (_, entries) = get(&app, board).await;
    assert_eq!(entries["entries"][1]["profile"], id);
    assert_eq!(entries["entries"][1]["recorded_at"].as_i64().unwrap() % 86_400, 43_200);
    let (_, other) = get(&app, "/v1/leaderboards?track=Other%20Raceway&car_class=GT3").await;
    assert!(other["entries"][0].get("profile").is_none());

    // Clearing the name hides it; turning it off kills the link.
    call(&app, &alice, "PATCH", "/v1/me", Some(json!({ "display_name": null }))).await;
    assert_eq!(get(&app, &path).await.0, StatusCode::NOT_FOUND);
    call(&app, &alice, "PATCH", "/v1/me", Some(json!({ "display_name": "Alice" }))).await;
    assert_eq!(get(&app, &path).await.0, StatusCode::OK);
    call(&app, &alice, "DELETE", "/v1/me/profile", None).await;
    assert_eq!(get(&app, &path).await.0, StatusCode::NOT_FOUND);
    let (_, me) = call(&app, &alice, "PUT", "/v1/me/profile", None).await;
    assert_ne!(me["profile_id"], id);
}

#[sqlx::test(migrations = "../../migrations")]
#[ignore = "needs DATABASE_URL"]
async fn drivers_can_find_and_delete_everything_they_sent(db: PgPool) {
    let app = app(AppState::new(db.clone()));
    let alice = named(&app, 50, "Alice").await;
    let bob = named(&app, 51, "Bob").await;
    befriend(&app, &alice, &bob).await;
    let t = now() - 600;
    let (_, lap) = call(&app, &alice, "POST", "/v1/laps", Some(lap_json(140.0, t, true))).await;
    call(&app, &bob, "POST", "/v1/laps", Some(lap_json(141.0, t, false))).await;

    let (_, mine) = call(&app, &alice, "GET", "/v1/me/laps?limit=50", None).await;
    assert_eq!(mine["total"], 1);
    assert_eq!((&mine["laps"][0]["id"], &mine["laps"][0]["recorded_at"]), (&lap["id"], &json!(t)));

    call(&app, &alice, "PUT", &format!("/v1/sessions/{SESSION}"), Some(session_json(true, true))).await;
    call(&app, &alice, "PUT", "/v1/me/records", Some(json!({ "records": [record("Spa", "x", 138.0)] }))).await;
    call(&app, &alice, "POST", "/v1/invites", None).await;
    call(&app, &alice, "POST", "/v1/live", None).await;
    call(&app, &alice, "DELETE", "/v1/me", None).await;
    for table in ["friendships", "friend_invites", "shared_sessions", "friend_records", "live_shares"] {
        let left: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {table}")).fetch_one(&db).await.unwrap();
        assert_eq!(left, 0, "{table}");
    }
    let laps: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM laps").fetch_one(&db).await.unwrap();
    assert_eq!(laps, 1, "only Bob's");
}
