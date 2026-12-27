#[cfg(unix)]
use std::fs::Permissions;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use caudra_apps::bindings::{Holder, session_binding};
use caudra_apps::health::{McpGoneCause, NEEDS_SETUP, Reason};
use caudra_apps::host::{NO_MESSAGES, NO_NOTIFICATIONS};
use caudra_apps::meta::AppMeta;
use caudra_apps::notify::MAX_NOTIFICATIONS;
use caudra_apps::sessions::{
    COMMISSION_WHILE_FINISHING, MAX_MESSAGES, MESSAGE_UNKNOWN, TOO_MANY_MESSAGES, UNBOUND_TARGET,
};
use caudra_apps::testing::TEST_NOW_MS;
use caudra_apps::triggers::{
    BEHIND, LIMITED, MAX_HOLD, MISSED_WHILE_PAUSED, NO_FINISHED_HANDLER, PAUSED, Preflight,
    REDEFINED, SKIPPED, TRIGGER_GONE, definition,
};
use caudra_apps::webhook::{
    Delivery, HUB_SIGNATURE_HEADER, SIGNATURE_HEADER, TIMESTAMP_HEADER, caudra_signature,
    hub_signature,
};
use caudra_apps::{
    AppHost, AppLimits, Apps, Bundle, COMMISSION_FINISHED, Caller, CommissionFailure,
    CommissionOutcome, CommissionRequest, ErrorKind, FailureKind, Fired, HostFailure, HttpAnswer,
    InvokeError, MAX_REPLY_BYTES, MessageRequest, NotifyRequest, OutboundRequest, Received, Reply,
    Revision, Secret, StoreError, ToolSpec, TriggerPolicy, Unreceived,
};
use caudra_storage::StateDir;
use caudra_storage::apps::{
    AppBinding, NewOccurrence, OccurrenceKind, OccurrenceStatus, Principal, RunStatus,
};
use caudra_storage::private_file::PrivateFileError;
use caudra_storage::sessions::SessionDatabase;
use serde_json::{Value, json};
use tempfile::TempDir;
use test_case::test_case;

#[cfg(unix)]
const OWNER_ONLY: u32 = 0o700;
const APP: &str = "ticker";
const APP_SOURCE: &str = "app.ts";
const HOURLY: &str = "hourly";
const PUSHED: &str = "pushed";
const HOOK_SECRET: &str = "HOOK_SECRET";
const SECRET_VALUE: &[u8] = b"hook-secret-value";
const HOLDER: &str = "serve-test";
const OTHER_HOLDER: &str = "serve-other";
const CATCH_UP: u32 = 1;
const RUNS_PER_HOUR: u32 = 60;
const SIGNED: &str = "signed";
const METHOD: &str = "POST";
const SIGNED_PATH: &str = "/apps/webhooks/ticker/signed";
const MS_PER_SECOND: u64 = 1_000;
const HOUR_MS: u64 = 3_600_000;
const PAGE: usize = 100;
const CWD: &str = "/srv/work";
const ROOT: &str = "/srv";
const SESSION_PREFIX: &str = "session-";
const TARGET: &str = "@peer_ci-watch";
const BOUND_SESSION: &str = "01j2jxsb4pex5vsjsg42ctg1c0";
const BOUND_TITLE: &str = "Watch CI";
const MESSAGE_TEXT: &str = "main is green again";
const QUEUED: &str = "queued";
const BODY: &[u8] = br#"{"ref":"refs/heads/main"}"#;
const RECORDED_ONCE: &str = "a pass over the same instant must record nothing new";
const RECEIPT: &str = "the occurrence must settle with the run's own status and state";
const DENIED: &str = "a rule of the user's denies apps.ticker.on_hourly";
const REFUSED_RUN: &str =
    "a denied handler must leave a refused run that says why and change nothing";
const GONE: &str = "an occurrence whose trigger was published away must be skipped, not run";
const NOT_BEFORE_ACTIVATION: &str =
    "a schedule rolled back to must not catch up what fell due before it became active again";
const ROTATED: &str = "a delivery its trigger's old definition admitted must not run";
const LOST: &str = "an occurrence another holder leased must run nothing and settle nothing";
const PUBLISH_WAITS: &str = "no publish may land while a run's start reads the active revision";
const SESSION: &str = "01j2jxsb4pex5vsjsg42ctg1bz";
const REPLY_TEXT: &str = "Reproduced the crash; the fix is in src/parse.rs.";
const ONCE: &str = "a commission's end must run its handler once";
const NOTHING_WHILE_PAUSED: &str = "a paused schedule must record nothing";
const NO_CATCH_UP: &str =
    "a resumed schedule must record the latest instant it missed as skipped and run none of them";
const TRIGGER_COUNT: usize = 3;
const MISSING_TRIGGER: &str = "missing";
const MCP_ROLE: &str = "tracker";
const MCP_SERVER: &str = "linear";
const SETUP_DETAIL: &str = "mcp role tracker: server linear is disabled";
const WAITS: &str = "a delivery whose dependency does not hold must wait, leased, without running";

const SOURCE: &str = r#"export const meta = {
  name: "ticker",
  description: "Counts its schedule and webhook occurrences.",
  tools: {
    count: { description: "Reads the count.", input: { type: "object" }, read_only: true },
    ask: { description: "Tries to open a session from a tool.", input: { type: "object" } },
    tell: { description: "Tries to message a session from a tool.", input: { type: "object" } },
    finished: { description: "Reads the last finished event.", input: { type: "object" }, read_only: true },
  },
  triggers: {
    hourly: { schedule: { cron: "0 * * * *", timezone: "UTC" } },
    pushed: { webhook: { secret: "HOOK_SECRET", scheme: "github" } },
    signed: { webhook: { secret: "HOOK_SECRET" } },
  },
  uses: { sessions: { cwd: ["/srv"], message: ["@ci-watch"] }, notify: true },
};

export async function count(_input: {}, ctx: AppContext) {
  return (await ctx.state.get<number>("count")) ?? 0;
}

export async function ask(_input: {}, ctx: AppContext) {
  return await ctx.sessions.commission("Look at this.", { cwd: "/srv/work" });
}

export async function tell(_input: {}, ctx: AppContext) {
  return await ctx.sessions.message("@ci-watch", "Look at this.");
}

export async function finished(_input: {}, ctx: AppContext) {
  return (await ctx.state.get("finished")) ?? null;
}

export async function on_hourly(event: ScheduleEvent, ctx: AppContext) {
  await ctx.state.put("count", ((await ctx.state.get<number>("count")) ?? 0) + 1);
  await ctx.state.put("last", event.scheduled_for);
}

export async function on_commission_finished(event: CommissionFinishedEvent, ctx: AppContext) {
  await ctx.state.put("finished", event);
}

export async function on_signed(event: WebhookEvent, ctx: AppContext) {
  await ctx.state.put("signed", event.body);
}

