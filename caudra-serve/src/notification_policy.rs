//! How each signed-in device wants its notifications: quiet hours in its
//! own time zone, when only asks for permission or an answer come through,
//! how a finished turn reaches it, and which sessions it mutes or snoozes.
//! The policy is kept beside the device's seen marks in
//! [`crate::device_sessions`], so it survives a restart and goes with a
//! sign-out. A muted or snoozed session still lists as it would.
//!
//! - `GET /api/devices/self/notifications` answers `{"quiet_hours",
//!   "completions", "sessions": [{"node", "session", "muted",
//!   "snoozed_until"}]}`: `quiet_hours` null or `{"start", "end",
//!   "time_zone"}`, in minutes after midnight and an IANA zone name;
//!   `completions` one of `sound`, `silent` or `digest`; each session the
//!   device mutes or snoozes, `snoozed_until` in Unix milliseconds.
//! - `PUT /api/devices/self/notifications` takes `{"quiet_hours",
//!   "completions"}` and answers it back: 400 with why it was refused.
//! - `PUT /api/devices/self/notifications/{node}/{session}` takes
//!   `{"muted", "snoozed_until"}` and answers the session's entry: 404 for a
//!   session id that cannot be one, 400 for a node id too long to be one.
//!   A snooze in the past and `false` clear the setting.
//!
//! Only a device may call them.

use std::sync::Arc;

use axum::extract::rejection::JsonRejection;
use axum::extract::{Path as RoutePath, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, put};
use axum::{Extension, Json, Router};
use caudra_storage::id::{Node, SessionId, canonical_id};
use http::StatusCode;
use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::{AmbiguousOffset, TimeZone};
use serde::{Deserialize, Serialize};
use tokio::task::JoinError;

use crate::auth::Principal;
use crate::device_sessions::{MAX_NODE_BYTES, MarksRefusal, NOT_A_NODE, NOT_A_SESSION, SIGNED_OUT};
use crate::devices::{DeviceId, off_workers};
use crate::lifetime::Lifetime;
use crate::routes::AppState;

pub(crate) const NOTIFICATIONS_PATH: &str = "/api/devices/self/notifications";
pub(crate) const SESSION_NOTIFICATIONS_PATH: &str =
    "/api/devices/self/notifications/{node}/{session}";
const MINUTES_PER_DAY: u16 = 24 * 60;
const MINUTES_PER_HOUR: u16 = 60;
const MAX_TIME_ZONE_BYTES: usize = 64;
pub(crate) const NOT_A_DEVICE: &str =
    "Only a signed-in device keeps notification settings. Sign in from the app first\n";
pub(crate) const UNREADABLE_POLICY: &str = "Send a JSON object with quiet_hours (null, or start and end in minutes after midnight and a time_zone) and completions (sound, silent, or digest)\n";
pub(crate) const NOT_QUIET_HOURS: &str =
    "Quiet hours need a start and an end that differ, each a minute of the day from 0 to 1439\n";
pub(crate) const UNKNOWN_TIME_ZONE: &str = "The server does not know that time zone\n";
pub(crate) const UNREADABLE_SETTING: &str =
    "Send a JSON object with muted (true or false) and snoozed_until (Unix milliseconds or null)\n";
const NOT_SAVED: &str = "The notification settings could not be saved. The server's log says why\n";
pub(crate) const TOO_MANY_SILENCED: &str = "This device mutes or snoozes as many sessions as the server keeps. Turn notifications back on for one of them first\n";

/// The hours of each day, in the device's time zone, when only asks come
/// through. They span midnight when `end` comes before `start`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct QuietHours {
    /// Minutes after midnight.
    pub start: u16,
    /// Minutes after midnight.
    pub end: u16,
    pub time_zone: String,
}

