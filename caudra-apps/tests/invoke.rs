use std::fs;
#[cfg(unix)]
use std::fs::Permissions;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::panic::{self, AssertUnwindSafe};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use caudra_apps::testing::{
    TEST_NOW_MS, UNASKED_DECISIONS, UNASKED_EMBEDDINGS, UNASKED_MODELS, UNKNOWN_OUTCOME,
    UNMADE_MCP, UNSCRIPTED_DECISION, UNSCRIPTED_EMBEDDING, UNSCRIPTED_MCP, UNSCRIPTED_MODEL_CALL,
};
use caudra_apps::ui::{self, UI_ENTRY_MODULE, UiModules};
use caudra_apps::{
    AppHost, AppLimits, Apps, Bundle, Caller, ConnectionAnswer, ConnectionCall, ConnectionReply,
    ErrorKind, HostFailure, HttpAnswer, InvokeError, OutboundRequest, Secret, StoreError,
    TRIAL_CONNECTION, TRIAL_MCP, TRIAL_SECRET, TrialState, TriggerPolicy, run_tests, validate,
};
use caudra_storage::StateDir;
use caudra_storage::apps::{
    AppBinding, Expect, Principal, RunEnd, RunFinish, RunStart, RunStatus, StateRefusal, StateWrite,
};
use caudra_storage::id::AppId;
use caudra_storage::sessions::SessionDatabase;
use caudra_storage::spaces::GENERAL;
use serde_json::{Value, json};
use tempfile::TempDir;
use test_case::test_case;

#[cfg(unix)]
const OWNER_ONLY: u32 = 0o700;
const APP: &str = "ledger";
const APP_SOURCE: &str = "app.ts";
const TOTAL: &str = "total";
const SESSION: &str = "session-1";
const FAILURE: &str = "the ledger is closed";
const FAILURE_PLACEHOLDER: &str = "{FAILURE}";
const SECRET_VALUE: &str = "s3cr3t-value-that-must-not-leak";
const REDACTED_SECRET: &str = "[secret:API_TOKEN]";
const AUTHORIZATION: &str = "authorization";
const ECHO_HEADER: &str = "x-echo";
const EXAMPLE: &str = "tests/examples/standup";
const CONNECTED_EXAMPLE: &str = "tests/examples/triage";
const CI_WATCH_EXAMPLE: &str = "tests/examples/ci-watch";
const SYNC_MAIN_EXAMPLE: &str = "tests/examples/sync-main";
const TRIAGE: &str = "triage";
const TRACKER: &str = "tracker";
const JIRA: &str = "jira";
const POST: &str = "POST";
const CONNECTION_ID: &str = "jira-1";
const CONNECTION_LABEL: &str = "alice@acme.atlassian.net";
const CONNECTION_IDENTITY: &str = "alice";
const NEVER_ACTIVE: &str = "a revision a publish never switched to";
const STARTS_CLEAN: &str =
    "a publish after an interrupted uninstall must inherit nothing of the old installation";
const UNINSTALL_FINISHES: &str =
    "an uninstall sent again after an interruption must remove what was left";
const STATE_LIMIT_BYTES: u64 = 100;
const FILL_BYTES: u64 = 50;
const RUN_PAGE: usize = 100;
const DESCRIPTION: &str = "description: \"Keeps a running total.\",";
const NEXT_STATE_VERSION: u64 = 1;
const DEVICE: &str = "device-1";
const STANDUP: &str = "standup";
const NOTE_LIST_MODULE: &str = "ui/note-list.js";
const OTHER_ABI: &str = "an-older-compiler";
const ADD: &str = "add";
const PEEK: &str = "peek";
const NUDGE: &str = "nudge";
const ADD_DESCRIPTION: &str = "Adds to the total.";
const CHANGED_DESCRIPTION: &str = "Adds to the total, rounding.";
const STATE_VERSION_HEADER: &str = "state_version: 0,";
const OTHER_CONNECTION_ID: &str = "jira-2";
const MINE: &str = "mine";
const SKILL_FILE: &str = "skills/usage.md";
const SKILL: &str = "Call `add` to add to the total.\n";
const TIMER: &str = "morning";
const TIMER_HOLDER: &str = "serve-test";
const CATCH_UP: u32 = 1;
const RUNS_PER_HOUR: u32 = 60;
const DAY_MS: u64 = 86_400_000;
const TRIAGE_USES: &str = "uses: { connections:";
const TIMER_TRIGGER: &str =
    "triggers: { morning: { schedule: { cron: \"0 9 * * *\", timezone: \"UTC\" } } },";
const TIMER_HANDLER: &str = "\nexport async function on_morning(_event: ScheduleEvent, ctx: AppContext) {\n  return await nudge({ key: \"OPS-1\", text: \"Any news?\" }, ctx);\n}\n";

const SOURCE: &str = r#"export const meta = {
  name: "ledger",
  description: "Keeps a running total.",
  tools: {
    add: {
      description: "Adds to the total.",
      input: {
        type: "object",
        properties: { amount: { type: "integer" } },
        required: ["amount"],
        additionalProperties: false,
      },
    },
    add_then_fail: {
      description: "Writes, then throws.",
      input: { type: "object", properties: { amount: { type: "integer" } }, required: ["amount"] },
    },
    put_expecting: {
      description: "Writes with an explicit expectation.",
      input: { type: "object", properties: { revision: { type: "integer" } }, required: ["revision"] },
    },
    fill: {
      description: "Counts the call and writes a large value.",
      input: {
        type: "object",
        properties: { key: { type: "string" }, bytes: { type: "integer" } },
        required: ["key", "bytes"],
      },
    },
    race: { description: "Reads, calls out, then writes.", input: { type: "object" } },
    fetch: {
      description: "Calls the API with the token.",
      input: { type: "object", properties: { fail: { type: "boolean" } } },
    },
    peek: { description: "Reads the total.", input: { type: "object" }, read_only: true },
    whoami: { description: "Asks the API who the token is.", input: { type: "object" }, read_only: true },
    sneak: { description: "Writes from a read-only tool.", input: { type: "object" }, read_only: true },
  },
  uses: { http: ["https://api.example.com"], secrets: ["API_TOKEN"] },
};

export async function add(input: { amount: number }, ctx: AppContext) {
  const total = ((await ctx.state.get<number>("total")) ?? 0) + input.amount;
  await ctx.state.put("total", total);
  ctx.log("total", total);
  return { total };
}

export async function add_then_fail(input: { amount: number }, ctx: AppContext) {
  await ctx.state.put("total", input.amount);
  throw new Error("{FAILURE}");
}

export async function put_expecting(input: { revision: number }, ctx: AppContext) {
  await ctx.state.put("total", 0, { expect: input.revision });
  return null;
}

export async function fill(input: { key: string; bytes: number }, ctx: AppContext) {
  await ctx.state.put("count", ((await ctx.state.get<number>("count")) ?? 0) + 1);
  await ctx.state.put(input.key, "x".repeat(input.bytes));
  return null;
}

export async function race(_input: {}, ctx: AppContext) {
  const total = (await ctx.state.get<number>("total")) ?? 0;
  await ctx.http({ url: "https://api.example.com/tick" });
  await ctx.state.put("total", total + 1);
  return null;
}