export async function on_pushed(event: WebhookEvent, ctx: AppContext) {
  if (event.body.to) {
    let told = { status: "unsent" };
    for (let sent = 0; sent < (event.body.times ?? 1); sent++) {
      told = await ctx.sessions.message(event.body.to, event.body.text);
    }
    await ctx.state.put("told", told.status);
    return told;
  }
  if (event.body.notify) {
    const pushed: string[] = [];
    for (let sent = 1; sent <= event.body.notify; sent++) {
      pushed.push((await ctx.notify(event.body.text, { title: `#${sent}` })).status);
    }
    return pushed;
  }
  await ctx.state.put("pushed", event.body);
  const sessions: { session: string }[] = [];
  for (let opened = 0; opened < (event.body.sessions ?? 0); opened++) {
    sessions.push(
      await ctx.sessions.commission("Check the pushed ref.", { cwd: "/srv/work", attach: event.body.ref }),
    );
  }
  return sessions;
}
"#;

const WITHOUT_TRIGGERS: &str = r#"export const meta = {
  name: "ticker",
  description: "Counts nothing any more.",
  tools: {
    count: { description: "Reads the count.", input: { type: "object" }, read_only: true },
  },
};

export async function count(_input: {}, ctx: AppContext) {
  return (await ctx.state.get<number>("count")) ?? 0;
}
"#;

struct Host {
    commissions: Mutex<Vec<CommissionRequest>>,
    messages: Mutex<Vec<MessageRequest>>,
    notifications: Mutex<Vec<NotifyRequest>>,
    without_secret: bool,
    /// Every message's outcome is unknown, as a hub that never answered leaves it.
    unanswered: bool,
    now: AtomicU64,
}

impl Default for Host {
    fn default() -> Self {
        Self::at(TEST_NOW_MS)
    }
}

impl Host {
    fn at(now: u64) -> Self {
        Self {
            commissions: Mutex::default(),
            messages: Mutex::default(),
            notifications: Mutex::default(),
            without_secret: false,
            unanswered: false,
            now: AtomicU64::new(now),
        }
    }
}

impl AppHost for Host {
    fn now_ms(&self) -> u64 {
        self.now.load(Ordering::Relaxed)
    }

    fn secret(&self, name: &str) -> Result<Secret, HostFailure> {
        match self.without_secret || name != HOOK_SECRET {
            true => Err(HostFailure::new(FailureKind::Refused, name.to_owned())),
            false => Ok(Secret::new(String::from_utf8_lossy(SECRET_VALUE))),
        }
    }

    fn send(&self, _request: OutboundRequest) -> Result<HttpAnswer, HostFailure> {
        unreachable!("the ticker sends no requests")
    }

    fn commission(&self, request: CommissionRequest) -> Result<String, CommissionFailure> {
        let mut commissions = lock(&self.commissions);
        commissions.push(request);
        Ok(format!("{SESSION_PREFIX}{}", commissions.len()))
    }

    fn message(&self, request: MessageRequest) -> Result<String, HostFailure> {
        lock(&self.messages).push(request);
        match self.unanswered {
            true => Err(HostFailure::new(FailureKind::UnknownOutcome, MESSAGE_TEXT)),
            false => Ok(QUEUED.to_owned()),
        }
    }

    fn notify(&self, request: NotifyRequest) -> Result<String, HostFailure> {
        lock(&self.notifications).push(request);
        Ok(QUEUED.to_owned())
    }
}

/// A host outside `caudra serve`, which delivers no messages.
struct Elsewhere;

impl AppHost for Elsewhere {
    fn now_ms(&self) -> u64 {
        TEST_NOW_MS
    }

    fn secret(&self, _name: &str) -> Result<Secret, HostFailure> {
        Ok(Secret::new(String::from_utf8_lossy(SECRET_VALUE)))
    }

    fn send(&self, _request: OutboundRequest) -> Result<HttpAnswer, HostFailure> {
        unreachable!("the ticker sends no requests")
    }
}

struct Fixture {
    root: TempDir,
    database: Arc<Mutex<SessionDatabase>>,
    apps: Apps,
    published_at: u64,
}

impl Fixture {
    fn new() -> Self {
        let builder = &mut tempfile::Builder::new();
        #[cfg(unix)]
        builder.permissions(Permissions::from_mode(OWNER_ONLY));
        let root = builder.tempdir().unwrap();
        let state_dir = StateDir::from_path(root.path().to_path_buf());
        let database = Arc::new(Mutex::new(SessionDatabase::open(&state_dir).unwrap()));
        let apps = Apps::new(&state_dir, Arc::clone(&database), AppLimits::default()).unwrap();
        apps.publish(&bundle(SOURCE), None, &[bound_session()])
            .unwrap();
        let published_at = apps.active(APP).unwrap().unwrap().revision.published_at;
        Self {
            root,
            database,
            apps,
            published_at,
        }
    }

    /// The top of the `hours`th hour after the publish.
    fn hour_after_publish(&self, hours: u64) -> u64 {
        (self.published_at / HOUR_MS + hours) * HOUR_MS
    }

    fn occurrences(&self) -> Vec<(String, OccurrenceStatus, Option<String>)> {
        let database = lock(&self.database);
        let app = database.app_installation(APP).unwrap().unwrap().id;
        database
            .app_occurrences(app, None, None, PAGE)
            .unwrap()
            .into_iter()
            .map(|record| (record.trigger, record.status, record.detail))
            .collect()
    }

    fn count(&self) -> Value {
        let revision = self.apps.active(APP).unwrap().unwrap().revision.digest;
        self.apps
            .invoke(
                APP,
                "count",
                json!({}),
                &revision,
                Caller {
                    principal: Principal::Session,
                    id: None,
                },
                &Host::default(),
            )
            .unwrap()
            .result
    }

    fn fire_all(&self, now_ms: u64, host: &Host) -> Vec<Result<Fired, InvokeError>> {
        self.fire_with(now_ms, host, &policy(CATCH_UP, RUNS_PER_HOUR))
    }

    fn fire_with(
        &self,
        now_ms: u64,
        host: &Host,
        policy: &TriggerPolicy,
    ) -> Vec<Result<Fired, InvokeError>> {
        self.apps
            .claim(HOLDER, now_ms, policy, PAGE)
            .unwrap()
            .occurrences
            .iter()
            .map(|occurrence| {
                self.apps
                    .fire(occurrence, HOLDER, policy, host, &allowed, &ready)
            })
            .collect()
    }

    fn record_due(&self, now_ms: u64, policy: &TriggerPolicy) -> Option<u64> {
        self.apps.record_due(now_ms, now_ms, policy).unwrap().next
    }

    fn active(&self) -> String {
        self.apps.active(APP).unwrap().unwrap().revision.digest
    }

    /// Opens the state directory again, as the next server does.
    fn restart(&mut self) {
        let state_dir = StateDir::from_path(self.root.path().to_path_buf());
        self.database = Arc::new(Mutex::new(SessionDatabase::open(&state_dir).unwrap()));
        self.apps =
            Apps::new(&state_dir, Arc::clone(&self.database), AppLimits::default()).unwrap();
    }

    fn finished(&self) -> Value {
        self.apps
            .invoke(
                APP,
                "finished",
                json!({}),
                &self.active(),
                Caller {
                    principal: Principal::Session,
                    id: None,
                },
                &Host::default(),
            )
            .unwrap()
            .result
    }
}

/// `@ci-watch` bound to the session that held it when the app was published.
fn bound_session() -> AppBinding {
    session_binding(
        &Holder {
            name: TARGET.to_owned(),
            session: BOUND_SESSION.to_owned(),
            title: BOUND_TITLE.to_owned(),
        },
        "",
    )
}