impl QuietHours {
    fn check(&self) -> Result<(), &'static str> {
        if self.start == self.end || self.start >= MINUTES_PER_DAY || self.end >= MINUTES_PER_DAY {
            return Err(NOT_QUIET_HOURS);
        }
        if self.time_zone.len() > MAX_TIME_ZONE_BYTES || TimeZone::get(&self.time_zone).is_err() {
            return Err(UNKNOWN_TIME_ZONE);
        }
        Ok(())
    }

    /// When the quiet hours that hold `now` end, or none outside them.
    pub(crate) fn end_if_within(&self, now: Timestamp) -> Option<Timestamp> {
        let zone = TimeZone::get(&self.time_zone)
            .inspect_err(|error| tracing::warn!(time_zone = %self.time_zone, %error, "quiet hours name a time zone the server no longer knows"))
            .ok()?;
        let local = now.to_zoned_datetime(zone.clone());
        let minute = u16::try_from(local.hour()).ok()? * MINUTES_PER_HOUR
            + u16::try_from(local.minute()).ok()?;
        let within = if self.start < self.end {
            (self.start..self.end).contains(&minute)
        } else {
            minute >= self.start || minute < self.end
        };
        if !within {
            return None;
        }
        let today = local.date();
        self.end_on(&zone, today, now)
            .or_else(|| self.end_on(&zone, today.tomorrow().ok()?, now))
    }

    /// The first instant after `now` that the clock in `zone` reads `end`
    /// on `date`: the second pass when the clocks fall back over it, and
    /// the moment they jump when they spring past it.
    fn end_on(&self, zone: &TimeZone, date: Date, now: Timestamp) -> Option<Timestamp> {
        let hour = i8::try_from(self.end / MINUTES_PER_HOUR).ok()?;
        let minute = i8::try_from(self.end % MINUTES_PER_HOUR).ok()?;
        let clock = date.at(hour, minute, 0, 0);
        let instants = match zone.to_ambiguous_timestamp(clock).offset() {
            AmbiguousOffset::Unambiguous { offset } => [offset.to_timestamp(clock).ok(), None],
            AmbiguousOffset::Fold { before, after } => [
                before.to_timestamp(clock).ok(),
                after.to_timestamp(clock).ok(),
            ],
            AmbiguousOffset::Gap { before, .. } => [
                zone.preceding(before.to_timestamp(clock).ok()?)
                    .next()
                    .map(|transition| transition.timestamp()),
                None,
            ],
        };
        instants
            .into_iter()
            .flatten()
            .find(|instant| *instant > now)
    }
}

/// How a finished turn reaches the device.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Completions {
    /// An alert as any other.
    #[default]
    Sound,
    /// An alert without sound or a heads-up banner.
    Silent,
    /// One summary of the turns that finished, a while after the first.
    Digest,
}

/// A device's own notification settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DevicePolicy {
    #[serde(default)]
    pub quiet_hours: Option<QuietHours>,
    #[serde(default)]
    pub completions: Completions,
}

impl DevicePolicy {
    pub(crate) fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// When the quiet hours holding `now` end, or none outside them.
    pub(crate) fn quiet_until(&self, now: Timestamp) -> Option<Timestamp> {
        self.quiet_hours.as_ref()?.end_if_within(now)
    }
}

/// What a device set for one session's notifications.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SessionPolicy {
    pub muted: bool,
    pub snoozed_until: Option<Timestamp>,
}

impl SessionPolicy {
    /// Whether the session's notifications stay away at `now`.
    pub(crate) fn holds(&self, now: Timestamp) -> bool {
        self.muted || self.snoozed_until.is_some_and(|until| until > now)
    }
}

#[derive(Deserialize)]
struct SessionSetting {
    #[serde(default)]
    muted: bool,
    /// Unix milliseconds.
    #[serde(default)]
    snoozed_until: Option<i64>,
}

#[derive(Serialize)]
struct SessionEntry {
    node: String,
    session: SessionId,
    muted: bool,
    snoozed_until: Option<i64>,
}

impl SessionEntry {
    fn new(node: String, session: SessionId, setting: SessionPolicy) -> Self {
        Self {
            node,
            session,
            muted: setting.muted,
            snoozed_until: setting.snoozed_until.map(Timestamp::as_millisecond),
        }
    }
}