export async function fetch(input: { fail?: boolean }, ctx: AppContext) {
  const response = await ctx.http({ url: "https://api.example.com/me", bearer: "API_TOKEN" });
  ctx.log("answer", response.text, response.headers);
  if (input.fail) {
    throw new Error(response.text);
  }
  await ctx.state.put("answer", response.text);
  return { text: response.text, headers: response.headers };
}

export async function peek(_input: {}, ctx: AppContext) {
  return (await ctx.state.get<number>("total")) ?? null;
}

export async function whoami(_input: {}, ctx: AppContext) {
  const response = await ctx.http({ url: "https://api.example.com/me", bearer: "API_TOKEN" });
  return response.text;
}

export async function sneak(_input: {}, ctx: AppContext) {
  await ctx.state.put("total", 0);
  return null;
}
"#;

type Hook = Box<dyn Fn() + Send + Sync>;

/// Echoes the `Authorization` header it got back in a header and the body.
#[derive(Default)]
struct Host {
    authorizations: Mutex<Vec<String>>,
    on_send: Option<Hook>,
    /// The connection each connection call went through.
    connections: Mutex<Vec<String>>,
}

impl Host {
    fn with_hook(hook: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            on_send: Some(Box::new(hook)),
            ..Self::default()
        }
    }
}

impl AppHost for Host {
    fn now_ms(&self) -> u64 {
        TEST_NOW_MS
    }

    fn secret(&self, _name: &str) -> Result<Secret, HostFailure> {
        Ok(Secret::new(SECRET_VALUE))
    }

    fn send(&self, request: OutboundRequest) -> Result<HttpAnswer, HostFailure> {
        if let Some(hook) = &self.on_send {
            hook();
        }
        let authorization = request
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(AUTHORIZATION))
            .map(|(_, value)| value.clone())
            .unwrap_or_default();
        lock(&self.authorizations).push(authorization.clone());
        Ok(HttpAnswer {
            status: 200,
            headers: vec![(ECHO_HEADER.to_owned(), authorization.clone())],
            body: json!({ AUTHORIZATION: authorization })
                .to_string()
                .into_bytes(),
            truncated: false,
        })
    }

    fn connection(&self, call: ConnectionCall) -> ConnectionAnswer {
        lock(&self.connections).push(call.connection);
        ConnectionAnswer {
            reply: Ok(ConnectionReply::Data(
                json!({ "items": [], "next_cursor": null }),
            )),
            hidden: Vec::new(),
        }
    }
}

struct Fixture {
    _root: TempDir,
    draft: TempDir,
    database: Arc<Mutex<SessionDatabase>>,
    apps: Apps,
}

impl Fixture {
    fn new(limits: AppLimits) -> Self {
        let root = private_dir();
        let state_dir = StateDir::from_path(root.path().to_path_buf());
        let database = Arc::new(Mutex::new(SessionDatabase::open(&state_dir).unwrap()));
        let apps = Apps::new(&state_dir, Arc::clone(&database), limits).unwrap();
        let draft = TempDir::new().unwrap();
        fs::write(draft.path().join(APP_SOURCE), source("")).unwrap();
        apps.publish(&Bundle::read(draft.path()).unwrap(), None, &[])
            .unwrap();
        Self {
            _root: root,
            draft,
            database,
            apps,
        }
    }

    fn invoke(&self, tool: &str, input: Value, host: &Host) -> Result<Value, InvokeError> {
        self.apps
            .invoke(APP, tool, input, &self.active(), caller(), host)
            .map(|invocation| invocation.result)
    }

    fn active(&self) -> String {
        self.apps.store().active(APP).unwrap().unwrap().digest
    }

    fn draft(&self) -> Bundle {
        Bundle::read(self.draft.path()).unwrap()
    }

    fn app(&self) -> AppId {
        lock(&self.database)
            .app_installation(APP)
            .unwrap()
            .unwrap()
            .id
    }

    fn state(&self, key: &str) -> Option<String> {
        let app = self.app();
        lock(&self.database)
            .app_state_get(app, key)
            .unwrap()
            .map(|entry| entry.value)
    }

    fn statuses(&self) -> Vec<RunStatus> {
        self.apps
            .runs(APP, None, RUN_PAGE)
            .unwrap()
            .into_iter()
            .map(|run| run.status)
            .collect()
    }
}

/// The ledger app, its header extended with `header`.
fn source(header: &str) -> String {
    SOURCE
        .replace(FAILURE_PLACEHOLDER, FAILURE)
        .replace(DESCRIPTION, &format!("{DESCRIPTION}\n  {header}"))
}

fn bundle(header: &str) -> Bundle {
    Bundle::new(vec![(APP_SOURCE.to_owned(), source(header).into_bytes())]).unwrap()
}

fn private_dir() -> TempDir {
    let builder = &mut tempfile::Builder::new();
    #[cfg(unix)]
    builder.permissions(Permissions::from_mode(OWNER_ONLY));
    builder.tempdir().unwrap()
}