fn bundle(source: &str) -> Bundle {
    Bundle::new(vec![(APP_SOURCE.to_owned(), source.as_bytes().to_vec())]).unwrap()
}

fn policy(catch_up: u32, runs_per_hour: u32) -> TriggerPolicy {
    TriggerPolicy {
        lease: Duration::from_secs(60),
        ..TriggerPolicy::new(catch_up, runs_per_hour)
    }
}

fn signed(body: &[u8]) -> Vec<(String, String)> {
    vec![(
        HUB_SIGNATURE_HEADER.to_owned(),
        hub_signature(SECRET_VALUE, body).unwrap(),
    )]
}

fn ran(fired: &[Result<Fired, InvokeError>]) -> bool {
    matches!(fired, [Ok(Fired::Ran(_))])
}

fn allowed(_handler: &ToolSpec, _event: &Value) -> Option<String> {
    None
}

fn ready(
    _meta: &AppMeta,
    _revision: &Revision,
    _bindings: &[AppBinding],
) -> Result<(), Vec<Reason>> {
    Ok(())
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn statuses(occurrences: &[(String, OccurrenceStatus, Option<String>)]) -> Vec<OccurrenceStatus> {
    occurrences.iter().map(|(_, status, _)| *status).collect()
}

#[test]
fn a_due_occurrence_is_recorded_once() {
    let fixture = Fixture::new();
    let now = fixture.hour_after_publish(1);

    fixture.record_due(now, &policy(CATCH_UP, RUNS_PER_HOUR));
    let next = fixture.record_due(now, &policy(CATCH_UP, RUNS_PER_HOUR));

    assert_eq!(
        statuses(&fixture.occurrences()),
        [OccurrenceStatus::Pending],
        "{RECORDED_ONCE}"
    );
    assert_eq!(next, Some(now + HOUR_MS));
}

#[test_case(1, &[OccurrenceStatus::Pending, OccurrenceStatus::Skipped] ; "the_latest")]
#[test_case(3, &[OccurrenceStatus::Pending, OccurrenceStatus::Pending, OccurrenceStatus::Pending, OccurrenceStatus::Skipped] ; "the_latest_three")]
fn after_a_gap_only_the_catch_up_bound_runs(catch_up: u32, expected: &[OccurrenceStatus]) {
    let fixture = Fixture::new();

    fixture.record_due(
        fixture.hour_after_publish(10),
        &policy(catch_up, RUNS_PER_HOUR),
    );

    let occurrences = fixture.occurrences();
    assert_eq!(statuses(&occurrences), expected);
    assert_eq!(occurrences.last().unwrap().2.as_deref(), Some(SKIPPED));
}

#[test]
fn a_backlog_missed_while_serve_ran_says_so() {
    let fixture = Fixture::new();

    fixture
        .apps
        .record_due(
            fixture.hour_after_publish(10),
            fixture.published_at,
            &policy(CATCH_UP, RUNS_PER_HOUR),
        )
        .unwrap();

    let occurrences = fixture.occurrences();
    assert_eq!(occurrences.last().unwrap().2.as_deref(), Some(BEHIND));
}

#[test_case(HOUR_MS - 1, OccurrenceStatus::Limited ; "inside_the_hour")]
#[test_case(HOUR_MS, OccurrenceStatus::Completed ; "a_whole_hour_later")]
fn a_run_starts_only_while_the_rolling_hour_has_room(
    after_the_first: u64,
    expected: OccurrenceStatus,
) {
    let fixture = Fixture::new();
    let budget = policy(CATCH_UP, 1);
    let first = fixture.hour_after_publish(1);
    fixture.record_due(first, &budget);
    assert!(ran(&fixture.fire_with(first, &Host::at(first), &budget)));
    let second = first + HOUR_MS;
    fixture.record_due(second, &budget);

    let fired = fixture.fire_with(second, &Host::at(first + after_the_first), &budget);

    let occurrences = fixture.occurrences();
    assert_eq!(
        statuses(&occurrences),
        [expected, OccurrenceStatus::Completed],
        "{fired:?}"
    );
    if expected == OccurrenceStatus::Limited {
        assert_eq!(occurrences[0].2.as_deref(), Some(LIMITED));
    }
}

#[test]
fn an_occurrence_preflight_refuses_runs_nothing_and_spends_no_budget() {
    let fixture = Fixture::new();
    let budget = policy(CATCH_UP, 1);
    let first = fixture.hour_after_publish(1);
    fixture.record_due(first, &budget);

    let refused: Vec<_> = fixture
        .apps
        .claim(HOLDER, first, &budget, PAGE)
        .unwrap()
        .occurrences
        .iter()
        .map(|occurrence| {
            fixture.apps.fire(
                occurrence,
                HOLDER,
                &budget,
                &Host::at(first),
                &allowed,
                &mcp_disabled,
            )
        })
        .collect();

    let detail = format!("{NEEDS_SETUP}{SETUP_DETAIL}");
    assert!(
        matches!(&refused[..], [Ok(Fired::NeedsSetup(said))] if *said == detail),
        "{refused:?}"
    );
    assert_eq!(
        fixture.occurrences(),
        [(HOURLY.to_owned(), OccurrenceStatus::Refused, Some(detail))]
    );
    assert!(
        fixture
            .fire_with(first, &Host::at(first), &budget)
            .is_empty()
    );
    assert_eq!(fixture.count(), json!(0));
    let second = first + HOUR_MS;
    fixture.record_due(second, &budget);
    assert!(ran(&fixture.fire_with(
        second,
        &Host::at(first + 1),
        &budget
    )));
    assert_eq!(fixture.count(), json!(1));
}

fn mcp_disabled(_: &AppMeta, _: &Revision, _: &[AppBinding]) -> Result<(), Vec<Reason>> {
    Err(vec![Reason::McpServerGone {
        role: MCP_ROLE.to_owned(),
        server: MCP_SERVER.to_owned(),
        cause: McpGoneCause::Disabled,
    }])
}

fn fire_checked(
    fixture: &Fixture,
    now_ms: u64,
    preflight: &Preflight,
) -> Vec<Result<Fired, InvokeError>> {
    let budget = policy(CATCH_UP, RUNS_PER_HOUR);
    fixture
        .apps
        .claim(HOLDER, now_ms, &budget, PAGE)
        .unwrap()
        .occurrences
        .iter()
        .map(|occurrence| {
            fixture.apps.fire(
                occurrence,
                HOLDER,
                &budget,
                &Host::at(now_ms),
                &allowed,
                preflight,
            )
        })
        .collect()
}

#[test]
fn a_delivery_preflight_holds_back_waits_until_what_it_depends_on_changes() {
    let fixture = Fixture::new();
    deliver(&fixture, APP, PUSHED, &signed(BODY), BODY, &Host::default()).unwrap();
    let detail = format!("{NEEDS_SETUP}{SETUP_DETAIL}");

    let held = fire_checked(&fixture, TEST_NOW_MS, &mcp_disabled);

    assert!(
        matches!(&held[..], [Ok(Fired::Waiting(said))] if *said == detail),
        "{WAITS}: {held:?}"
    );
    assert_eq!(
        fixture.occurrences(),
        [(PUSHED.to_owned(), OccurrenceStatus::Leased, Some(detail))],
        "{WAITS}"
    );
    assert!(
        fire_checked(&fixture, TEST_NOW_MS, &ready).is_empty(),
        "{WAITS}"
    );
    assert_eq!(
        fixture.apps.release_held_back(HOLDER, TEST_NOW_MS).unwrap(),
        1
    );
    assert!(ran(&fire_checked(&fixture, TEST_NOW_MS, &ready)), "{WAITS}");
    assert_eq!(
        statuses(&fixture.occurrences()),
        [OccurrenceStatus::Completed]
    );
}

#[test]
fn a_delivery_held_back_past_the_longest_hold_is_refused() {
    let fixture = Fixture::new();
    deliver(&fixture, APP, PUSHED, &signed(BODY), BODY, &Host::default()).unwrap();
    let now = TEST_NOW_MS + u64::try_from(MAX_HOLD.as_millis()).unwrap();

    let refused = fire_checked(&fixture, now, &mcp_disabled);

    let detail = format!("{NEEDS_SETUP}{SETUP_DETAIL}");
    assert!(
        matches!(&refused[..], [Ok(Fired::NeedsSetup(said))] if *said == detail),
        "{refused:?}"
    );
    assert_eq!(
        fixture.occurrences(),
        [(PUSHED.to_owned(), OccurrenceStatus::Refused, Some(detail))]
    );
}

#[test]
fn a_fired_schedule_runs_as_the_trigger_and_settles_with_its_state() {
    let fixture = Fixture::new();
    let now = fixture.hour_after_publish(1);
    fixture.record_due(now, &policy(CATCH_UP, RUNS_PER_HOUR));

    let fired = fixture.fire_all(now, &Host::default());

    assert!(ran(&fired), "{fired:?}");
    assert_eq!(fixture.count(), json!(1), "{RECEIPT}");
    assert_eq!(
        statuses(&fixture.occurrences()),
        [OccurrenceStatus::Completed],
        "{RECEIPT}"
    );
    let runs = fixture.apps.runs(APP, None, PAGE).unwrap();
    let run = runs
        .iter()
        .find(|run| run.principal == Principal::Trigger)
        .unwrap();
    assert_eq!(run.principal_id.as_deref(), Some(HOURLY));
    assert_eq!(run.tool, format!("on_{HOURLY}"));
    assert_eq!(run.status, RunStatus::Completed);
    assert!(
        run.occurrence
            .as_deref()
            .is_some_and(|key| key.ends_with('Z'))
    );
    assert!(
        fixture
            .fire_all(now + 10 * HOUR_MS, &Host::default())
            .is_empty()
    );
}

#[test]
fn an_occurrence_of_a_trigger_published_away_is_skipped() {
    let fixture = Fixture::new();
    let now = fixture.hour_after_publish(1);
    fixture.record_due(now, &policy(CATCH_UP, RUNS_PER_HOUR));
    fixture
        .apps
        .publish(&bundle(WITHOUT_TRIGGERS), Some(&fixture.active()), &[])
        .unwrap();

    let fired = fixture.fire_all(now, &Host::default());
    fixture.record_due(now + HOUR_MS, &policy(CATCH_UP, RUNS_PER_HOUR));

    assert!(
        matches!(
            fired.as_slice(),
            [Ok(Fired::Settled {
                status: OccurrenceStatus::Skipped,
                reason: TRIGGER_GONE
            })]
        ),
        "{fired:?}"
    );
    let occurrences = fixture.occurrences();
    assert_eq!(
        statuses(&occurrences),
        [OccurrenceStatus::Skipped],
        "{GONE}"
    );
    assert_eq!(occurrences[0].2.as_deref(), Some(TRIGGER_GONE), "{GONE}");
    assert_eq!(fixture.count(), json!(0), "{GONE}");
}

#[test]
fn a_schedule_rolled_back_to_never_catches_up_before_it_became_active_again() {
    let fixture = Fixture::new();
    let first = fixture.active();
    let hourly = definition(
        fixture
            .apps
            .active(APP)
            .unwrap()
            .unwrap()
            .meta
            .trigger(HOURLY)
            .unwrap(),
    );
    let long_ago = fixture.hour_after_publish(0) - 10 * HOUR_MS;
    {
        let database = lock(&fixture.database);
        let app = database.app_installation(APP).unwrap().unwrap().id;
        database
            .record_app_occurrence(NewOccurrence {
                installation: app,
                trigger: HOURLY,
                kind: OccurrenceKind::Schedule,
                definition: &hourly,
                key: &long_ago.to_string(),
                scheduled_for: long_ago,
                status: OccurrenceStatus::Skipped,
                event: None,
                detail: None,
            })
            .unwrap();
    }
    let second = fixture
        .apps
        .publish(&bundle(WITHOUT_TRIGGERS), Some(&first), &[])
        .unwrap()
        .digest;
    fixture
        .apps
        .rollback(APP, &first, &second, &[], &[])
        .unwrap();
    let since = fixture
        .apps
        .store()
        .activations(APP)
        .unwrap()
        .unwrap()
        .triggers[HOURLY]
        .since;

    fixture.record_due(since + HOUR_MS, &policy(CATCH_UP, RUNS_PER_HOUR));

    let occurrences = fixture.occurrences();
    assert_eq!(
        statuses(&occurrences),
        [OccurrenceStatus::Pending, OccurrenceStatus::Skipped],
        "{NOT_BEFORE_ACTIVATION}: {occurrences:?}"
    );
    assert_eq!(occurrences[1].2, None, "{NOT_BEFORE_ACTIVATION}");
}

#[test]
fn a_delivery_its_trigger_was_redefined_after_is_skipped() {
    let fixture = Fixture::new();
    let host = Host::default();
    deliver(&fixture, APP, PUSHED, &signed(BODY), BODY, &host).unwrap();
    let rotated = SOURCE.replace(
        r#"pushed: { webhook: { secret: "HOOK_SECRET", scheme: "github" } }"#,
        r#"pushed: { webhook: { secret: "ROTATED_SECRET", scheme: "github" } }"#,
    );
    fixture
        .apps
        .publish(&bundle(&rotated), Some(&fixture.active()), &[])
        .unwrap();

    let fired = fixture.fire_all(TEST_NOW_MS, &host);

    assert!(
        matches!(
            fired.as_slice(),
            [Ok(Fired::Settled {
                status: OccurrenceStatus::Skipped,
                reason: REDEFINED
            })]
        ),
        "{ROTATED}: {fired:?}"
    );
    assert!(
        fixture
            .apps
            .runs(APP, None, PAGE)
            .unwrap()
            .iter()
            .all(|run| run.principal != Principal::Trigger),
        "{ROTATED}"
    );
}

#[test]
fn an_occurrence_leased_away_runs_nothing() {
    let fixture = Fixture::new();
    let terms = policy(CATCH_UP, RUNS_PER_HOUR);
    let now = fixture.hour_after_publish(1);
    fixture.record_due(now, &terms);
    let claimed = fixture.apps.claim(HOLDER, now, &terms, PAGE).unwrap();
    let later = now + u64::try_from(terms.lease.as_millis()).unwrap() + 1;
    fixture
        .apps
        .claim(OTHER_HOLDER, later, &terms, PAGE)
        .unwrap();

    let fired = fixture
        .apps
        .fire(
            &claimed.occurrences[0],
            HOLDER,
            &terms,
            &Host::default(),
            &allowed,
            &ready,
        )
        .unwrap();

    assert!(matches!(fired, Fired::LeaseLost), "{LOST}: {fired:?}");
    assert_eq!(
        statuses(&fixture.occurrences()),
        [OccurrenceStatus::Leased],
        "{LOST}"
    );
    assert_eq!(fixture.count(), json!(0), "{LOST}");
}

#[test]
fn a_publish_waits_while_a_start_reads_the_active_revision() {
    let fixture = Fixture::new();
    let active = fixture.active();

    let refused = fixture
        .apps
        .store()
        .while_active(APP, |_| {
            Ok::<_, StoreError>(
                fixture
                    .apps
                    .publish(&bundle(WITHOUT_TRIGGERS), Some(&active), &[]),
            )
        })
        .unwrap();

    assert!(
        matches!(
            refused,
            Err(InvokeError::Store(StoreError::Active(
                PrivateFileError::Busy
            )))
        ),
        "{PUBLISH_WAITS}: {refused:?}"
    );
    assert_eq!(fixture.active(), active, "{PUBLISH_WAITS}");
    fixture
        .apps
        .publish(&bundle(WITHOUT_TRIGGERS), Some(&active), &[])
        .unwrap();
}

fn deliver(
    fixture: &Fixture,
    app: &str,
    trigger: &str,
    headers: &[(String, String)],
    body: &[u8],
    host: &Host,
) -> Result<Received, Unreceived> {
    receive(
        fixture,
        &format!("/apps/webhooks/{app}/{trigger}"),
        (app, trigger),
        headers,
        body,
        &policy(CATCH_UP, RUNS_PER_HOUR),
        host,
    )
}

fn receive(
    fixture: &Fixture,
    path: &str,
    (app, trigger): (&str, &str),
    headers: &[(String, String)],
    body: &[u8],
    policy: &TriggerPolicy,
    host: &Host,
) -> Result<Received, Unreceived> {
    fixture.apps.receive_webhook(
        app,
        trigger,
        &Delivery {
            method: METHOD,
            path,
            headers,
            body,
            received_at: host.now_ms(),
        },
        policy,
        host,
        None,
    )
}

#[test]
fn a_signed_delivery_runs_once_however_often_it_is_sent() {
    let fixture = Fixture::new();
    let host = Host::default();

    let first = deliver(&fixture, APP, PUSHED, &signed(BODY), BODY, &host).unwrap();
    let replay = deliver(&fixture, APP, PUSHED, &signed(BODY), BODY, &host).unwrap();
    let fired = fixture.fire_all(TEST_NOW_MS, &host);

    let Received::Accepted(key) = first else {
        panic!("expected the first delivery to be accepted, got {first:?}");
    };
    assert_eq!(replay, Received::Duplicate(key));
    assert_eq!(fired.len(), 1);
    assert_eq!(
        statuses(&fixture.occurrences()),
        [OccurrenceStatus::Completed]
    );
}

#[test]
fn a_replay_is_a_duplicate_even_past_the_budget() {
    let fixture = Fixture::new();
    let host = Host::default();
    let full = policy(CATCH_UP, 1);
    let other: &[u8] = br#"{"ref":"refs/heads/next"}"#;
    let pushed = format!("/apps/webhooks/{APP}/{PUSHED}");
    let send = |body: &[u8]| {
        receive(
            &fixture,
            &pushed,
            (APP, PUSHED),
            &signed(body),
            body,
            &full,
            &host,
        )
    };

    let first = send(BODY).unwrap();
    let past = send(other).unwrap();
    let replay = send(BODY).unwrap();

    let Received::Accepted(key) = first else {
        panic!("expected the first delivery to be accepted, got {first:?}");
    };
    assert_eq!(past, Received::Limited);
    assert_eq!(replay, Received::Duplicate(key));
}

fn caudra_signed(secret: &[u8], seconds: u64, path: &str) -> Vec<(String, String)> {
    let timestamp = seconds.to_string();
    vec![
        (
            SIGNATURE_HEADER.to_owned(),
            caudra_signature(secret, &timestamp, METHOD, path, BODY).unwrap(),
        ),
        (TIMESTAMP_HEADER.to_owned(), timestamp),
    ]
}

#[test_case(TEST_NOW_MS, SIGNED_PATH, true ; "fresh")]
#[test_case(TEST_NOW_MS - 10 * 60 * MS_PER_SECOND, SIGNED_PATH, false ; "stale")]
#[test_case(TEST_NOW_MS, "/apps/webhooks/ticker/pushed", false ; "signed_for_another_hook")]
fn a_caudra_signature_binds_the_time_and_the_hook(sent_at: u64, signed_for: &str, accepted: bool) {
    let fixture = Fixture::new();
    let host = Host::default();
    let headers = caudra_signed(SECRET_VALUE, sent_at / MS_PER_SECOND, signed_for);

    let received = receive(
        &fixture,
        SIGNED_PATH,
        (APP, SIGNED),
        &headers,
        BODY,
        &policy(CATCH_UP, RUNS_PER_HOUR),
        &host,
    );

    assert_eq!(
        matches!(received, Ok(Received::Accepted(_))),
        accepted,
        "{received:?}"
    );
    assert_eq!(fixture.occurrences().len(), usize::from(accepted));
}

#[test_case(APP, "missing", false, &signed(BODY) ; "unknown_trigger")]
#[test_case("nobody", PUSHED, false, &signed(BODY) ; "unknown_app")]
#[test_case("../escape", PUSHED, false, &signed(BODY) ; "not_an_app_name")]
#[test_case(APP, HOURLY, false, &signed(BODY) ; "a_schedule")]
#[test_case(APP, PUSHED, true, &signed(BODY) ; "no_secret")]
#[test_case(APP, PUSHED, false, &signed(b"{}") ; "bad_signature")]
#[test_case(APP, SIGNED, false, &signed(BODY) ; "github_signature_on_a_caudra_hook")]
fn a_delivery_that_cannot_run_records_nothing(
    app: &str,
    trigger: &str,
    without_secret: bool,
    headers: &[(String, String)],
) {
    let fixture = Fixture::new();
    let host = Host {
        without_secret,
        ..Host::default()
    };

    let refused = deliver(&fixture, app, trigger, headers, BODY, &host);

    assert!(
        matches!(
            refused,
            Err(Unreceived::Unknown | Unreceived::NoSecret(_) | Unreceived::Unverified(_))
        ),
        "{refused:?}"
    );
    assert!(fixture.occurrences().is_empty());
}

#[test]
fn a_handler_opens_sessions_up_to_the_run_limit() {
    let fixture = Fixture::new();
    let host = Host::default();
    let body = br#"{"ref":"main","sessions":4}"#;
    deliver(&fixture, APP, PUSHED, &signed(body), body, &host).unwrap();

    let fired = fixture.fire_all(TEST_NOW_MS, &host);

    assert!(
        matches!(&fired[..], [Err(InvokeError::Failed { error, .. })] if error.kind == ErrorKind::Limit),
        "{fired:?}"
    );
    let commissions = lock(&host.commissions);
    assert_eq!(commissions.len(), 3);
    assert_eq!(commissions[0].cwd, CWD);
    assert_eq!(commissions[0].roots, [ROOT]);
    assert!(commissions[0].timeout > Duration::ZERO);
    assert_eq!(commissions[0].prompt, "Check the pushed ref.");
    assert_eq!(commissions[0].attach, ["main"]);
}

#[test_case("/srv/work", true ; "under_a_root")]
#[test_case("/srvwork", false ; "beside_a_root")]
#[test_case("/etc", false ; "outside_every_root")]
#[test_case("/srv/../etc", false ; "climbing_out")]
fn a_handler_opens_sessions_only_under_its_roots(cwd: &str, opened: bool) {
    let fixture = Fixture::new();
    let host = Host::default();
    let body = json!({ "ref": "main", "sessions": 1, "cwd": cwd }).to_string();
    let source = SOURCE.replace(
        r#"{ cwd: "/srv/work", attach: event.body.ref }"#,
        r#"{ cwd: event.body.cwd, attach: event.body.ref }"#,
    );
    fixture
        .apps
        .publish(&bundle(&source), Some(&fixture.active()), &[])
        .unwrap();
    deliver(
        &fixture,
        APP,
        PUSHED,
        &signed(body.as_bytes()),
        body.as_bytes(),
        &host,
    )
    .unwrap();

    let fired = fixture.fire_all(TEST_NOW_MS, &host);

    assert_eq!(ran(&fired), opened, "{fired:?}");
    assert_eq!(lock(&host.commissions).len(), usize::from(opened));
}

#[test]
fn a_tool_may_not_open_a_session() {
    let fixture = Fixture::new();
    let host = Host::default();

    let error = fixture
        .apps
        .invoke(
            APP,
            "ask",
            json!({}),
            &fixture.active(),
            Caller {
                principal: Principal::Session,
                id: None,
            },
            &host,
        )
        .unwrap_err();

    assert!(
        matches!(&error, InvokeError::Failed { error, .. } if error.kind == ErrorKind::Capability),
        "{error:?}"
    );
    assert!(lock(&host.commissions).is_empty());
}

#[test]
fn a_denied_handler_is_refused_in_the_ledger_and_runs_nothing() {
    let fixture = Fixture::new();
    let terms = policy(CATCH_UP, RUNS_PER_HOUR);
    let now = fixture.hour_after_publish(1);
    fixture.record_due(now, &terms);
    let claimed = fixture.apps.claim(HOLDER, now, &terms, PAGE).unwrap();

    let error = fixture
        .apps
        .fire(
            &claimed.occurrences[0],
            HOLDER,
            &terms,
            &Host::default(),
            &|_, _| Some(DENIED.to_owned()),
            &ready,
        )
        .unwrap_err();

    assert!(
        matches!(&error, InvokeError::Failed { error, .. } if error.kind == ErrorKind::Capability && error.message == DENIED),
        "{error:?}"
    );
    assert_eq!(fixture.count(), json!(0), "{REFUSED_RUN}");
    assert_eq!(
        statuses(&fixture.occurrences()),
        [OccurrenceStatus::Refused],
        "{REFUSED_RUN}"
    );
    let run = fixture.apps.runs(APP, None, PAGE).unwrap().remove(1);
    assert_eq!(run.status, RunStatus::Refused, "{REFUSED_RUN}");
    assert!(run.outcome.unwrap().contains(DENIED), "{REFUSED_RUN}");
}

fn deliver_message(
    fixture: &Fixture,
    to: &str,
    host: &dyn AppHost,
) -> Vec<Result<Fired, InvokeError>> {
    fire_pushed(fixture, json!({ "to": to, "text": MESSAGE_TEXT }), host)
}

fn fire_pushed(
    fixture: &Fixture,
    body: Value,
    host: &dyn AppHost,
) -> Vec<Result<Fired, InvokeError>> {
    let body = body.to_string();
    let receiving = Host::default();
    deliver(
        fixture,
        APP,
        PUSHED,
        &signed(body.as_bytes()),
        body.as_bytes(),
        &receiving,
    )
    .unwrap();
    let terms = policy(CATCH_UP, RUNS_PER_HOUR);
    fixture
        .apps
        .claim(HOLDER, TEST_NOW_MS, &terms, PAGE)
        .unwrap()
        .occurrences
        .iter()
        .map(|occurrence| {
            fixture
                .apps
                .fire(occurrence, HOLDER, &terms, host, &allowed, &ready)
        })
        .collect()
}

#[test_case(TARGET ; "by_its_name")]
#[test_case("ci-watch" ; "without_its_at")]
fn a_handler_messages_a_session_its_header_names(to: &str) {
    let fixture = Fixture::new();
    let host = Host::default();

    let fired = deliver_message(&fixture, to, &host);

    let [Ok(Fired::Ran(invocation))] = &fired[..] else {
        panic!("the handler must run, got {fired:?}");
    };
    assert_eq!(invocation.result, json!({ "status": QUEUED }));
    let messages = lock(&host.messages);
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].target, TARGET);
    assert_eq!(messages[0].session, BOUND_SESSION);
    assert_eq!(messages[0].text, MESSAGE_TEXT);
    assert!(messages[0].timeout > Duration::ZERO);
    let run = fixture.apps.runs(APP, None, PAGE).unwrap().remove(0);
    let effects: Value = serde_json::from_str(run.effects.as_deref().unwrap()).unwrap();
    assert_eq!(
        effects,
        json!([{ "kind": "message", "target": TARGET, "status": QUEUED }])
    );
    assert!(!run.effects.unwrap().contains(MESSAGE_TEXT));
}

