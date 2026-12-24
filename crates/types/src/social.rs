//! Friends, shared sessions, friends' records and public profiles.

use serde::{Deserialize, Serialize};

/// Response to `POST /v1/invites`. The app turns the token into a link
/// (`https://mulsanne.xyz/friend#<token>`); it works once.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InviteCreated {
    pub token: String,
    /// Unix seconds.
    pub expires_at: i64,
}

/// `POST /v1/friends`: accepts an invite.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AcceptInvite {
    pub token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Friend {
    /// Id of the friendship, not of the driver.
    pub id: String,
    /// `None` when they have no display name.
    pub name: Option<String>,
    /// Sessions and records they share with friends.
    pub sessions: i64,
    pub records: i64,
    /// Live share they opened to friends; watched like any other share.
    pub live: Option<String>,
}

/// `GET /v1/friends`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Friends {
    pub friends: Vec<Friend>,
    /// Invites nobody has used yet.
    pub open_invites: i64,
}

/// `PATCH /v1/live/{id}`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateLiveShare {
    pub friends: bool,
}

/// What a session looks like in a list. Names nobody: neither the driver's
/// in-game name nor the others in the session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionSummary {
    pub track: String,
    pub session_type: String,
    pub car: String,
    pub car_class: String,
    /// The livery's `.VEH` file name, or empty when unknown.
    #[serde(default)]
    pub veh_file: String,
    /// Unix seconds.
    pub started_at: i64,
    /// The driver's finishing position, when the app saved the results.
    #[serde(default)]
    pub position: Option<i32>,
    #[serde(default)]
    pub class_position: Option<i32>,
    /// Cars in the results.
    #[serde(default)]
    pub cars: Option<i32>,
    /// Filled in by the server.
    #[serde(default)]
    pub lap_count: i64,
    #[serde(default)]
    pub best_lap: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SharedLap {
    pub number: i32,
    pub lap_time: f64,
    pub s1: Option<f64>,
    pub s2: Option<f64>,
    pub s3: Option<f64>,
    pub valid: bool,
    pub out_lap: bool,
    pub in_lap: bool,
}

impl SharedLap {
    /// Counts towards the best lap.
    pub fn clean(&self) -> bool {
        self.valid && !self.out_lap && !self.in_lap
    }
}

/// `PUT /v1/sessions/{id}`: shares a session, or changes who can see it. At
/// least one of `friends` and `link` must be set; `DELETE` stops sharing.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShareSession {
    pub friends: bool,
    pub link: bool,
    pub session: SessionSummary,
    pub laps: Vec<SharedLap>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionShared {
    /// Opens at `https://mulsanne.xyz/session#<link_id>`.
    pub link_id: Option<String>,
    /// Unix seconds; the server deletes its copy then.
    pub expires_at: i64,
}

/// One of the driver's own shared sessions (`GET /v1/me/sessions`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MySession {
    pub id: String,
    pub friends: bool,
    pub link_id: Option<String>,
    pub expires_at: i64,
    pub session: SessionSummary,
}

/// One of the driver's own ranked or held laps (`GET /v1/me/laps`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MyLap {
    pub id: String,
    pub track: String,
    pub car: String,
    pub car_class: String,
    pub session_type: String,
    pub lap_time: f64,
    pub anonymous: bool,
    pub status: super::LapStatus,
    pub has_trace: bool,
    /// Unix seconds.
    pub recorded_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MyLaps {
    pub laps: Vec<MyLap>,
    pub total: i64,
}

/// A session in a friend's list (`GET /v1/friends/{id}/sessions`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FriendSession {
    pub id: String,
    pub session: SessionSummary,
}

/// A session with its laps, for friends and for the public link.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionDetail {
    pub session: SessionSummary,
    pub laps: Vec<SharedLap>,
}

/// A best lap shared with friends.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FriendRecord {
    pub track: String,
    pub car: String,
    pub car_class: String,
    #[serde(default)]
    pub veh_file: String,
    pub lap_time: f64,
    pub s1: Option<f64>,
    pub s2: Option<f64>,
    pub s3: Option<f64>,
    /// Unix seconds; only the day is kept.
    pub recorded_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordKey {
    pub track: String,
    pub car: String,
}

/// `PUT /v1/me/records`: what changed since the last sync. `removed` goes
/// first; then each record replaces a slower one for its track and car.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SyncRecords {
    #[serde(default)]
    pub removed: Vec<RecordKey>,
    #[serde(default)]
    pub records: Vec<FriendRecord>,
}

/// `GET /v1/friend-records`: friends' best laps on one track and class.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FriendBoardEntry {
    /// Friendship id.
    pub friend: String,
    pub name: Option<String>,
    #[serde(flatten)]
    pub record: FriendRecord,
}

/// `GET /v1/profiles/{id}`: what the rankings show under this driver's name.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Profile {
    pub name: String,
    pub laps: Vec<ProfileLap>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileLap {
    pub track: String,
    pub car_class: String,
    pub car: String,
    pub vehicle_name: String,
    pub lap_time: f64,
    pub rank: i64,
    /// Drivers on the board.
    pub drivers: i64,
    /// Unix seconds; noon UTC of the day it was driven.
    pub recorded_at: i64,
}