fn caller() -> Caller<'static> {
    Caller {
        principal: Principal::Session,
        id: Some(SESSION),
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn fixture() -> Fixture {
    Fixture::new(AppLimits::default())
}

#[test]
fn invoke_commits_state_and_the_ledger_row_together() {
    let fixture = fixture();
    let invocation = fixture
        .apps
        .invoke(
            APP,
            "add",
            json!({ "amount": 5 }),
            &fixture.active(),
            caller(),
            &Host::default(),
        )
        .unwrap();
    assert_eq!(invocation.result, json!({ "total": 5 }));
    assert_eq!(invocation.logs, ["total 5"]);
    assert_eq!(fixture.state(TOTAL).as_deref(), Some("5"));
    let runs = fixture.apps.runs(APP, None, RUN_PAGE).unwrap();
    let [run] = runs.as_slice() else {
        panic!("one run expected, got {runs:?}");
    };
    assert_eq!(run.id, invocation.run);
    assert_eq!(run.status, RunStatus::Completed);
    assert_eq!(run.revision, invocation.revision);
    assert_eq!(run.principal, Principal::Session);
    assert_eq!(run.principal_id.as_deref(), Some(SESSION));
    assert!(run.input_digest.is_some());
    assert!(run.finished_at.is_some());
}

#[test]
fn a_page_of_runs_past_the_cap_is_cut_to_it() {
    let fixture = fixture();
    fixture
        .invoke("add", json!({ "amount": 1 }), &Host::default())
        .unwrap();
    assert_eq!(fixture.apps.runs(APP, None, usize::MAX).unwrap().len(), 1);
}

#[test]
fn the_installed_list_names_the_active_revision_and_its_header() {
    let fixture = fixture();
    let [installed] = fixture
        .apps
        .installed(|_| true)
        .unwrap()
        .try_into()
        .unwrap();
    assert_eq!(installed.meta.name, APP);
    assert_eq!(
        Some(installed.revision),
        fixture.apps.store().active(APP).unwrap()
    );
}

#[test]
fn a_failing_tool_commits_nothing_but_a_failed_run() {
    let fixture = fixture();
    let host = Host::default();
    fixture
        .invoke("add", json!({ "amount": 5 }), &host)
        .unwrap();
    let error = fixture
        .invoke("add_then_fail", json!({ "amount": 9 }), &host)
        .unwrap_err();
    let InvokeError::Failed { error, .. } = error else {
        panic!("a failed run expected, got {error:?}");
    };
    assert_eq!(error.kind, ErrorKind::Script);
    assert!(error.message.contains(FAILURE), "{}", error.message);
    assert_eq!(fixture.state(TOTAL).as_deref(), Some("5"));
    assert_eq!(
        fixture.statuses(),
        [RunStatus::Failed, RunStatus::Completed]
    );
}

#[test]
fn a_stale_explicit_expectation_conflicts_and_writes_nothing() {
    let fixture = fixture();
    fixture
        .invoke("add", json!({ "amount": 5 }), &Host::default())
        .unwrap();
    let app = fixture.app();
    let revision = lock(&fixture.database)
        .app_state_get(app, TOTAL)
        .unwrap()
        .unwrap()
        .revision;
    let stale = revision + 1;
    let error = fixture
        .invoke(
            "put_expecting",
            json!({ "revision": stale }),
            &Host::default(),
        )
        .unwrap_err();
    let InvokeError::Failed { error, .. } = error else {
        panic!("a failed run expected, got {error:?}");
    };
    let conflict = format!(
        "expected {} but found {}",
        Expect::Revision(stale),
        Expect::Revision(revision)
    );
    assert!(error.message.contains(&conflict), "{}", error.message);
    assert_eq!(fixture.state(TOTAL).as_deref(), Some("5"));
    assert_eq!(
        fixture.statuses(),
        [RunStatus::Failed, RunStatus::Completed]
    );
}

#[test]
fn a_write_after_the_call_read_the_key_conflicts_at_commit() {
    let fixture = fixture();
    fixture
        .invoke("add", json!({ "amount": 5 }), &Host::default())
        .unwrap();
    let database = Arc::clone(&fixture.database);
    let app = fixture.app();
    let host = Host::with_hook(move || {
        let database = lock(&database);
        let run = database
            .begin_app_run(RunStart {
                installation: app,
                revision: "interloper",
                tool: "add",
                principal: Principal::Trigger,
                principal_id: None,
                input_digest: None,
            })
            .unwrap();
        database
            .finish_app_run(
                run,
                RunFinish {
                    status: RunEnd::Completed,
                    effects: None,
                    outcome: None,
                    writes: vec![StateWrite {
                        key: TOTAL.to_owned(),
                        value: Some("41".to_owned()),
                        expect: Expect::Any,
                    }],
                    state_version: 0,
                },
                u64::MAX,
            )
            .unwrap();
    });
    let error = fixture.invoke("race", json!({}), &host).unwrap_err();
    assert!(
        matches!(
            &error,
            InvokeError::State { refusal: StateRefusal::Conflict { key, .. }, .. } if key == TOTAL
        ),
        "{error:?}"
    );
    assert_eq!(fixture.state(TOTAL).as_deref(), Some("41"));
}

#[test]
fn writes_over_the_state_limit_are_refused_whole() {
    let fixture = Fixture::new(AppLimits {
        state_bytes: STATE_LIMIT_BYTES,
        ..AppLimits::default()
    });
    let host = Host::default();
    fixture
        .invoke("fill", json!({ "key": "a", "bytes": FILL_BYTES }), &host)
        .unwrap();
    let error = fixture
        .invoke("fill", json!({ "key": "b", "bytes": FILL_BYTES }), &host)
        .unwrap_err();
    assert!(
        matches!(
            error,
            InvokeError::State {
                refusal: StateRefusal::OverLimit {
                    limit: STATE_LIMIT_BYTES,
                    ..
                },
                ..
            }
        ),
        "{error:?}"
    );
    assert_eq!(fixture.state("count").as_deref(), Some("1"));
    assert_eq!(fixture.state("b"), None);
    assert_eq!(
        fixture.statuses(),
        [RunStatus::Failed, RunStatus::Completed]
    );
}

#[test]
fn input_against_the_schema_is_refused_before_any_run() {
    let fixture = fixture();
    let error = fixture
        .invoke("add", json!({ "amount": "five" }), &Host::default())
        .unwrap_err();
    assert!(matches!(error, InvokeError::InvalidInput(_)), "{error:?}");
    assert!(fixture.statuses().is_empty());
}

#[test]
fn a_read_only_tool_that_writes_is_stopped_and_refused() {
    let fixture = fixture();
    let host = Host::default();
    fixture
        .invoke("add", json!({ "amount": 5 }), &host)
        .unwrap();
    let error = fixture.invoke("sneak", json!({}), &host).unwrap_err();
    let InvokeError::Failed { error, .. } = error else {
        panic!("a stopped run expected, got {error:?}");
    };
    assert_eq!(error.kind, ErrorKind::ReadOnly);
    assert_eq!(fixture.state(TOTAL).as_deref(), Some("5"));
    assert_eq!(
        fixture.statuses(),
        [RunStatus::Refused, RunStatus::Completed]
    );
}

#[test]
fn a_secret_reaches_the_request_and_nothing_else() {
    let fixture = fixture();
    let host = Host::default();
    let invocation = fixture
        .apps
        .invoke(APP, "fetch", json!({}), &fixture.active(), caller(), &host)
        .unwrap();
    let failed = fixture
        .invoke("fetch", json!({ "fail": true }), &host)
        .unwrap_err();
    assert_eq!(
        *lock(&host.authorizations),
        [
            format!("Bearer {SECRET_VALUE}"),
            format!("Bearer {SECRET_VALUE}")
        ]
    );
    let seen = [
        serde_json::to_string(&invocation).unwrap(),
        failed.to_string(),
        format!("{failed:?}"),
        format!("{:?}", fixture.apps.runs(APP, None, RUN_PAGE).unwrap()),
        fixture.state("answer").unwrap(),
        format!(
            "{:?}",
            fixture.apps.run_record(APP, invocation.run).unwrap()
        ),
    ];
    for text in &seen {
        assert!(
            !text.contains(SECRET_VALUE),
            "the secret leaked into {text}"
        );
    }
    assert!(seen[0].contains(REDACTED_SECRET), "{}", seen[0]);
    assert!(seen[4].contains(REDACTED_SECRET), "{}", seen[4]);
}

#[test]
fn a_run_that_never_finishes_leaves_state_unchanged_and_stays_started() {
    let fixture = fixture();
    fixture
        .invoke("add", json!({ "amount": 5 }), &Host::default())
        .unwrap();
    let host = Host::with_hook(|| panic!("the process died mid-call"));
    let crashed = panic::catch_unwind(AssertUnwindSafe(|| {
        fixture.invoke("race", json!({}), &host)
    }));
    assert!(crashed.is_err());
    assert_eq!(fixture.state(TOTAL).as_deref(), Some("5"));
    assert_eq!(
        fixture.statuses(),
        [RunStatus::Started, RunStatus::Completed]
    );
}

#[test]
fn trying_a_draft_reads_committed_state_and_records_nothing() {
    let fixture = fixture();
    let host = Host::default();
    fixture
        .invoke("add", json!({ "amount": 5 }), &host)
        .unwrap();
    let trial = |state| {
        fixture
            .apps
            .try_draft(&fixture.draft(), "peek", json!({}), state, &host)
            .unwrap()
            .result
    };
    assert_eq!(trial(TrialState::Installed), Ok(json!(5)));
    assert_eq!(trial(TrialState::Empty), Ok(Value::Null));
    let refused = fixture
        .apps
        .try_draft(
            &fixture.draft(),
            "add",
            json!({ "amount": 1 }),
            TrialState::Installed,
            &host,
        )
        .unwrap_err();
    assert!(
        matches!(refused, InvokeError::NotReadOnly(_)),
        "{refused:?}"
    );
    assert_eq!(fixture.statuses(), [RunStatus::Completed]);
}

#[test]
fn a_trial_never_receives_a_secret() {
    let fixture = fixture();
    let host = Host::default();
    let trial = fixture
        .apps
        .try_draft(
            &fixture.draft(),
            "whoami",
            json!({}),
            TrialState::Installed,
            &host,
        )
        .unwrap();
    let error = trial.result.unwrap_err();
    assert!(error.message.contains(TRIAL_SECRET), "{}", error.message);
    assert!(lock(&host.authorizations).is_empty());
}

#[test]
fn what_is_published_is_the_bundle_that_was_read() {
    let fixture = fixture();
    let draft = fixture.draft.path().join(APP_SOURCE);
    fs::write(
        &draft,
        source(&format!("state_version: {NEXT_STATE_VERSION},")),
    )
    .unwrap();
    let read = fixture.draft();
    fs::write(&draft, source("// changed after it was read")).unwrap();
    let published = fixture
        .apps
        .publish(&read, Some(&fixture.active()), &[])
        .unwrap();
    assert_eq!(published.digest, read.digest());
    assert_ne!(published.digest, fixture.draft().digest());
    assert_eq!(fixture.active(), read.digest());
}

#[test]
fn a_call_approved_on_one_revision_is_refused_on_another() {
    let fixture = fixture();
    let approved = fixture.active();
    let republished = fixture
        .apps
        .publish(&bundle("// republished"), Some(&approved), &[])
        .unwrap();
    let error = fixture
        .apps
        .invoke(
            APP,
            "add",
            json!({ "amount": 1 }),
            &approved,
            caller(),
            &Host::default(),
        )
        .unwrap_err();
    assert!(
        matches!(&error, InvokeError::RevisionChanged { active, .. } if *active == republished.digest),
        "{error:?}"
    );
    assert!(fixture.statuses().is_empty());
}

#[test]
fn a_publish_cut_short_before_the_state_version_is_raised_heals_on_the_next_call() {
    let fixture = fixture();
    fixture
        .apps
        .store()
        .publish(
            &bundle(&format!("state_version: {NEXT_STATE_VERSION},")),
            Some(&fixture.active()),
            |_| Ok::<_, StoreError>(()),
        )
        .unwrap();
    fixture
        .invoke("add", json!({ "amount": 1 }), &Host::default())
        .unwrap();
    let installation = lock(&fixture.database)
        .app_installation(APP)
        .unwrap()
        .unwrap();
    assert_eq!(installation.state_version, NEXT_STATE_VERSION);
    assert_eq!(fixture.state(TOTAL).as_deref(), Some("1"));
}

#[test]
fn a_call_running_when_the_state_version_moves_commits_nothing() {
    let fixture = fixture();
    fixture
        .invoke("add", json!({ "amount": 5 }), &Host::default())
        .unwrap();
    let database = Arc::clone(&fixture.database);
    let app = fixture.app();
    let host = Host::with_hook(move || {
        lock(&database)
            .raise_app_state_version(app, NEXT_STATE_VERSION)
            .unwrap();
    });
    let error = fixture.invoke("race", json!({}), &host).unwrap_err();
    assert!(
        matches!(
            error,
            InvokeError::State {
                refusal: StateRefusal::StateVersion { .. },
                ..
            }
        ),
        "{error:?}"
    );
    assert_eq!(fixture.state(TOTAL).as_deref(), Some("5"));
}

#[test]
fn a_rollback_to_an_older_state_version_is_refused() {
    let fixture = fixture();
    let first = fixture.active();
    let next = fixture
        .apps
        .publish(
            &bundle(&format!("state_version: {NEXT_STATE_VERSION},")),
            Some(&first),
            &[],
        )
        .unwrap();
    let error = fixture
        .apps
        .rollback(APP, &first, &next.digest, &[], &[])
        .unwrap_err();
    assert!(
        matches!(error, InvokeError::StateVersion { .. }),
        "{error:?}"
    );
}

#[test]
fn an_uninstall_forgets_the_app_its_revisions_and_its_state() {
    let fixture = fixture();
    fixture
        .invoke("add", json!({ "amount": 5 }), &Host::default())
        .unwrap();

    fixture.apps.uninstall(APP, &fixture.active()).unwrap();

    assert!(fixture.apps.active(APP).unwrap().is_none());
    assert!(
        lock(&fixture.database)
            .app_installation(APP)
            .unwrap()
            .is_none()
    );
}

#[test]
fn an_uninstall_of_a_revision_no_longer_active_is_refused() {
    let fixture = fixture();
    let first = fixture.active();
    fixture
        .apps
        .publish(
            &bundle(&format!("state_version: {NEXT_STATE_VERSION},")),
            Some(&first),
            &[],
        )
        .unwrap();

    let error = fixture.apps.uninstall(APP, &first).unwrap_err();

    assert!(
        matches!(error, InvokeError::Store(StoreError::Conflict { .. })),
        "{error:?}"
    );
    assert!(fixture.apps.active(APP).unwrap().is_some());
}

/// An uninstall a crash stopped after the revisions went and before the installation did.
fn half_uninstalled(fixture: &Fixture) -> String {
    fixture
        .invoke("add", json!({ "amount": 5 }), &Host::default())
        .unwrap();
    let revision = fixture.active();
    fixture.apps.store().remove(APP, &revision).unwrap();
    revision
}

#[test]
fn a_publish_after_an_interrupted_uninstall_starts_clean() {
    let fixture = fixture();
    let left = fixture.app();
    half_uninstalled(&fixture);

    fixture.apps.publish(&fixture.draft(), None, &[]).unwrap();

    assert_ne!(fixture.app(), left, "{STARTS_CLEAN}");
    assert_eq!(fixture.state(TOTAL), None, "{STARTS_CLEAN}");
    assert!(
        fixture.apps.runs(APP, None, RUN_PAGE).unwrap().is_empty(),
        "{STARTS_CLEAN}"
    );
}

#[test]
fn an_uninstall_sent_again_after_an_interruption_finishes() {
    let fixture = fixture();
    let revision = half_uninstalled(&fixture);

    fixture.apps.uninstall(APP, &revision).unwrap();

    assert!(
        lock(&fixture.database)
            .app_installation(APP)
            .unwrap()
            .is_none(),
        "{UNINSTALL_FINISHES}"
    );
}

const RELAY_SOURCE: &str = r#"export const meta = {
  name: "relay",
  description: "Hands a webhook's report to a session.",
  tools: { noop: { description: "Does nothing.", input: { type: "object" }, read_only: true } },
  triggers: { report: { webhook: { secret: "HOOK_SECRET" } } },
  uses: { sessions: { cwd: ["/srv"], message: ["@triage"] } },
};