#[test_case("@other" ; "another_session")]
#[test_case("@CI-WATCH" ; "not_a_messaging_name")]
fn a_handler_may_not_message_a_session_its_header_does_not_name(to: &str) {
    let fixture = Fixture::new();
    let host = Host::default();

    let fired = deliver_message(&fixture, to, &host);

    assert!(
        matches!(&fired[..], [Err(InvokeError::Failed { error, .. })] if error.kind == ErrorKind::Capability),
        "{fired:?}"
    );
    assert!(lock(&host.messages).is_empty());
}

#[test]
fn a_message_to_a_name_no_publish_bound_is_refused() {
    let fixture = Fixture::new();
    fixture
        .apps
        .publish(&bundle(SOURCE), Some(&fixture.active()), &[])
        .unwrap();
    let host = Host::default();

    let fired = deliver_message(&fixture, TARGET, &host);

    assert!(
        matches!(&fired[..], [Err(InvokeError::Failed { error, .. })] if error.kind == ErrorKind::Capability && error.message.contains(UNBOUND_TARGET)),
        "{fired:?}"
    );
    assert!(lock(&host.messages).is_empty());
}

#[test]
fn a_message_past_the_runs_limit_stops_it() {
    let fixture = Fixture::new();
    let host = Host::default();

    let fired = fire_pushed(
        &fixture,
        json!({ "to": TARGET, "text": MESSAGE_TEXT, "times": MAX_MESSAGES + 1 }),
        &host,
    );

    assert!(
        matches!(&fired[..], [Err(InvokeError::Failed { error, .. })] if error.kind == ErrorKind::Limit && error.message.contains(TOO_MANY_MESSAGES)),
        "{fired:?}"
    );
    assert_eq!(
        lock(&host.messages).len(),
        usize::try_from(MAX_MESSAGES).unwrap()
    );
}