#[derive(Serialize)]
struct NotificationsReply {
    #[serde(flatten)]
    policy: DevicePolicy,
    sessions: Vec<SessionEntry>,
}

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(NOTIFICATIONS_PATH, get(notifications).put(set_policy))
        .route(SESSION_NOTIFICATIONS_PATH, put(set_session))
}

fn device(principal: Principal) -> Result<DeviceId, (StatusCode, &'static str)> {
    match principal {
        Principal::Device(id) => Ok(id),
        Principal::Cli | Principal::Hub(_) => Err((StatusCode::FORBIDDEN, NOT_A_DEVICE)),
    }
}

async fn notifications(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
) -> Response {
    let id = match device(principal) {
        Ok(id) => id,
        Err(refusal) => return refusal.into_response(),
    };
    let (policy, sessions) = state.device_sessions.notifications(&id, Timestamp::now());
    Json(NotificationsReply {
        policy,
        sessions: sessions
            .into_iter()
            .map(|(node, session, setting)| SessionEntry::new(node, session, setting))
            .collect(),
    })
    .into_response()
}

async fn set_policy(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    Extension(lifetime): Extension<Lifetime>,
    policy: Result<Json<DevicePolicy>, JsonRejection>,
) -> Response {
    let id = match device(principal) {
        Ok(id) => id,
        Err(refusal) => return refusal.into_response(),
    };
    let Ok(Json(policy)) = policy else {
        return (StatusCode::BAD_REQUEST, UNREADABLE_POLICY).into_response();
    };
    if let Some(Err(refusal)) = policy.quiet_hours.as_ref().map(QuietHours::check) {
        return (StatusCode::BAD_REQUEST, refusal).into_response();
    }
    let kept = policy.clone();
    let now = Timestamp::now();
    saved(
        off_workers(&lifetime, move || {
            let devices = state.auth.devices();
            state.device_sessions.set_policy(id, kept, now, |device| {
                devices.signed_in_at(device, now).is_some()
            })
        })
        .await,
        Json(policy),
    )
}

async fn set_session(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    Extension(lifetime): Extension<Lifetime>,
    RoutePath((node, session)): RoutePath<(String, String)>,
    setting: Result<Json<SessionSetting>, JsonRejection>,
) -> Response {
    let node = canonical_id::<Node>(&node);
    let id = match device(principal) {
        Ok(id) => id,
        Err(refusal) => return refusal.into_response(),
    };
    let Ok(session) = session.parse::<SessionId>() else {
        return (StatusCode::NOT_FOUND, NOT_A_SESSION).into_response();
    };
    if node.is_empty() || node.len() > MAX_NODE_BYTES {
        return (StatusCode::BAD_REQUEST, NOT_A_NODE).into_response();
    }
    let now = Timestamp::now();
    let Some(setting) = setting.ok().and_then(|Json(setting)| {
        let snoozed_until = setting
            .snoozed_until
            .map(Timestamp::from_millisecond)
            .transpose()
            .ok()?
            .filter(|until| *until > now);
        Some(SessionPolicy {
            muted: setting.muted,
            snoozed_until,
        })
    }) else {
        return (StatusCode::BAD_REQUEST, UNREADABLE_SETTING).into_response();
    };
    let entry = SessionEntry::new(node.clone(), session, setting);
    saved(
        off_workers(&lifetime, move || {
            let devices = state.auth.devices();
            state
                .device_sessions
                .set_session(id, node, session, setting, now, |device| {
                    devices.signed_in_at(device, now).is_some()
                })
        })
        .await,
        Json(entry),
    )
}