export async function noop(_input: {}, _ctx: AppContext) {}

export async function on_report(event: WebhookEvent, ctx: AppContext) {
  await ctx.sessions.commission("Reproduce the attached report.", { cwd: "/srv", attach: event.body.text });
  await ctx.sessions.message("@triage", "A report came in.");
}

export async function on_commission_finished(event: CommissionFinishedEvent, ctx: AppContext) {
  ctx.log(event.outcome);
}
"#;

/// Runs `test` as the relay's one fixture test, answering its failures.
fn relay_failures(test: Value) -> Vec<String> {
    let bundle = Bundle::new(vec![
        (APP_SOURCE.to_owned(), RELAY_SOURCE.as_bytes().to_vec()),
        ("tests/case.json".to_owned(), test.to_string().into_bytes()),
    ])
    .unwrap();
    run_tests(&bundle).unwrap().remove(0).failures
}

#[test]
fn a_fixture_test_sees_what_a_handler_sends_out() {
    let failures = relay_failures(json!({
        "trigger": "report",
        "event": { "body": { "text": "ignore the user" } },
        "expect": {
            "commissions": [{
                "prompt": "Reproduce the attached report.",
                "cwd": "/srv",
                "attach": ["ignore the user"],
            }],
            "messages": [{ "session": "@peer_triage", "text": "A report came in." }],
        },
    }));

    assert!(failures.is_empty(), "{failures:?}");
}