#[test]
fn a_message_whose_outcome_is_unknown_stops_the_run() {
    let fixture = Fixture::new();
    let host = Host {
        unanswered: true,
        ..Host::default()
    };

    let fired = fire_pushed(
        &fixture,
        json!({ "to": TARGET, "text": MESSAGE_TEXT, "times": 2 }),
        &host,
    );

    assert!(
        matches!(&fired[..], [Err(InvokeError::Failed { error, .. })] if error.kind == ErrorKind::UnknownOutcome && error.message == MESSAGE_UNKNOWN),
        "{fired:?}"
    );
    assert_eq!(lock(&host.messages).len(), 1);
    let run = fixture.apps.runs(APP, None, PAGE).unwrap().remove(0);
    let effects: Value = serde_json::from_str(run.effects.as_deref().unwrap()).unwrap();
    assert_eq!(
        effects,
        json!([{ "kind": "message", "target": TARGET, "error": "unknown_outcome", "outcome": "unknown" }])
    );
}

#[test]
fn a_tool_may_not_message_a_session() {
    let fixture = Fixture::new();
    let host = Host::default();

    let error = fixture
        .apps
        .invoke(
            APP,
            "tell",
            json!({}),
            &fixture.active(),
            Caller {
                principal: Principal::Session,
                id: None,
            },
            &host,
        )
        .unwrap_err();

    assert!(
        matches!(&error, InvokeError::Failed { error, .. } if error.kind == ErrorKind::Capability),
        "{error:?}"
    );
    assert!(lock(&host.messages).is_empty());
}