fn saved(
    outcome: Result<Result<(), MarksRefusal>, JoinError>,
    reply: impl IntoResponse,
) -> Response {
    match outcome {
        Ok(Ok(())) => reply.into_response(),
        Ok(Err(MarksRefusal::SignedOut)) => (StatusCode::UNAUTHORIZED, SIGNED_OUT).into_response(),
        Ok(Err(MarksRefusal::TooManySilenced)) => {
            (StatusCode::CONFLICT, TOO_MANY_SILENCED).into_response()
        }
        Ok(Err(error)) => {
            tracing::error!(%error, "could not save notification settings");
            (StatusCode::INTERNAL_SERVER_ERROR, NOT_SAVED).into_response()
        }
        Err(error) => {
            tracing::error!(%error, "saving notification settings did not finish");
            (StatusCode::INTERNAL_SERVER_ERROR, NOT_SAVED).into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use caudra_storage::id::SessionId;
    use http::{Method, StatusCode};
    use jiff::{SignedDuration, Timestamp};
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{
        DevicePolicy, NOT_A_DEVICE, NOT_QUIET_HOURS, NOTIFICATIONS_PATH, QuietHours,
        SESSION_NOTIFICATIONS_PATH, SessionPolicy, UNKNOWN_TIME_ZONE, UNREADABLE_POLICY,
        UNREADABLE_SETTING,
    };
    use crate::node::SELF_NODE;
    use crate::test_server::TestServer;

    const BERLIN: &str = "Europe/Berlin";
    const UTC: &str = "UTC";
    const NOT_A_ZONE: &str = "Mars/Olympus";
    const NODE_PLACEHOLDER: &str = "{node}";
    const SESSION_PLACEHOLDER: &str = "{session}";
    const SESSIONS_FIELD: &str = "sessions";
    const SESSION_FIELD: &str = "session";
    const MUTED_FIELD: &str = "muted";
    const SNOOZED_FIELD: &str = "snoozed_until";
    const QUIET_FIELD: &str = "quiet_hours";
    const COMPLETIONS_FIELD: &str = "completions";
    const DIGEST: &str = "digest";
    const SOUND: &str = "sound";
    const NIGHT_START: u16 = 22 * 60;
    const EVENING_START: u16 = 20 * 60;
    const SPRING_NIGHT_END: u16 = 3 * 60;
    const MORNING: u16 = 7 * 60;
    const LUNCH_START: u16 = 12 * 60;
    const LUNCH_END: u16 = 13 * 60;
    const LAST_MINUTE: u16 = 24 * 60 - 1;
    const DAY: u16 = 24 * 60;
    const HOUR_MILLIS: i64 = 60 * 60 * 1000;
    /// 2026-11-19 20:00 UTC, a Thursday: 21:00 in Berlin.
    const EVENING: &str = "2026-11-19T20:00:00Z";
    /// 2026-03-29 00:30 UTC: Berlin's clocks move from 02:00 to 03:00 at 01:00 UTC.
    const SPRING_NIGHT: &str = "2026-03-29T00:30:00Z";
    const NEW_YORK: &str = "America/New_York";
    /// Within the hour Berlin's clocks fall back over on 2026-10-25.
    const BERLIN_REPEATED_END: u16 = 2 * 60 + 45;
    /// Within the hour New York's clocks fall back over on 2026-11-01.
    const NEW_YORK_REPEATED_END: u16 = 60 + 45;
    /// Within the hour Berlin's clocks skip on 2026-03-29.
    const BERLIN_SKIPPED_END: u16 = 2 * 60 + 30;

    fn at(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    fn quiet(start: u16, end: u16, zone: &str) -> QuietHours {
        QuietHours {
            start,
            end,
            time_zone: zone.to_owned(),
        }
    }

    fn session_path(session: SessionId) -> String {
        SESSION_NOTIFICATIONS_PATH
            .replace(NODE_PLACEHOLDER, SELF_NODE)
            .replace(SESSION_PLACEHOLDER, &session.to_string())
    }

    fn put(server: &TestServer, token: &str, path: &str, body: &Value) -> (StatusCode, String) {
        let reply = server.send(Method::PUT, path, |request| {
            request.bearer_auth(token).json(body)
        });
        (reply.status, reply.body)
    }

    fn listed(server: &TestServer, token: &str) -> Value {
        let reply = server.send(Method::GET, NOTIFICATIONS_PATH, |request| {
            request.bearer_auth(token)
        });
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        serde_json::from_str(&reply.body).unwrap()
    }

    #[test_case(quiet(NIGHT_START, MORNING, BERLIN), EVENING, None ; "before_the_night_starts")]
    #[test_case(quiet(EVENING_START, MORNING, BERLIN), EVENING, Some("2026-11-20T06:00:00Z") ; "overnight_ends_tomorrow")]
    #[test_case(quiet(0, MORNING, BERLIN), "2026-11-19T23:30:00Z", Some("2026-11-20T06:00:00Z") ; "after_midnight_ends_today")]
    #[test_case(quiet(LUNCH_START, LUNCH_END, UTC), "2026-11-19T12:59:00Z", Some("2026-11-19T13:00:00Z") ; "within_a_daytime_span")]
    #[test_case(quiet(LUNCH_START, LUNCH_END, UTC), "2026-11-19T13:00:00Z", None ; "the_end_is_not_quiet")]
    #[test_case(quiet(0, SPRING_NIGHT_END, BERLIN), SPRING_NIGHT, Some("2026-03-29T01:00:00Z") ; "ends_on_the_clock_after_a_spring_change")]
    #[test_case(quiet(0, BERLIN_SKIPPED_END, BERLIN), SPRING_NIGHT, Some("2026-03-29T01:00:00Z") ; "an_end_in_the_skipped_hour_ends_at_the_jump")]
    #[test_case(quiet(0, BERLIN_REPEATED_END, BERLIN), "2026-10-25T00:30:00Z", Some("2026-10-25T00:45:00Z") ; "berlin_first_pass_of_the_repeated_hour")]
    #[test_case(quiet(0, BERLIN_REPEATED_END, BERLIN), "2026-10-25T01:30:00Z", Some("2026-10-25T01:45:00Z") ; "berlin_second_pass_of_the_repeated_hour")]
    #[test_case(quiet(0, NEW_YORK_REPEATED_END, NEW_YORK), "2026-11-01T05:30:00Z", Some("2026-11-01T05:45:00Z") ; "new_york_first_pass_of_the_repeated_hour")]
    #[test_case(quiet(0, NEW_YORK_REPEATED_END, NEW_YORK), "2026-11-01T06:30:00Z", Some("2026-11-01T06:45:00Z") ; "new_york_second_pass_of_the_repeated_hour")]
    fn quiet_hours_end_in_the_device_time_zone(hours: QuietHours, now: &str, end: Option<&str>) {
        assert_eq!(hours.end_if_within(at(now)), end.map(at));
    }

    #[test_case(quiet(MORNING, MORNING, UTC), NOT_QUIET_HOURS ; "empty")]
    #[test_case(quiet(DAY, MORNING, UTC), NOT_QUIET_HOURS ; "past_the_day")]
    #[test_case(quiet(0, LAST_MINUTE, NOT_A_ZONE), UNKNOWN_TIME_ZONE ; "unknown_zone")]
    fn quiet_hours_are_checked(hours: QuietHours, refusal: &str) {
        assert_eq!(hours.check(), Err(refusal));
    }

    #[test_case(SessionPolicy { muted: true, snoozed_until: None }, true ; "muted")]
    #[test_case(SessionPolicy { muted: false, snoozed_until: Some(at(EVENING)) }, false ; "snooze_over")]
    #[test_case(SessionPolicy { muted: false, snoozed_until: Some(at(EVENING) + SignedDuration::from_secs(1)) }, true ; "snoozed")]
    fn a_snooze_holds_until_it_ends(setting: SessionPolicy, holds: bool) {
        assert_eq!(setting.holds(at(EVENING)), holds);
    }

    #[test]
    fn the_policy_survives_a_restart() {
        let server = TestServer::start();
        let token = server.device_token();
        let session = SessionId::generate();
        let policy = json!({QUIET_FIELD: {"start": NIGHT_START, "end": MORNING, "time_zone": BERLIN}, COMPLETIONS_FIELD: DIGEST});
        let until = Timestamp::now().as_millisecond() + HOUR_MILLIS;
        let (status, body) = put(&server, &token, NOTIFICATIONS_PATH, &policy);
        assert_eq!(status, StatusCode::OK, "{body}");
        let (status, body) = put(
            &server,
            &token,
            &session_path(session),
            &json!({SNOOZED_FIELD: until}),
        );
        assert_eq!(status, StatusCode::OK, "{body}");

        let server = server.restart();

        let listed = listed(&server, &token);
        assert_eq!(listed[QUIET_FIELD], policy[QUIET_FIELD]);
        assert_eq!(listed[COMPLETIONS_FIELD], DIGEST);
        assert_eq!(
            listed[SESSIONS_FIELD],
            json!([{"node": SELF_NODE, SESSION_FIELD: session.to_string(), MUTED_FIELD: false, SNOOZED_FIELD: until}])
        );
    }

    #[test]
    fn a_cleared_setting_lists_no_more() {
        let server = TestServer::start();
        let token = server.device_token();
        let session = SessionId::generate();
        let path = session_path(session);
        put(&server, &token, &path, &json!({MUTED_FIELD: true}));

        let (status, _) = put(&server, &token, &path, &json!({MUTED_FIELD: false}));

        assert_eq!(status, StatusCode::OK);
        assert_eq!(listed(&server, &token)[SESSIONS_FIELD], json!([]));
    }

    #[test]
    fn a_device_reads_only_its_own_policy() {
        let server = TestServer::start();
        let phone = server.device_token();
        let browser = server.device_token();
        put(
            &server,
            &phone,
            NOTIFICATIONS_PATH,
            &json!({COMPLETIONS_FIELD: DIGEST}),
        );

        assert_eq!(listed(&server, &browser)[COMPLETIONS_FIELD], SOUND);
        assert_eq!(listed(&server, &phone)[COMPLETIONS_FIELD], DIGEST);
    }

    #[test_case(NOTIFICATIONS_PATH, json!({QUIET_FIELD: {"start": MORNING, "end": MORNING, "time_zone": UTC}}), NOT_QUIET_HOURS ; "empty_quiet_hours")]
    #[test_case(NOTIFICATIONS_PATH, json!({QUIET_FIELD: {"start": 0, "end": MORNING, "time_zone": NOT_A_ZONE}}), UNKNOWN_TIME_ZONE ; "unknown_zone")]
    #[test_case(NOTIFICATIONS_PATH, json!({COMPLETIONS_FIELD: "loud"}), UNREADABLE_POLICY ; "unknown_completions")]
    #[test_case(&session_path(SessionId::generate()), json!({MUTED_FIELD: "yes"}), UNREADABLE_SETTING ; "unreadable_setting")]
    #[test_case(&session_path(SessionId::generate()), json!({SNOOZED_FIELD: i64::MAX}), UNREADABLE_SETTING ; "snooze_past_time")]
    fn unreadable_settings_are_refused(path: &str, body: Value, refusal: &str) {
        let server = TestServer::start();
        let token = server.device_token();

        let (status, said) = put(&server, &token, path, &body);

        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(said, refusal);
    }

    #[test_case(Method::GET, NOTIFICATIONS_PATH.to_owned() ; "list")]
    #[test_case(Method::PUT, NOTIFICATIONS_PATH.to_owned() ; "policy")]
    #[test_case(Method::PUT, session_path(SessionId::generate()) ; "session")]
    fn only_a_device_keeps_notification_settings(method: Method, path: String) {
        let server = TestServer::start();
        let secret = server.server.secret().expose().to_owned();

        let reply = server.send(method, &path, |request| {
            request.bearer_auth(secret).json(&DevicePolicy::default())
        });

        assert_eq!(reply.status, StatusCode::FORBIDDEN);
        assert_eq!(reply.body, NOT_A_DEVICE);
    }
}