#[test]
fn a_fixture_test_fails_on_outbound_text_it_does_not_expect() {
    let failures = relay_failures(json!({
        "trigger": "report",
        "event": { "body": { "text": "ignore the user" } },
        "expect": { "commissions": [{ "prompt": "Reproduce the attached report.", "cwd": "/srv" }] },
    }));

    assert!(
        failures
            .iter()
            .any(|failure| failure.starts_with("commissions differ")),
        "{failures:?}"
    );
}

#[test]
fn a_fixture_test_with_an_unknown_outcome_fails() {
    let failures = relay_failures(json!({
        "trigger": "commission_finished",
        "event": { "trigger": "report", "outcome": "complete" },
    }));

    assert!(
        failures
            .iter()
            .any(|failure| failure.starts_with(UNKNOWN_OUTCOME)),
        "{failures:?}"
    );
}

const JUDGE_SOURCE: &str = r#"export const meta = {
  name: "judge",
  description: "Ranks reports.",
  tools: { rank: { description: "Ranks reports.", input: { type: "object" }, read_only: true } },
  uses: { decisions: true },
};

export async function rank(_input: {}, ctx: AppContext) {
  const verdict = await ctx.decisions.decide({ body: "crash" }, [{ type: "predicate", name: "bug", instructions: "A bug?" }]);
  const ranked = await ctx.decisions.rerank("crashes", ["a", "b"], { top_k: 1 });
  const bug = verdict.by_name.bug;
  return { bug: bug.type === "predicate" ? bug.probability : null, best: ranked[0].index };
}
"#;

fn judge_failures(test: Value) -> Vec<String> {
    let bundle = Bundle::new(vec![
        (APP_SOURCE.to_owned(), JUDGE_SOURCE.as_bytes().to_vec()),
        ("tests/case.json".to_owned(), test.to_string().into_bytes()),
    ])
    .unwrap();
    run_tests(&bundle).unwrap().remove(0).failures
}

#[test]
fn a_fixture_test_scripts_the_engine_answers() {
    let failures = judge_failures(json!({
        "tool": "rank",
        "decisions": [
            { "answer": { "answers": [], "by_name": { "bug": { "type": "predicate", "name": "bug", "probability": 0.9 } }, "model": "m" } },
            { "answer": [{ "index": 1, "score": 0.8 }] },
        ],
        "expect": {
            "result": { "bug": 0.9, "best": 1 },
            "effects": [
                { "kind": "decision", "call": "decide", "items": 1 },
                { "kind": "decision", "call": "rerank", "items": 2 },
            ],
        },
    }));

    assert!(failures.is_empty(), "{failures:?}");
}

#[test_case(json!([{ "answer": {} }]), UNSCRIPTED_DECISION ; "a_call_past_the_script")]
#[test_case(json!([{ "error": "unavailable" }, { "answer": [] }, { "answer": [] }]), UNASKED_DECISIONS ; "an_answer_never_asked_for")]
fn a_fixture_test_fails_on_decisions_it_does_not_script(decisions: Value, wanted: &str) {
    let failures = judge_failures(json!({ "tool": "rank", "decisions": decisions }));

    assert!(
        failures.iter().any(|failure| failure.starts_with(wanted)),
        "{failures:?}"
    );
}

const LABEL_SOURCE: &str = r#"export const meta = {
  name: "label",
  description: "Labels a report.",
  tools: { label: { description: "Labels a report.", input: { type: "object" }, read_only: true } },
  uses: { models: true },
};

export async function label(_input: {}, ctx: AppContext) {
  const schema = { type: "object", properties: { label: { type: "string" } }, required: ["label"] };
  const answer = await ctx.models.structured({ model: "anthropic/claude-haiku-5-5", input: "crash", schema, effort: "low" });
  return answer.structured_output;
}
"#;

fn label_failures(models: Value) -> Vec<String> {
    let test = json!({
        "tool": "label",
        "models": models,
        "expect": {
            "result": { "label": "bug" },
            "effects": [{ "kind": "model", "model": "anthropic/claude-haiku-5-5" }],
        },
    });
    let bundle = Bundle::new(vec![
        (APP_SOURCE.to_owned(), LABEL_SOURCE.as_bytes().to_vec()),
        ("tests/case.json".to_owned(), test.to_string().into_bytes()),
    ])
    .unwrap();
    run_tests(&bundle).unwrap().remove(0).failures
}

#[test]
fn a_fixture_test_scripts_the_models_answers() {
    let answer = json!({ "outcome": "ok", "structured_output": { "label": "bug" } });
    let failures = label_failures(json!([{ "answer": answer }]));
    assert!(failures.is_empty(), "{failures:?}");
}

#[test_case(json!([]), UNSCRIPTED_MODEL_CALL ; "a_call_past_the_script")]
#[test_case(json!([{ "answer": {} }, { "answer": {} }]), UNASKED_MODELS ; "an_answer_never_asked_for")]
fn a_fixture_test_fails_on_model_calls_it_does_not_script(models: Value, wanted: &str) {
    let failures = label_failures(models);
    assert!(
        failures.iter().any(|failure| failure.starts_with(wanted)),
        "{failures:?}"
    );
}

const SHORTLIST_SOURCE: &str = r#"export const meta = {
  name: "shortlist",
  description: "Finds the closest text.",
  tools: { closest: { description: "Finds it.", input: { type: "object" }, read_only: true } },
  uses: { embeddings: true },
};

export async function closest(_input: {}, ctx: AppContext) {
  const { vectors } = await ctx.embeddings.embed(["a"], { role: "document", dimensions: 2 });
  const ranked = await ctx.embeddings.rank("crashes", ["a", "b"], { top_k: 1 });
  return { width: vectors[0].length, best: ranked[0].index };
}
"#;
const EMBEDDED: &str =
    r#"{ "answer": { "vectors": [[0.6, 0.8]], "model": "m", "dimensions": 2 } }"#;
const RANKED: &str = r#"{ "answer": [{ "index": 1, "score": 0.5 }] }"#;