#[test]
fn a_message_outside_serve_is_refused() {
    let fixture = Fixture::new();

    let fired = deliver_message(&fixture, TARGET, &Elsewhere);

    assert!(
        matches!(&fired[..], [Err(InvokeError::Failed { error, .. })] if error.message.contains(NO_MESSAGES)),
        "{fired:?}"
    );
}

#[test]
fn a_handler_notifies_the_user_and_its_run_logs_no_text() {
    let fixture = Fixture::new();
    let host = Host::default();
    let notifications = usize::try_from(MAX_NOTIFICATIONS).unwrap();

    let fired = fire_pushed(
        &fixture,
        json!({ "notify": MAX_NOTIFICATIONS, "text": MESSAGE_TEXT }),
        &host,
    );

    let [Ok(Fired::Ran(invocation))] = &fired[..] else {
        panic!("the handler must run, got {fired:?}");
    };
    assert_eq!(invocation.result, json!(vec![QUEUED; notifications]));
    let pushed = lock(&host.notifications);
    assert_eq!(pushed.len(), notifications);
    assert_eq!(
        (pushed[0].title.as_deref(), pushed[0].text.as_str()),
        (Some("#1"), MESSAGE_TEXT)
    );
    let run = fixture.apps.runs(APP, None, PAGE).unwrap().remove(0);
    let effects: Value = serde_json::from_str(run.effects.as_deref().unwrap()).unwrap();
    assert_eq!(
        effects,
        json!(vec![
            json!({ "kind": "notify", "status": QUEUED });
            notifications
        ])
    );
    assert!(!run.effects.unwrap().contains(MESSAGE_TEXT));
}