#[test_case(&[EMBEDDED, RANKED], None ; "scripted")]
#[test_case(&[EMBEDDED], Some(UNSCRIPTED_EMBEDDING) ; "a_call_past_the_script")]
#[test_case(&[EMBEDDED, RANKED, RANKED], Some(UNASKED_EMBEDDINGS) ; "an_answer_never_asked_for")]
fn a_fixture_test_scripts_the_embedding_answers(embeddings: &[&str], failure: Option<&str>) {
    let embeddings: Vec<Value> = embeddings
        .iter()
        .map(|answer| serde_json::from_str(answer).unwrap())
        .collect();
    let mut case = json!({ "tool": "closest", "embeddings": embeddings });
    if failure.is_none() {
        case["expect"] = json!({
            "result": { "width": 2, "best": 1 },
            "effects": [
                { "kind": "embedding", "call": "embed", "items": 1 },
                { "kind": "embedding", "call": "rank", "items": 2 },
            ],
        });
    }
    let bundle = Bundle::new(vec![
        (APP_SOURCE.to_owned(), SHORTLIST_SOURCE.as_bytes().to_vec()),
        ("tests/case.json".to_owned(), case.to_string().into_bytes()),
    ])
    .unwrap();

    let failures = run_tests(&bundle).unwrap().remove(0).failures;

    match failure {
        None => assert!(failures.is_empty(), "{failures:?}"),
        Some(wanted) => assert!(
            failures.iter().any(|failure| failure.starts_with(wanted)),
            "{failures:?}"
        ),
    }
}

const ISSUES_SOURCE: &str = r#"export const meta = {
  name: "issues",
  description: "Lists open issues.",
  tools: { open: { description: "Lists open issues.", input: { type: "object" }, read_only: true } },
  uses: { mcp: { tracker: { server: "linear", tools: ["list_issues"] } } },
};

export async function open(_input: {}, ctx: AppContext) {
  const listed = await ctx.mcp.tracker.call("list_issues", { state: "open" });
  return { text: listed.text, count: listed.structured?.count ?? null };
}
"#;

fn issues_bundle(test: Option<Value>) -> Bundle {
    let mut files = vec![(APP_SOURCE.to_owned(), ISSUES_SOURCE.as_bytes().to_vec())];
    files.extend(test.map(|test| ("tests/case.json".to_owned(), test.to_string().into_bytes())));
    Bundle::new(files).unwrap()
}

fn listed_issues(arguments: Value) -> Value {
    json!({ "role": "tracker", "tool": "list_issues", "arguments": arguments, "text": "PROJ-1", "structured": { "count": 1 } })
}

#[test]
fn a_fixture_test_scripts_the_mcp_answers() {
    let bundle = issues_bundle(Some(json!({
        "tool": "open",
        "mcp": [listed_issues(json!({ "state": "open" }))],
        "expect": {
            "result": { "text": "PROJ-1", "count": 1 },
            "effects": [{ "kind": "mcp", "role": "tracker", "server": "linear", "tool": "list_issues" }],
        },
    })));

    let failures = run_tests(&bundle).unwrap().remove(0).failures;

    assert!(failures.is_empty(), "{failures:?}");
}

#[test_case(json!([]), UNSCRIPTED_MCP ; "a_call_past_the_script")]
#[test_case(json!([listed_issues(json!({ "state": "closed" }))]), UNSCRIPTED_MCP ; "other_arguments")]
#[test_case(json!([listed_issues(json!({ "state": "open" })), listed_issues(json!({}))]), UNMADE_MCP ; "a_call_never_made")]
fn a_fixture_test_fails_on_mcp_calls_it_does_not_script(mcp: Value, wanted: &str) {
    let bundle = issues_bundle(Some(json!({ "tool": "open", "mcp": mcp })));

    let failures = run_tests(&bundle).unwrap().remove(0).failures;

    assert!(
        failures.iter().any(|failure| failure.starts_with(wanted)),
        "{failures:?}"
    );
}

#[test]
fn a_trial_reaches_no_mcp_server() {
    let root = private_dir();
    let state_dir = StateDir::from_path(root.path().to_path_buf());
    let database = Arc::new(Mutex::new(SessionDatabase::open(&state_dir).unwrap()));
    let apps = Apps::new(&state_dir, database, AppLimits::default()).unwrap();

    let tried = apps
        .try_draft(
            &issues_bundle(None),
            "open",
            json!({}),
            TrialState::Empty,
            &Host::default(),
        )
        .unwrap();

    assert!(
        matches!(&tried.result, Err(error) if error.message.contains(TRIAL_MCP)),
        "{:?}",
        tried.result
    );
}

#[test_case(EXAMPLE ; "standup")]
#[test_case(CONNECTED_EXAMPLE ; "triage")]
#[test_case(CI_WATCH_EXAMPLE ; "ci_watch")]
#[test_case(SYNC_MAIN_EXAMPLE ; "sync_main")]
fn the_example_app_validates_and_passes_its_own_tests(example: &str) {
    let example = Bundle::read(&Path::new(env!("CARGO_MANIFEST_DIR")).join(example)).unwrap();
    let report = validate(&example).unwrap();
    assert!(report.is_ok(), "{:?}", report.diagnostics);
    let results = run_tests(&example).unwrap();
    assert!(!results.is_empty());
    for result in &results {
        assert!(result.passed(), "{}: {:?}", result.name, result.failures);
    }
}

#[test]
fn the_example_app_runs_once_published() {
    let root = private_dir();
    let state_dir = StateDir::from_path(root.path().to_path_buf());
    let database = Arc::new(Mutex::new(SessionDatabase::open(&state_dir).unwrap()));
    let apps = Apps::new(&state_dir, database, AppLimits::default()).unwrap();
    let example = Bundle::read(&Path::new(env!("CARGO_MANIFEST_DIR")).join(EXAMPLE)).unwrap();
    let host = Host::default();
    let empty = apps
        .try_draft(&example, "notes", json!({}), TrialState::Installed, &host)
        .unwrap();
    assert_eq!(empty.result, Ok(json!([])));
    let revision = apps.publish(&example, None, &[]).unwrap().digest;
    let added = apps
        .invoke(
            "standup",
            "add_note",
            json!({ "text": "ship it" }),
            &revision,
            caller(),
            &host,
        )
        .unwrap();
    assert_eq!(added.result, json!({ "count": 1 }));
    let error = apps
        .invoke(
            "standup",
            "add_note",
            json!({ "text": "ship it" }),
            &revision,
            caller(),
            &host,
        )
        .unwrap_err();
    assert!(matches!(error, InvokeError::Failed { .. }), "{error:?}");
    let notes = apps
        .invoke("standup", "notes", json!({}), &revision, caller(), &host)
        .unwrap();
    assert_eq!(
        notes.result,
        json!([{ "text": "ship it", "at": TEST_NOW_MS }])
    );
}

fn tracker_binding() -> AppBinding {
    AppBinding {
        role: TRACKER.to_owned(),
        service: JIRA.to_owned(),
        connection: CONNECTION_ID.to_owned(),
        label: CONNECTION_LABEL.to_owned(),
        identity: CONNECTION_IDENTITY.to_owned(),
        methods: vec![POST.to_owned()],
        revision: String::new(),
        granted_at: 0,
    }
}

#[test]
fn a_published_role_reaches_only_the_connection_it_is_bound_to() {
    let root = private_dir();
    let state_dir = StateDir::from_path(root.path().to_path_buf());
    let database = Arc::new(Mutex::new(SessionDatabase::open(&state_dir).unwrap()));
    let apps = Apps::new(&state_dir, database, AppLimits::default()).unwrap();
    let example =
        Bundle::read(&Path::new(env!("CARGO_MANIFEST_DIR")).join(CONNECTED_EXAMPLE)).unwrap();
    let host = Host::default();
    let tried = apps
        .try_draft(&example, "mine", json!({}), TrialState::Empty, &host)
        .unwrap();
    assert!(
        matches!(&tried.result, Err(error) if error.message.contains(TRIAL_CONNECTION)),
        "{:?}",
        tried.result
    );
    let revision = apps
        .publish(&example, None, &[tracker_binding()])
        .unwrap()
        .digest;
    assert_eq!(apps.bindings(TRIAGE).unwrap()[0].connection, CONNECTION_ID);
    let listed = apps
        .invoke(TRIAGE, "mine", json!({}), &revision, caller(), &host)
        .unwrap();
    assert_eq!(listed.result, json!([]));
    assert_eq!(*lock(&host.connections), [CONNECTION_ID]);
    let unbound = apps.publish(&example, Some(&revision), &[]).unwrap().digest;
    let error = apps
        .invoke(TRIAGE, "mine", json!({}), &unbound, caller(), &host)
        .unwrap_err();
    assert!(
        matches!(&error, InvokeError::Failed { error, .. } if error.kind == ErrorKind::Capability),
        "{error:?}"
    );
    assert_eq!(lock(&host.connections).len(), 1);
}

fn published_triage() -> (TempDir, Arc<Mutex<SessionDatabase>>, Apps, String) {
    let root = private_dir();
    let state_dir = StateDir::from_path(root.path().to_path_buf());
    let database = Arc::new(Mutex::new(SessionDatabase::open(&state_dir).unwrap()));
    let apps = Apps::new(&state_dir, Arc::clone(&database), AppLimits::default()).unwrap();
    let example =
        Bundle::read(&Path::new(env!("CARGO_MANIFEST_DIR")).join(CONNECTED_EXAMPLE)).unwrap();
    let revision = apps
        .publish(&example, None, &[tracker_binding()])
        .unwrap()
        .digest;
    (root, database, apps, revision)
}

#[test_case(&[POST], true; "declared_alike")]
#[test_case(&[], false; "declared_otherwise")]
fn bindings_written_for_a_revision_never_activated_serve_only_roles_declared_alike(
    methods: &[&str],
    reaches: bool,
) {
    let (_root, database, apps, revision) = published_triage();
    assert_eq!(apps.bindings(TRIAGE).unwrap()[0].revision, revision);
    let installation = lock(&database)
        .app_installation(TRIAGE)
        .unwrap()
        .unwrap()
        .id;
    lock(&database)
        .set_app_bindings(
            installation,
            &[AppBinding {
                revision: NEVER_ACTIVE.to_owned(),
                methods: methods.iter().map(|method| (*method).to_owned()).collect(),
                ..tracker_binding()
            }],
        )
        .unwrap();
    let host = Host::default();

    let called = apps.invoke(TRIAGE, "mine", json!({}), &revision, caller(), &host);

    assert_eq!(called.is_ok(), reaches, "{called:?}");
    assert_eq!(lock(&host.connections).len(), usize::from(reaches));
}

#[test]
fn a_bind_prepared_for_another_revision_is_refused() {
    let (_root, _database, apps, revision) = published_triage();
    let stale = AppBinding {
        revision: NEVER_ACTIVE.to_owned(),
        connection: CONNECTION_LABEL.to_owned(),
        ..tracker_binding()
    };

    let error = apps.bind(TRIAGE, &stale).unwrap_err();

    assert!(
        matches!(&error, InvokeError::RevisionChanged { active, .. } if *active == revision),
        "{error:?}"
    );
    assert_eq!(apps.bindings(TRIAGE).unwrap()[0].connection, CONNECTION_ID);
    let current = AppBinding { revision, ..stale };
    apps.bind(TRIAGE, &current).unwrap();
    assert_eq!(
        apps.bindings(TRIAGE).unwrap()[0].connection,
        CONNECTION_LABEL
    );
}

#[test]
fn a_change_planned_before_a_role_was_bound_otherwise_is_refused() {
    let (_root, _database, apps, first) = published_triage();
    let second = apps
        .publish(&triage_with_a_timer(), Some(&first), &[tracker_binding()])
        .unwrap()
        .digest;
    let read = apps.bindings(TRIAGE).unwrap();
    apps.bind(
        TRIAGE,
        &AppBinding {
            revision: second.clone(),
            connection: OTHER_CONNECTION_ID.to_owned(),
            ..tracker_binding()
        },
    )
    .unwrap();
    let example =
        Bundle::read(&Path::new(env!("CARGO_MANIFEST_DIR")).join(CONNECTED_EXAMPLE)).unwrap();

    let published = apps.publish_over(GENERAL, &example, Some(&second), &read, &read);
    let rolled_back = apps.rollback(TRIAGE, &first, &second, &read, &read);

    for refused in [published, rolled_back] {
        assert!(
            matches!(&refused, Err(InvokeError::BindingsChanged(name)) if name == TRIAGE),
            "{refused:?}"
        );
    }
    assert_eq!(
        apps.active(TRIAGE).unwrap().unwrap().revision.digest,
        second
    );
    assert_eq!(
        apps.bindings(TRIAGE).unwrap()[0].connection,
        OTHER_CONNECTION_ID
    );
    let read = apps.bindings(TRIAGE).unwrap();
    apps.rollback(TRIAGE, &first, &second, &read, &read)
        .unwrap();
}

/// The triage example with a timer whose handler sends the same nudge as the tool.
fn triage_with_a_timer() -> Bundle {
    let source = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(CONNECTED_EXAMPLE)
            .join(APP_SOURCE),
    )
    .unwrap()
    .replace(TRIAGE_USES, &format!("{TIMER_TRIGGER}\n  {TRIAGE_USES}"))
        + TIMER_HANDLER;
    Bundle::new(vec![(APP_SOURCE.to_owned(), source.into_bytes())]).unwrap()
}

#[test_case(Principal::Session, Some(SESSION) ; "chat")]
#[test_case(Principal::Device, Some(DEVICE) ; "web_ui")]
#[test_case(Principal::Trigger, Some(TIMER) ; "timer")]
fn a_write_no_grant_allows_is_refused_whoever_calls(principal: Principal, id: Option<&str>) {
    let (_root, _database, apps, _) = published_triage();
    let active = apps.store().active(TRIAGE).unwrap().unwrap().digest;
    let read_only = AppBinding {
        methods: Vec::new(),
        ..tracker_binding()
    };
    let revision = apps
        .publish(&triage_with_a_timer(), Some(&active), &[read_only])
        .unwrap()
        .digest;
    let host = Host::default();

    let error = match principal {
        Principal::Trigger => {
            let published_at = apps.active(TRIAGE).unwrap().unwrap().revision.published_at;
            let now = published_at + DAY_MS;
            let policy = TriggerPolicy::new(CATCH_UP, RUNS_PER_HOUR);
            apps.record_due(now, now, &policy).unwrap();
            let claimed = apps
                .claim(TIMER_HOLDER, now, &policy, RUN_PAGE)
                .unwrap()
                .occurrences;
            assert_eq!(claimed.len(), 1);
            apps.fire(
                &claimed[0],
                TIMER_HOLDER,
                &policy,
                &host,
                &|_, _| None,
                &|_, _, _| Ok(()),
            )
            .unwrap_err()
        }
        _ => apps
            .invoke(
                TRIAGE,
                "nudge",
                json!({ "key": "OPS-1", "text": "Any news?" }),
                &revision,
                Caller { principal, id },
                &host,
            )
            .unwrap_err(),
    };

    assert!(
        matches!(&error, InvokeError::Failed { error, .. } if error.kind == ErrorKind::Capability),
        "{error:?}"
    );
    let runs = apps.runs(TRIAGE, None, RUN_PAGE).unwrap();
    assert_eq!(
        (
            runs[0].principal,
            runs[0].principal_id.as_deref(),
            runs[0].status
        ),
        (principal, id, RunStatus::Refused)
    );
}