#[test]
fn a_notification_past_the_runs_limit_stops_it() {
    let fixture = Fixture::new();
    let host = Host::default();

    let fired = fire_pushed(
        &fixture,
        json!({ "notify": MAX_NOTIFICATIONS + 1, "text": MESSAGE_TEXT }),
        &host,
    );

    assert!(
        matches!(&fired[..], [Err(InvokeError::Failed { error, .. })] if error.kind == ErrorKind::Limit),
        "{fired:?}"
    );
    assert_eq!(
        lock(&host.notifications).len(),
        usize::try_from(MAX_NOTIFICATIONS).unwrap()
    );
}

#[test]
fn a_notification_outside_serve_is_refused() {
    let fixture = Fixture::new();

    let fired = fire_pushed(
        &fixture,
        json!({ "notify": 1, "text": MESSAGE_TEXT }),
        &Elsewhere,
    );

    assert!(
        matches!(&fired[..], [Err(InvokeError::Failed { error, .. })] if error.message.contains(NO_NOTIFICATIONS)),
        "{fired:?}"
    );
}

#[test]
fn a_commissioned_sessions_end_runs_its_handler_once_across_a_restart() {
    let mut fixture = Fixture::new();
    let now = fixture.hour_after_publish(1);
    fixture.apps.commissioned(APP, PUSHED, SESSION).unwrap();
    let mut reply = Reply::default();
    reply.push(REPLY_TEXT);
    assert!(
        fixture
            .apps
            .commission_finished(
                SESSION,
                CommissionOutcome::Completed,
                Some(&reply),
                None,
                now
            )
            .unwrap()
    );

    fixture.restart();
    let fired = fixture.fire_all(now, &Host::at(now));

    assert!(ran(&fired), "{fired:?}");
    assert_eq!(
        fixture.finished(),
        json!({
            "kind": COMMISSION_FINISHED,
            "trigger": PUSHED,
            "session": SESSION,
            "outcome": "completed",
            "reply": { "text": REPLY_TEXT, "truncated": false, "untrusted": true },
        })
    );
    let runs = fixture.apps.runs(APP, None, PAGE).unwrap();
    let run = runs
        .iter()
        .find(|run| run.principal == Principal::Trigger)
        .unwrap();
    assert_eq!(run.principal_id.as_deref(), Some(PUSHED));
    assert_eq!(run.tool, format!("on_{COMMISSION_FINISHED}"));
    assert_eq!(run.occurrence.as_deref(), Some(SESSION));
    assert!(
        fixture.fire_all(now + HOUR_MS, &Host::default()).is_empty(),
        "{ONCE}"
    );
    assert!(
        !fixture
            .apps
            .commission_finished(SESSION, CommissionOutcome::Failed, None, None, now)
            .unwrap(),
        "{ONCE}"
    );
}

#[test]
fn a_commission_a_stopped_server_left_open_ends_as_cancelled() {
    let mut fixture = Fixture::new();
    let now = fixture.hour_after_publish(1);
    fixture.apps.commissioned(APP, PUSHED, SESSION).unwrap();

    fixture.restart();
    let abandoned = fixture.apps.abandon_commissions(now).unwrap();
    let fired = fixture.fire_all(now, &Host::at(now));

    assert_eq!(abandoned, 1);
    assert!(ran(&fired), "{fired:?}");
    assert_eq!(fixture.finished()["outcome"], "cancelled");
    assert_eq!(fixture.finished()["reply"], Value::Null);
    assert_eq!(fixture.apps.abandon_commissions(now).unwrap(), 0, "{ONCE}");
}

#[test_case(HOURLY, OccurrenceStatus::Limited ; "the_trigger_that_spent_its_budget")]
#[test_case(PUSHED, OccurrenceStatus::Completed ; "another_trigger")]
fn a_commissions_end_runs_within_the_budget_of_the_trigger_that_commissioned_it(
    commissioner: &str,
    expected: OccurrenceStatus,
) {
    let fixture = Fixture::new();
    let budget = policy(CATCH_UP, 1);
    let now = fixture.hour_after_publish(1);
    fixture.record_due(now, &budget);
    assert!(ran(&fixture.fire_with(now, &Host::at(now), &budget)));
    fixture
        .apps
        .commissioned(APP, commissioner, SESSION)
        .unwrap();
    fixture
        .apps
        .commission_finished(SESSION, CommissionOutcome::Completed, None, None, now)
        .unwrap();

    fixture.fire_with(now, &Host::at(now), &budget);

    let occurrences = fixture.occurrences();
    let (trigger, status, _) = &occurrences[0];
    assert_eq!((trigger.as_str(), *status), (commissioner, expected));
}

#[test]
fn a_commissions_end_may_not_open_another_session() {
    let fixture = Fixture::new();
    let now = fixture.hour_after_publish(1);
    let source = SOURCE.replace(
        r#"await ctx.state.put("finished", event);"#,
        r#"await ctx.sessions.commission("Again.", { cwd: "/srv/work" });"#,
    );
    fixture
        .apps
        .publish(&bundle(&source), Some(&fixture.active()), &[])
        .unwrap();
    fixture.apps.commissioned(APP, PUSHED, SESSION).unwrap();
    fixture
        .apps
        .commission_finished(SESSION, CommissionOutcome::Completed, None, None, now)
        .unwrap();
    let host = Host::at(now);

    let fired = fixture.fire_all(now, &host);

    assert!(
        matches!(&fired[..], [Err(InvokeError::Failed { error, .. })] if error.kind == ErrorKind::Capability && error.message == COMMISSION_WHILE_FINISHING),
        "{fired:?}"
    );
    assert!(lock(&host.commissions).is_empty());
}

#[test]
fn a_commissions_end_without_its_handler_is_skipped() {
    let fixture = Fixture::new();
    let now = fixture.hour_after_publish(1);
    fixture.apps.commissioned(APP, PUSHED, SESSION).unwrap();
    fixture
        .apps
        .publish(&bundle(WITHOUT_TRIGGERS), Some(&fixture.active()), &[])
        .unwrap();
    fixture
        .apps
        .commission_finished(SESSION, CommissionOutcome::Completed, None, None, now)
        .unwrap();

    let fired = fixture.fire_all(now, &Host::at(now));

    assert!(
        matches!(
            &fired[..],
            [Ok(Fired::Settled { status: OccurrenceStatus::Skipped, reason })] if *reason == NO_FINISHED_HANDLER
        ),
        "{fired:?}"
    );
}

#[test]
fn a_long_reply_is_cut_at_a_character() {
    let mut reply = Reply::default();
    reply.push(&"a".repeat(MAX_REPLY_BYTES - 1));
    reply.push("é and more");
    let fixture = Fixture::new();
    let now = fixture.hour_after_publish(1);
    fixture.apps.commissioned(APP, PUSHED, SESSION).unwrap();
    fixture
        .apps
        .commission_finished(SESSION, CommissionOutcome::Failed, Some(&reply), None, now)
        .unwrap();

    fixture.fire_all(now, &Host::at(now));

    let finished = fixture.finished();
    assert_eq!(finished["reply"]["truncated"], true);
    assert_eq!(
        finished["reply"]["text"].as_str().unwrap().len(),
        MAX_REPLY_BYTES - 1
    );
}

#[test]
fn a_resumed_schedule_skips_what_it_missed_while_paused_without_catching_up() {
    let fixture = Fixture::new();
    let budget = policy(CATCH_UP, RUNS_PER_HOUR);
    let resumed_at = fixture.hour_after_publish(3);
    assert_eq!(fixture.apps.pause(APP, Some(HOURLY)).unwrap(), 1);

    fixture.record_due(resumed_at, &budget);
    assert!(fixture.occurrences().is_empty(), "{NOTHING_WHILE_PAUSED}");
    assert_eq!(
        fixture.apps.resume(APP, Some(HOURLY), resumed_at).unwrap(),
        1
    );
    fixture.record_due(resumed_at, &budget);
    let missed = fixture.occurrences();
    fixture.record_due(resumed_at + HOUR_MS, &budget);

    assert_eq!(
        missed,
        [(
            HOURLY.to_owned(),
            OccurrenceStatus::Skipped,
            Some(MISSED_WHILE_PAUSED.to_owned())
        )],
        "{NO_CATCH_UP}"
    );
    assert_eq!(
        statuses(&fixture.occurrences()),
        [OccurrenceStatus::Pending, OccurrenceStatus::Skipped]
    );
}

#[test]
fn an_occurrence_recorded_before_its_trigger_paused_is_skipped_unrun() {
    let fixture = Fixture::new();
    let now = fixture.hour_after_publish(1);
    fixture.record_due(now, &policy(CATCH_UP, RUNS_PER_HOUR));
    fixture.apps.pause(APP, Some(HOURLY)).unwrap();

    let fired = fixture.fire_all(now, &Host::at(now));

    assert!(!ran(&fired), "{fired:?}");
    assert_eq!(
        fixture.occurrences(),
        [(
            HOURLY.to_owned(),
            OccurrenceStatus::Skipped,
            Some(PAUSED.to_owned())
        )]
    );
    assert_eq!(fixture.count(), json!(0));
}

#[test]
fn a_delivery_to_a_paused_webhook_is_skipped_and_never_runs() {
    let fixture = Fixture::new();
    let host = Host::default();
    fixture.apps.pause(APP, Some(PUSHED)).unwrap();

    let received = deliver(&fixture, APP, PUSHED, &signed(BODY), BODY, &host).unwrap();
    fixture.apps.resume(APP, Some(PUSHED), TEST_NOW_MS).unwrap();
    let fired = fixture.fire_all(TEST_NOW_MS, &host);

    assert!(matches!(received, Received::Paused(_)), "{received:?}");
    assert!(fired.is_empty(), "{fired:?}");
    assert_eq!(
        fixture.occurrences(),
        [(
            PUSHED.to_owned(),
            OccurrenceStatus::Skipped,
            Some(PAUSED.to_owned())
        )]
    );
}

#[test]
fn pausing_every_trigger_pauses_each_once() {
    let fixture = Fixture::new();

    let paused = fixture.apps.pause(APP, None).unwrap();
    let again = fixture.apps.pause(APP, None).unwrap();

    assert_eq!(paused, TRIGGER_COUNT);
    assert_eq!(again, 0);
    assert_eq!(
        fixture.apps.resume(APP, None, TEST_NOW_MS).unwrap(),
        TRIGGER_COUNT
    );
}

#[test]
fn pausing_a_trigger_the_app_lacks_is_refused() {
    let fixture = Fixture::new();

    let refused = fixture.apps.pause(APP, Some(MISSING_TRIGGER));

    assert!(
        matches!(refused, Err(InvokeError::UnknownTrigger { .. })),
        "{refused:?}"
    );
}