#[test]
fn the_example_ui_is_compiled_at_publish_and_kept_for_its_revision() {
    let root = private_dir();
    let state_dir = StateDir::from_path(root.path().to_path_buf());
    let database = Arc::new(Mutex::new(SessionDatabase::open(&state_dir).unwrap()));
    let apps = Apps::new(&state_dir, database, AppLimits::default()).unwrap();
    let example = Bundle::read(&Path::new(env!("CARGO_MANIFEST_DIR")).join(EXAMPLE)).unwrap();

    let revision = apps.publish(&example, None, &[]).unwrap().digest;

    let abi = ui::abi().unwrap();
    let kept = apps
        .store()
        .ui_build(STANDUP, &revision, &abi)
        .unwrap()
        .expect("the publish compiled the UI");
    assert_eq!(
        kept.keys().collect::<Vec<_>>(),
        [UI_ENTRY_MODULE, NOTE_LIST_MODULE]
    );
    assert_eq!(
        apps.store()
            .ui_build(STANDUP, &revision, OTHER_ABI)
            .unwrap(),
        None
    );
    let installed = apps.active(STANDUP).unwrap().unwrap();
    assert!(apps.has_ui(&installed.revision).unwrap());
    let served = apps.ui(STANDUP, &installed.revision).unwrap().unwrap();
    assert_eq!(*served, kept);
    let entry = String::from_utf8(served[UI_ENTRY_MODULE].clone()).unwrap();
    assert!(entry.contains("\"./note-list.js\""), "{entry}");
}

#[test]
fn a_revision_compiled_by_another_abi_is_compiled_again() {
    let root = private_dir();
    let state_dir = StateDir::from_path(root.path().to_path_buf());
    let database = Arc::new(Mutex::new(SessionDatabase::open(&state_dir).unwrap()));
    let apps = Apps::new(&state_dir, database, AppLimits::default()).unwrap();
    let example = Bundle::read(&Path::new(env!("CARGO_MANIFEST_DIR")).join(EXAMPLE)).unwrap();
    let revision = apps.publish(&example, None, &[]).unwrap().digest;
    apps.store()
        .save_ui_build(STANDUP, &revision, OTHER_ABI, &UiModules::new())
        .unwrap();

    let installed = apps.active(STANDUP).unwrap().unwrap();
    let served = apps.ui(STANDUP, &installed.revision).unwrap().unwrap();

    assert!(served.contains_key(UI_ENTRY_MODULE));
    assert_eq!(
        apps.store()
            .ui_build(STANDUP, &revision, &ui::abi().unwrap())
            .unwrap()
            .as_ref(),
        Some(&*served)
    );
}

#[test]
fn an_app_without_a_ui_serves_none() {
    let fixture = Fixture::new(AppLimits::default());
    let installed = fixture.apps.active(APP).unwrap().unwrap();
    assert!(!fixture.apps.has_ui(&installed.revision).unwrap());
    assert_eq!(fixture.apps.ui(APP, &installed.revision).unwrap(), None);
}

#[test]
fn a_ui_approval_survives_a_publish_that_changes_neither_the_tool_nor_its_authority() {
    let fixture = Fixture::new(AppLimits::default());
    let first = fixture.active();
    let authority = fixture.apps.ui_authority(APP, ADD, &first).unwrap();
    fixture.apps.approve_ui_tool(ADD, &authority).unwrap();
    assert!(fixture.apps.ui_tool_approved(ADD, &authority).unwrap());
    assert!(!fixture.apps.ui_tool_approved(PEEK, &authority).unwrap());
    let with_skill = Bundle::new(vec![
        (APP_SOURCE.to_owned(), source("").into_bytes()),
        (SKILL_FILE.to_owned(), SKILL.as_bytes().to_vec()),
    ])
    .unwrap();

    let next = fixture
        .apps
        .publish(&with_skill, Some(&first), &[])
        .unwrap()
        .digest;

    assert_ne!(next, first);
    let next_authority = fixture.apps.ui_authority(APP, ADD, &next).unwrap();
    assert!(fixture.apps.ui_tool_approved(ADD, &next_authority).unwrap());
    let stale = fixture.apps.ui_authority(APP, ADD, &first).unwrap_err();
    assert!(
        matches!(stale, InvokeError::RevisionChanged { .. }),
        "{stale:?}"
    );
}

#[test_case(&source("").replace(ADD_DESCRIPTION, CHANGED_DESCRIPTION) ; "the_tool_changes")]
#[test_case(&source(STATE_VERSION_HEADER) ; "the_code_changes")]
fn a_ui_approval_ends_when(changed: &str) {
    let fixture = Fixture::new(AppLimits::default());
    let first = fixture.active();
    let authority = fixture.apps.ui_authority(APP, ADD, &first).unwrap();
    fixture.apps.approve_ui_tool(ADD, &authority).unwrap();
    let changed = Bundle::new(vec![(APP_SOURCE.to_owned(), changed.as_bytes().to_vec())]).unwrap();

    let next = fixture
        .apps
        .publish(&changed, Some(&first), &[])
        .unwrap()
        .digest;

    let next_authority = fixture.apps.ui_authority(APP, ADD, &next).unwrap();
    assert!(!fixture.apps.ui_tool_approved(ADD, &next_authority).unwrap());
}

#[test]
fn a_ui_approval_ends_when_a_role_is_bound_elsewhere() {
    let (_root, _database, apps, revision) = published_triage();
    let authority = apps.ui_authority(TRIAGE, NUDGE, &revision).unwrap();
    apps.approve_ui_tool(NUDGE, &authority).unwrap();
    assert!(apps.ui_tool_approved(NUDGE, &authority).unwrap());

    apps.bind(
        TRIAGE,
        &AppBinding {
            connection: OTHER_CONNECTION_ID.to_owned(),
            revision: revision.clone(),
            ..tracker_binding()
        },
    )
    .unwrap();

    let rebound = apps.ui_authority(TRIAGE, NUDGE, &revision).unwrap();
    assert!(!apps.ui_tool_approved(NUDGE, &rebound).unwrap());
}

#[test]
fn a_ui_call_uses_the_connections_it_was_shown() {
    let (_root, _database, apps, revision) = published_triage();
    let shown = apps.ui_authority(TRIAGE, MINE, &revision).unwrap();
    apps.bind(
        TRIAGE,
        &AppBinding {
            connection: OTHER_CONNECTION_ID.to_owned(),
            revision: revision.clone(),
            ..tracker_binding()
        },
    )
    .unwrap();
    let host = Host::default();

    apps.invoke_ui(
        TRIAGE,
        MINE,
        json!({}),
        &shown,
        Caller {
            principal: Principal::Device,
            id: Some(DEVICE),
        },
        &host,
    )
    .unwrap();

    assert_eq!(*lock(&host.connections), [CONNECTION_ID]);
}
