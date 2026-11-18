//! Runs automation firings as TypeScript on Workcell's JavaScript runtime.
//!
//! A script is its `export const meta` header and an async function body. [`Program::check`]
//! type checks it against [`DECLARATIONS`], with `args` typed from `meta.args` and `event` from
//! `meta.triggers`, and strips it to JavaScript. [`run_firing`] runs it in a fresh guest restored
//! from one image of the prelude. Every host function first makes a synchronous `check` call,
//! where the engine reads its arguments through the taint choke point, checks capabilities and
//! the per-firing limits, and may end the firing; the action itself is an asynchronous host call
//! the engine performs in issue order and journals in the firing's script run.

use std::collections::{BTreeMap, VecDeque};
use std::convert::Infallible;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use jiff::civil::Weekday;
use jiff::tz::TimeZone;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use url::Url;
use workcell_js_runtime::{
    CallId, Category, Checker, DurableRun, Ending, Entry, HostCall, Image, Journal, JournalSink,
    Limits, Location, Phase, Runtime, Settlement, SourceMap, StartRecord, State, Stop, Surface,
    Termination, source_digest,
};

use crate::args::type_declaration;
use crate::event::{Event, EventDetail};
use crate::host::{
    ActionKind, ActionReply, ActionRequest, AutomationHost, CallSite, DeliveryMode, Failure,
    FailureKind, GitCompare, GoalRequest, HostError, HttpMethod, HttpPayload, HttpRequest,
    HttpTarget, Interruption, MAX_EXPIRES, MAX_HTTP_TIMEOUT, MessageRequest, PublishReceipt,
    SendReceipt, SendRequest, WorkflowRequest,
};
use crate::limits::LimitRefusal;
use crate::matcher::{publish_allowed, send_allowed};
use crate::meta::{AutomationMeta, MetaError, TriggerKind, parse_script};
use crate::schedule::resolve_timezone;
use crate::state::{StateError, apply_merge_patch, check_state, merge_patch};
use crate::untrusted::{
    BROKEN_TOKEN, BrokenToken, DERIVED_EXCEEDED, HANDLE_TAG, Handles, MethodError, Resolved,
    StoreError, UNTRUSTED_TAG, Untrusted, plain_text,
};

pub const DEFAULT_WALL_TIME: Duration = Duration::from_secs(120);
/// QuickJS interrupt polls, one per about 5,000 loop iterations: about 0.15 s of busy loop. The
/// tested examples fire in under one poll and a firing that scans 500 JSON records takes about
/// ten, so this leaves the heaviest of them 200 times its cost.
pub const DEFAULT_POLLS: u64 = 2_000;
pub const DEFAULT_MEMORY_BYTES: usize = 64 << 20;
pub const DEFAULT_MAX_ACTIONS: u32 = 32;
pub const DEFAULT_MAX_LOGS: u32 = 64;
pub const DEFAULT_MAX_DELIVERIES: u32 = 4;

const PRELUDE: &str = include_str!("prelude.js");
/// The host API every automation is checked against.
pub const DECLARATIONS: &str = include_str!("automation.d.ts");
const BYTES_PER_MIB: usize = 1024 * 1024;
const MICROS_PER_MILLI: i64 = 1_000;
const MILLIS_PER_SECOND: i64 = 1_000;
const ISO_FORMAT: &str = "%Y-%m-%dT%H:%M:%S%:z";
const WEEKDAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
const LINE_BREAKS: [char; 2] = ['\r', '\n'];
const MAX_GIT_QUERIES: u32 = 4;
const AUTOMATION_ERROR: &str = "AutomationError";
const SUFFIX: &str = "\n})().then(() => state);";

const FN_MESSAGE: &str = "message";
const FN_SET_GOAL: &str = "set_goal";
const FN_SKIP: &str = "skip";
const FN_RELEASE: &str = "release";
const FN_NOTIFY: &str = "notify";
const FN_HTTP: &str = "http";
const FN_REPLY: &str = "reply";
const FN_SEND: &str = "send";
const FN_PUBLISH: &str = "publish";
const FN_BROADCAST: &str = "broadcast";
const FN_START_WORKFLOW: &str = "start_workflow";
const FN_PAUSE: &str = "pause_automations";
const FN_DONE: &str = "done";
const FN_NOW: &str = "now";
const FN_GIT_COMPARE: &str = "git_compare";
const FN_LOG: &str = "log";
/// Every host function a script can call.
pub const HOST_FUNCTIONS: [&str; 16] = [
    FN_MESSAGE,
    FN_SET_GOAL,
    FN_SKIP,
    FN_RELEASE,
    FN_NOTIFY,
    FN_HTTP,
    FN_REPLY,
    FN_SEND,
    FN_PUBLISH,
    FN_BROADCAST,
    FN_START_WORKFLOW,
    FN_PAUSE,
    FN_DONE,
    FN_NOW,
    FN_GIT_COMPARE,
    FN_LOG,
];

const SYNC_INPUTS: &str = "inputs";
const SYNC_STATE: &str = "state";
const SYNC_NOW: &str = "now";
const SYNC_UNTRUSTED: &str = "untrusted";
const SYNC_CHECK: &str = "check";
const SYNC_END: &str = "end";
const SYNC_ADOPT: &str = "adopt";
const SYNC_FAILURE: &str = "failure";

const OPT_ATTACH: &str = "attach";
const OPT_DELIVERY: &str = "delivery";
const OPT_EXPIRES: &str = "expires";
const OPT_CONTINUATION_LIMIT: &str = "continuation_limit";
const OPT_REPLACE: &str = "replace";
const OPT_REPLY_TO: &str = "reply_to";
const OPT_AGENT_BUDGET: &str = "agent_budget";
const OPT_METHOD: &str = "method";
const OPT_URL: &str = "url";
const OPT_URL_ENV: &str = "url_env";
const OPT_QUERY: &str = "query";
const OPT_HEADERS: &str = "headers";
const OPT_BEARER_ENV: &str = "bearer_env";
const OPT_SECRET_HEADERS: &str = "secret_headers";
const OPT_JSON: &str = "json";
const OPT_BODY: &str = "body";
const OPT_TIMEOUT: &str = "timeout";
const MESSAGE_OPTIONS: [&str; 3] = [OPT_ATTACH, OPT_DELIVERY, OPT_EXPIRES];
const GOAL_OPTIONS: [&str; 3] = [OPT_CONTINUATION_LIMIT, OPT_REPLACE, OPT_EXPIRES];
const SEND_OPTIONS: [&str; 1] = [OPT_REPLY_TO];
const WORKFLOW_OPTIONS: [&str; 1] = [OPT_AGENT_BUDGET];
const HTTP_OPTIONS: [&str; 10] = [
    OPT_METHOD,
    OPT_URL,
    OPT_URL_ENV,
    OPT_QUERY,
    OPT_HEADERS,
    OPT_BEARER_ENV,
    OPT_SECRET_HEADERS,
    OPT_JSON,
    OPT_BODY,
    OPT_TIMEOUT,
];

pub const UNTRUSTED_INSTRUCTIONS: &str = "message() and set_goal() take trusted text only: text \
    built from an untrusted value cannot become this session's instructions; show it to the \
    model with the `attach` option instead";
pub const NO_CONSUMED_MESSAGE: &str =
    "reply() and release() need a consumed message: a message_received trigger with consume: true";
pub const NO_REPLY_TARGET: &str = "the consumed message came from a script, which takes no reply";
pub const NO_REPLY_CAPABILITY: &str = "reply() needs messaging.reply: true in the header";
pub const POLLS_EXCEEDED: &str = "the firing used up its compute budget";
pub const WALL_TIME_EXCEEDED: &str = "the firing ran past its wall-time limit";
pub const ACTIONS_EXCEEDED: &str = "the firing exceeded its limit of actions";
pub const LOGS_EXCEEDED: &str = "the firing exceeded its limit of log lines";
pub const DELIVERIES_EXCEEDED: &str = "the firing exceeded its limit of message and set_goal calls";
pub const GIT_QUERIES_EXCEEDED: &str = "the firing exceeded its limit of git_compare queries";
pub const STACK_EXCEEDED: &str = "the firing recursed too deeply";
pub const NEVER_SETTLES: &str =
    "the firing awaits a promise nothing will settle, so it can never finish";
const STATE_NOT_COMMITTED: &str = "state was not committed";
const UNREADABLE_INPUT: &str = "the firing's inputs could not be read";
const UNEXPECTED_REPLY: &str = "the host answered with a reply of another kind";
const CLOCK_OUT_OF_RANGE: &str = "the clock is out of range";
const URL_TARGET: &str = "http() takes exactly one of url and url_env";
const PAYLOAD_CONFLICT: &str = "http() takes json or body, not both";
const METHOD_REQUIRED: &str = "http() needs a method: GET, POST, PUT, PATCH or DELETE";
const LINE_BREAK_IN_HEADER: &str = "header names and values cannot hold line breaks";
const UNKNOWN_CALL: &str = "the guest made a call the engine does not know";

/// Bounds on one firing. The automation's own limits are the host's, asked through `admit`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FiringLimits {
    /// QuickJS interrupt polls, the deterministic compute budget.
    pub polls: u64,
    /// Host calls included.
    pub wall_time: Duration,
    pub memory_bytes: usize,
    /// Requests other than `log`.
    pub max_actions: u32,
    pub max_logs: u32,
    /// `message` and `set_goal` together.
    pub max_deliveries: u32,
}

/// One firing: the program, what it answers, and the session it runs in.
pub struct Firing<'a> {
    pub program: &'a Program,
    pub event: &'a Event,
    /// The committed state as tagged JSON: an object, empty before the first commit.
    pub state: &'a Value,
    /// Resolved by `args::resolve`.
    pub args: &'a Map<String, Value>,
    pub host: &'a dyn AutomationHost,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FiringOutcome {
    pub end: FiringEnd,
    /// Present only when the firing committed and changed the state.
    pub state: Option<StateChange>,
    /// QuickJS interrupt polls the firing used.
    pub polls: u64,
    /// Whether `admit` charged the firing as acting.
    pub charged: bool,
    /// Requests the host performed, logs aside.
    pub actions: u32,
    pub logs: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "end", content = "detail", rename_all = "snake_case")]
pub enum FiringEnd {
    /// Ran to the end, returned, or called `done()`.
    Completed,
    Skipped {
        reason: String,
    },
    /// Handed the consumed message back to normal delivery.
    Released {
        reason: String,
    },
    /// An uncaught failure or script error.
    Failed(FiringError),
    /// A policy refusal or a per-firing limit, which no `catch` intercepts.
    Stopped(FiringError),
    /// The automation's limits refused its first charging action.
    Limited(LimitRefusal),
    Interrupted(Interruption),
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StateChange {
    /// The state to commit, as tagged JSON.
    pub state: Value,
    /// The RFC 7396 merge patch from the state the firing loaded.
    pub patch: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FiringError {
    pub kind: ErrorKind,
    pub message: String,
    pub line: Option<u32>,
    pub column: Option<u32>,
}

/// Serialized as the kind's name alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(untagged)]
pub enum ErrorKind {
    Failure(FailureKind),
    Stop(StopKind),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StopKind {
    /// An origin, secret, target, topic or workflow the header does not declare.
    Capability,
    /// Untrusted text given to `message()` or `set_goal()`.
    Untrusted,
    /// A broken untrusted token, at any host function.
    Placeholder,
    /// `reply()` or `release()` without a consumed message.
    NoConsumedMessage,
    /// Compute, wall time, memory, actions, log lines or deliveries.
    FiringLimit,
    /// Policy the host enforces.
    Refused,
    /// The host broke the ABI or the runtime failed: not the script's doing.
    Internal,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EngineError {
    #[error(transparent)]
    Meta(#[from] MetaError),
    #[error("the script does not type-check:\n{0}")]
    Check(String),
    #[error("the JavaScript runtime is unavailable: {0}")]
    Unavailable(String),
}

/// An automation script ready to fire: its header, its body as JavaScript, and the image and
/// limits it runs under.
#[derive(Clone)]
pub struct Program {
    meta: AutomationMeta,
    javascript: String,
    origin: Arc<Origin>,
    image: Image,
    limits: FiringLimits,
}

/// Where the JavaScript came from in the author's script. The body keeps its lines, and the
/// inputs prefix shares line 1 with the header.
struct Origin {
    source_map: SourceMap,
    prefix_chars: u32,
}

/// What a firing ends with from inside the script, beyond what the runtime reports.
#[derive(Debug, Clone)]
enum Halt {
    Skip {
        reason: String,
        state: Value,
    },
    Release {
        reason: String,
        state: Value,
    },
    Done {
        site: CallSite,
        reason: String,
        state: Value,
    },
    Stop(FiringError),
}

/// What `reply()` and `release()` may act on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Consumed {
    Nothing,
    /// A script sent it, so there is no one to reply to.
    FromScript,
    FromSession,
}

/// A checked request waiting for the host call that carries it.
#[derive(Debug, Clone)]
enum Pending {
    Action(CallSite, Box<ActionRequest>),
    GitCompare(String),
}

/// Why a check refused: a catchable failure, or an end of the firing.
enum Refusal {
    Invalid(String),
    Failure(FailureKind, String),
    Stop(StopKind, String),
}

/// What the synchronous calls and the driver share during one firing.
struct Shared {
    handles: Handles,
    meta: AutomationMeta,
    limits: FiringLimits,
    consumed: Consumed,
    timezone: TimeZone,
    event: Value,
    args: Value,
    loaded: Value,
    now_ms: i64,
    /// Checked requests in check order, which is the order their host calls are issued in.
    pending: VecDeque<Pending>,
    actions: u32,
    logs: u32,
    deliveries: u32,
    git_queries: u32,
    halt: Option<Halt>,
    origin: Arc<Origin>,
    /// Where in the script the synchronous call being served was made.
    site: Option<Location>,
}

/// The guest's synchronous calls.
struct Session(Arc<Mutex<Shared>>);

/// An options object whose keys the call accepts, read one key at a time. `null` counts as
/// absent.
struct Options(Map<String, Value>);

/// Discards the journal, for dry runs and smoke runs.
pub struct Discard;

/// Runs one firing's host calls on the caller's thread.
struct Driver<'a> {
    host: &'a dyn AutomationHost,
    shared: Arc<Mutex<Shared>>,
    deadline: Instant,
    charged: bool,
    /// The `done()` action, performed once the run has ended.
    done: Option<(CallSite, ActionRequest)>,
}

/// How performing a host call went: the settlement, or the end of the firing.
type Performed = Result<Result<String, String>, FiringEnd>;

static IMAGES: Mutex<Vec<Image>> = Mutex::new(Vec::new());

impl Default for FiringLimits {
    fn default() -> Self {
        Self {
            polls: DEFAULT_POLLS,
            wall_time: DEFAULT_WALL_TIME,
            memory_bytes: DEFAULT_MEMORY_BYTES,
            max_actions: DEFAULT_MAX_ACTIONS,
            max_logs: DEFAULT_MAX_LOGS,
            max_deliveries: DEFAULT_MAX_DELIVERIES,
        }
    }
}

impl FiringLimits {
    fn runtime(&self) -> Limits {
        Limits {
            polls: self.polls,
            wall_time: self.wall_time,
            memory_bytes: self.memory_bytes,
            host_calls: self.max_actions + self.max_logs + MAX_GIT_QUERIES + 1,
            ..Limits::default()
        }
    }
}

impl FiringEnd {
    /// Completed, skipped and released firings commit their state; the rest discard it.
    pub const fn commits(&self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Skipped { .. } | Self::Released { .. }
        )
    }
}

impl FiringError {
    fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            line: None,
            column: None,
        }
    }

    fn stop(kind: StopKind, message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Stop(kind), message)
    }

    fn at(self, location: Option<&Location>) -> Self {
        Self {
            line: location.map(|location| location.line),
            column: location.map(|location| location.column),
            ..self
        }
    }
}

impl Origin {
    /// `location` in the snippet as the author's script has it.
    fn authored(&self, mut location: Location) -> Location {
        if location.line == 1 {
            location.column = location.column.saturating_sub(self.prefix_chars).max(1);
        }
        location
    }

    /// Where in the script the innermost frame of `stack` is.
    fn locate(&self, stack: &str) -> Option<Location> {
        self.source_map
            .locate(stack)
            .map(|location| self.authored(location))
    }
}

impl std::fmt::Display for FiringError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.kind.as_str())?;
        if let Some(line) = self.line {
            write!(formatter, " at line {line}")?;
        }
        if let Some(column) = self.column {
            write!(formatter, ", column {column}")?;
        }
        write!(formatter, ": {}", self.message)
    }
}

impl ErrorKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Failure(kind) => kind.as_str(),
            Self::Stop(kind) => kind.as_str(),
        }
    }
}

impl StopKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Capability => "capability",
            Self::Untrusted => "untrusted",
            Self::Placeholder => "placeholder",
            Self::NoConsumedMessage => "no_consumed_message",
            Self::FiringLimit => "firing_limit",
            Self::Refused => "refused",
            Self::Internal => "internal",
        }
    }
}

impl From<BrokenToken> for Refusal {
    fn from(_: BrokenToken) -> Self {
        Self::Stop(StopKind::Placeholder, BROKEN_TOKEN.to_owned())
    }
}

impl JournalSink for Discard {
    type Error = Infallible;

    fn issued(&mut self, _: &[(CallId, Entry)]) -> Result<(), Infallible> {
        Ok(())
    }

    fn settled(&mut self, _: CallId, _: &Settlement) -> Result<(), Infallible> {
        Ok(())
    }

    fn finish(&mut self, _: &Ending) -> Result<(), Infallible> {
        Ok(())
    }
}

/// Starts compiling the runtime, the default image and the type checker in the background.
pub fn warm() {
    workcell_js_runtime::warm();
    Checker::warm();
    smol::spawn(image(FiringLimits::default())).detach();
}

/// The process's image of the prelude for `limits`, prepared on first use.
async fn image(limits: FiringLimits) -> Result<Image, EngineError> {
    let runtime_limits = limits.runtime();
    if let Some(image) = lock(&IMAGES)
        .iter()
        .find(|image| image.fingerprint().limits == runtime_limits)
    {
        return Ok(image.clone());
    }
    let unavailable =
        |error: workcell_js_runtime::Error| EngineError::Unavailable(error.to_string());
    let runtime = Runtime::shared().await.map_err(unavailable)?;
    let image = smol::unblock(move || Image::prepare(&runtime, PRELUDE, runtime_limits))
        .await
        .map_err(unavailable)?;
    lock(&IMAGES).push(image.clone());
    Ok(image)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Program {
    /// Reads the header and type checks the script under the default limits. Any type error
    /// refuses it, each at its line and column.
    pub async fn check(source: &str) -> Result<Self, EngineError> {
        Self::check_with(source, FiringLimits::default()).await
    }

    pub async fn check_with(source: &str, limits: FiringLimits) -> Result<Self, EngineError> {
        let (meta, body) = parse_script(source)?;
        let prefix = inputs_prefix(&meta);
        let snippet = format!("{prefix}{body}{SUFFIX}");
        let image = image(limits.clone()).await?;
        let unavailable =
            |error: workcell_js_runtime::Error| EngineError::Unavailable(error.to_string());
        let checker = Checker::shared(&|_: Phase| {}).await.map_err(unavailable)?;
        let progress: Arc<dyn workcell_js_runtime::PhaseSink> = Arc::new(|_: Phase| {});
        let checked =
            smol::unblock(move || checker.check_and_strip(DECLARATIONS, &snippet, &progress))
                .await
                .map_err(unavailable)?;
        let origin = Origin {
            source_map: checked.source_map,
            prefix_chars: u32::try_from(prefix.chars().count()).unwrap_or(u32::MAX),
        };
        let errors: Vec<String> = checked
            .diagnostics
            .into_iter()
            .filter(|diagnostic| diagnostic.category == Category::Error)
            .map(|mut diagnostic| {
                diagnostic.location = diagnostic
                    .location
                    .map(|location| origin.authored(location));
                diagnostic.to_string()
            })
            .collect();
        match checked.javascript {
            Some(javascript) if errors.is_empty() => Ok(Self {
                meta,
                javascript,
                origin: Arc::new(origin),
                image,
                limits,
            }),
            _ => Err(EngineError::Check(errors.join("\n"))),
        }
    }

    pub fn meta(&self) -> &AutomationMeta {
        &self.meta
    }

    pub fn limits(&self) -> &FiringLimits {
        &self.limits
    }

    /// What a firing's journal starts from.
    pub fn start_record(&self, seed: u64, start_unix_ms: u64) -> StartRecord {
        StartRecord {
            surface: Surface::Automation,
            seed,
            start_unix_ms,
            deadline_unix_ms: None,
            fingerprint: self.image.fingerprint().digest(),
            source: source_digest(&self.javascript),
            store: None,
        }
    }
}

/// The first line's prefix: `args` and `event` typed for this automation, and the body wrapped
/// so that the run's result is the state it leaves. It shares line 1 with the header, so every
/// line of the body keeps its number.
fn inputs_prefix(meta: &AutomationMeta) -> String {
    let mut events: Vec<&str> = Vec::new();
    for trigger in &meta.triggers {
        let name = event_type(trigger.kind());
        if !events.contains(&name) {
            events.push(name);
        }
    }
    format!(
        "const {{ args, event }} = __inputs as {{ args: {}; event: {} }}; return (async (): Promise<void> => {{ ",
        type_declaration(&meta.args),
        events.join(" | ")
    )
}

const fn event_type(kind: TriggerKind) -> &'static str {
    match kind {
        TriggerKind::Armed => "ArmedEvent",
        TriggerKind::Idle => "IdleEvent",
        TriggerKind::NeedsInput => "NeedsInputEvent",
        TriggerKind::GoalFinished => "GoalFinishedEvent",
        TriggerKind::MessageReceived => "MessageReceivedEvent",
        TriggerKind::WorkFinished => "WorkFinishedEvent",
        TriggerKind::WorkflowFinished => "WorkflowFinishedEvent",
        TriggerKind::CommissionFinished => "CommissionFinishedEvent",
        TriggerKind::Schedule => "ScheduleEvent",
    }
}

/// The host functions `source` calls by name, in [`HOST_FUNCTIONS`] order.
pub fn called_host_functions(source: &str) -> Vec<&'static str> {
    let mut called = Vec::new();
    let bytes = source.as_bytes();
    let identifier = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$';
    let mut index = 0;
    while index < bytes.len() {
        if !identifier(bytes[index]) {
            index += 1;
            continue;
        }
        let start = index;
        while index < bytes.len() && identifier(bytes[index]) {
            index += 1;
        }
        let name = &source[start..index];
        let member = source[..start].trim_end().ends_with('.');
        let call = source[index..].trim_start().starts_with('(');
        if call
            && !member
            && let Some(function) = HOST_FUNCTIONS.iter().find(|function| **function == name)
            && !called.contains(function)
        {
            called.push(*function);
        }
    }
    HOST_FUNCTIONS
        .into_iter()
        .filter(|function| called.contains(function))
        .collect()
}

/// Runs one firing to its end on the calling thread, which it blocks. `journal` starts from
/// [`Program::start_record`], whose seed mints the firing's tokens; `sink` keeps it.
pub fn run_firing<S: JournalSink + 'static>(
    firing: Firing<'_>,
    journal: Journal,
    sink: S,
) -> FiringOutcome {
    let Firing {
        program,
        event,
        state,
        args,
        host,
    } = firing;
    if let Err(error) = check_state(state) {
        return ended(FiringEnd::Stopped(FiringError::stop(
            StopKind::Internal,
            format!("{UNREADABLE_INPUT}: {error}"),
        )));
    }
    let shared = Arc::new(Mutex::new(Shared {
        handles: Handles::new(journal.start().seed),
        meta: program.meta.clone(),
        limits: program.limits.clone(),
        consumed: consumed(event),
        timezone: resolve_timezone(program.meta.timezone.as_deref())
            .unwrap_or_else(|_| TimeZone::system()),
        event: event.to_tagged(),
        args: Value::Object(args.clone()),
        loaded: state.clone(),
        now_ms: host.now_ms(),
        pending: VecDeque::new(),
        actions: 0,
        logs: 0,
        deliveries: 0,
        git_queries: 0,
        halt: None,
        origin: Arc::clone(&program.origin),
        site: None,
    }));
    let session = Session(Arc::clone(&shared));
    let opened = DurableRun::open(
        &program.image,
        &program.javascript,
        journal,
        move |name: &str, args: &str| session.call(name, args),
        sink,
        |_: &HostCall| false,
        unix_micros(host.now_ms()),
    );
    let mut driver = Driver {
        host,
        shared,
        deadline: Instant::now() + program.limits.wall_time,
        charged: false,
        done: None,
    };
    let (mut durable, mut step) = match opened {
        Ok(opened) => opened,
        Err(error) => return driver.outcome(internal(error.to_string()), None, 0),
    };
    host.watch(durable.stop_handle());
    let mut queue: VecDeque<HostCall> = VecDeque::new();
    let state = loop {
        queue.extend(step.dispatch.drain(..));
        if step.state != State::Pending {
            break Ok(step.state);
        }
        let Some(call) = queue.pop_front() else {
            break Ok(State::Pending);
        };
        let settlement = match driver.perform() {
            Ok(settlement) => settlement,
            Err(end) => break Err(end),
        };
        driver.refresh_clock();
        let at = unix_micros(lock(&driver.shared).now_ms);
        step = match durable.settle(call.id, settlement.as_deref().map_err(String::as_str), at) {
            Ok(step) => step,
            Err(error) => break Err(internal(error.to_string())),
        };
    };
    let polls = durable.polls();
    let (end, written) = match state {
        Ok(state) => driver.end_of(state),
        Err(end) => {
            let _ = durable.cancel();
            (end, None)
        }
    };
    let end = driver.drain(end, queue);
    driver.outcome(end, written, polls)
}

fn consumed(event: &Event) -> Consumed {
    match &event.detail {
        EventDetail::MessageReceived(message) if message.consumed => match message.sender {
            Some(_) => Consumed::FromSession,
            None => Consumed::FromScript,
        },
        _ => Consumed::Nothing,
    }
}

fn unix_micros(unix_ms: i64) -> u64 {
    u64::try_from(unix_ms.saturating_mul(MICROS_PER_MILLI)).unwrap_or_default()
}

fn internal(message: String) -> FiringEnd {
    FiringEnd::Stopped(FiringError::stop(StopKind::Internal, message))
}

fn ended(end: FiringEnd) -> FiringOutcome {
    FiringOutcome {
        end,
        state: None,
        polls: 0,
        charged: false,
        actions: 0,
        logs: 0,
    }
}

impl Driver<'_> {
    fn refresh_clock(&self) {
        lock(&self.shared).now_ms = self.host.now_ms();
    }

    /// Performs the next host call: asks `admit` before the first charging action, then the
    /// host.
    fn perform(&mut self) -> Performed {
        if let Some(interruption) = self.host.interrupted() {
            return Err(FiringEnd::Interrupted(interruption));
        }
        if Instant::now() >= self.deadline {
            return Err(FiringEnd::Stopped(FiringError::stop(
                StopKind::FiringLimit,
                WALL_TIME_EXCEEDED,
            )));
        }
        let pending = lock(&self.shared).pending.pop_front();
        match pending {
            Some(Pending::Action(site, request)) => self.act(site, *request),
            Some(Pending::GitCompare(base)) => Ok(match self.host.git_compare(&base) {
                Ok(comparison) => Ok(git_reply(comparison).to_string()),
                Err(failure) => Err(failure_json(&failure).to_string()),
            }),
            None => Err(internal(UNKNOWN_CALL.to_owned())),
        }
    }

    fn act(&mut self, site: CallSite, request: ActionRequest) -> Performed {
        if request.kind().charges() && !self.charged {
            self.host.admit().map_err(FiringEnd::Limited)?;
            self.charged = true;
        }
        let kind = request.kind();
        match self.host.act(site, request) {
            Ok(reply) => reply_json(kind, reply).map(|reply| Ok(reply.to_string())),
            Err(HostError::Failure(failure)) => Ok(Err(failure_json(&failure).to_string())),
            Err(HostError::Refused(message)) => Err(FiringEnd::Stopped(FiringError::stop(
                StopKind::Refused,
                message,
            ))),
            Err(HostError::Interrupted(interruption)) => Err(FiringEnd::Interrupted(interruption)),
        }
    }

    /// The end a settled run reached, and the state it left when that commits.
    fn end_of(&mut self, state: State) -> (FiringEnd, Option<Value>) {
        let limits = lock(&self.shared).limits.clone();
        let stopped = |message: String| {
            (
                FiringEnd::Stopped(FiringError::stop(StopKind::FiringLimit, message)),
                None,
            )
        };
        match state {
            State::Fulfilled(json) => (
                FiringEnd::Completed,
                json.and_then(|json| serde_json::from_str(&json).ok()),
            ),
            State::Rejected(thrown) => (FiringEnd::Failed(self.rejected(&thrown)), None),
            State::Pending => (
                FiringEnd::Failed(FiringError::new(
                    ErrorKind::Failure(FailureKind::Script),
                    NEVER_SETTLES,
                )),
                None,
            ),
            State::Terminated(Termination::Host(reason)) => match lock(&self.shared).halt.take() {
                Some(Halt::Skip { reason, state }) => (FiringEnd::Skipped { reason }, Some(state)),
                Some(Halt::Release { reason, state }) => {
                    (FiringEnd::Released { reason }, Some(state))
                }
                Some(Halt::Done {
                    site,
                    reason,
                    state,
                }) => {
                    self.done = Some((site, ActionRequest::Done { reason }));
                    (FiringEnd::Completed, Some(state))
                }
                Some(Halt::Stop(error)) => (FiringEnd::Stopped(error), None),
                None => (internal(reason), None),
            },
            State::Terminated(Termination::PollBudget) => stopped(POLLS_EXCEEDED.to_owned()),
            State::Terminated(Termination::WallTime) => stopped(WALL_TIME_EXCEEDED.to_owned()),
            State::Terminated(Termination::MemoryCap) => stopped(format!(
                "the firing needed more than {} MiB of memory",
                limits.memory_bytes / BYTES_PER_MIB
            )),
            State::Terminated(Termination::HostCallCap) => stopped(ACTIONS_EXCEEDED.to_owned()),
            State::Terminated(Termination::StackOverflow) => stopped(STACK_EXCEEDED.to_owned()),
            State::Terminated(Termination::Cancelled) => (
                FiringEnd::Interrupted(self.host.interrupted().unwrap_or(Interruption::Shutdown)),
                None,
            ),
        }
    }

    /// Performs the calls the script started but the run ended before, results unseen, as an
    /// eager call starts when it is made. A firing that was interrupted performs nothing more;
    /// a refusal while draining ends a committing firing as that refusal.
    fn drain(&mut self, end: FiringEnd, queue: VecDeque<HostCall>) -> FiringEnd {
        if matches!(end, FiringEnd::Interrupted(_)) {
            return end;
        }
        let mut end = end;
        for _ in queue {
            if let Err(refusal) = self.perform() {
                if end.commits() {
                    end = refusal;
                }
                break;
            }
        }
        end
    }

    fn outcome(&mut self, end: FiringEnd, written: Option<Value>, polls: u64) -> FiringOutcome {
        let mut end = end;
        if end.commits()
            && let Some((site, request)) = self.done.take()
            && let Err(refusal) = self.act(site, request)
        {
            end = refusal;
        }
        let mut state = None;
        if end.commits()
            && let Some(written) = written
        {
            let shared = lock(&self.shared);
            match commit(&shared.handles, &shared.loaded, &written) {
                Ok(change) => state = change,
                Err(error) => {
                    end = FiringEnd::Failed(FiringError::new(
                        ErrorKind::Failure(FailureKind::Script),
                        format!("{STATE_NOT_COMMITTED}: {error}"),
                    ));
                }
            }
        }
        let shared = lock(&self.shared);
        FiringOutcome {
            end,
            state,
            polls,
            charged: self.charged,
            actions: shared.actions,
            logs: shared.logs,
        }
    }

    /// A rejection as the firing's error: a host failure keeps its kind, even rethrown, and
    /// any other error is a script error. Tokens in the text read as what they stand for. The
    /// stack places it: at the innermost frame in the script, or for a failed host call, at
    /// the call.
    fn rejected(&self, thrown: &str) -> FiringError {
        let shared = lock(&self.shared);
        let headline = thrown.lines().next().unwrap_or_default();
        let failure = headline
            .strip_prefix(AUTOMATION_ERROR)
            .and_then(|rest| rest.strip_prefix(": "))
            .and_then(|message| Some((shared.handles.failure_kind(message)?, message)));
        let (kind, message) = match failure {
            Some((kind, message)) => (kind, message),
            None => (FailureKind::Script, headline),
        };
        let message = shared
            .handles
            .resolve(message)
            .map_or_else(|_| message.to_owned(), |resolved| resolved.text);
        FiringError::new(ErrorKind::Failure(kind), message)
            .at(shared.origin.locate(thrown).as_ref())
    }
}

/// The committed state: what the script left, stored, applied to what it loaded as a merge
/// patch, so a key set to `null` is removed and the patch reproduces the state exactly.
fn commit(
    handles: &Handles,
    loaded: &Value,
    written: &Value,
) -> Result<Option<StateChange>, CommitError> {
    let written = handles.store(written)?;
    let mut state = loaded.clone();
    apply_merge_patch(&mut state, &merge_patch(loaded, &written));
    check_state(&state)?;
    Ok((state != *loaded).then(|| StateChange {
        patch: merge_patch(loaded, &state),
        state,
    }))
}

#[derive(Debug, thiserror::Error)]
enum CommitError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    State(#[from] StateError),
}

/// A host reply as the guest's JSON, its untrusted fields wrapped, which the journal keeps.
fn reply_json(kind: ActionKind, reply: ActionReply) -> Result<Value, FiringEnd> {
    let unexpected = || internal(UNEXPECTED_REPLY.to_owned());
    Ok(match (kind, reply) {
        (
            ActionKind::Message
            | ActionKind::Notify
            | ActionKind::Pause
            | ActionKind::Done
            | ActionKind::Log,
            ActionReply::Done,
        ) => Value::Null,
        (ActionKind::SetGoal, ActionReply::GoalSet(goal)) => json!({ "condition": goal.condition }),
        (ActionKind::Http, ActionReply::Http(response)) => json!({
            "status": response.status,
            "body": Untrusted::Text(response.body),
            "json": response.json.map(Untrusted::Json),
        }),
        (ActionKind::Reply | ActionKind::Send, ActionReply::Sent(receipt)) => sent_reply(receipt),
        (ActionKind::Publish | ActionKind::Broadcast, ActionReply::Published(receipt)) => {
            published_reply(receipt)
        }
        (ActionKind::StartWorkflow, ActionReply::WorkflowStarted(started)) => {
            json!({ "run_id": started.run_id, "name": started.name })
        }
        _ => return Err(unexpected()),
    })
}

fn sent_reply(receipt: SendReceipt) -> Value {
    json!({
        "status": receipt.status,
        "message_id": receipt.message_id,
        "reason": receipt.reason,
    })
}

fn published_reply(receipt: PublishReceipt) -> Value {
    let recipients: Vec<Value> = receipt
        .recipients
        .into_iter()
        .map(|recipient| {
            json!({
                "name": recipient.name,
                "title": Untrusted::Text(recipient.title),
                "status": recipient.status,
                "reason": recipient.reason,
            })
        })
        .collect();
    json!({
        "message_id": receipt.message_id,
        "audience": receipt.audience,
        "recipients": recipients,
        "skipped": receipt.skipped,
        "queued": receipt.queued,
    })
}

fn git_reply(comparison: Option<GitCompare>) -> Value {
    let Some(comparison) = comparison else {
        return Value::Null;
    };
    json!({
        "branch": comparison.branch,
        "head": comparison.head,
        "base_head": comparison.base_head,
        "ahead": comparison.ahead,
        "behind": comparison.behind,
        "operation": comparison.operation,
    })
}

/// A failure as the guest's JSON: its kind, and its message untrusted, as it may quote the
/// outside world.
pub fn failure_json(failure: &Failure) -> Value {
    json!({ "kind": failure.kind, "message": Untrusted::text(failure.message.clone()) })
}

/// Reads back a failure that [`failure_json`] wrote.
pub fn failure_from_json(json: &Value) -> Option<Failure> {
    let kind = serde_json::from_value(json.get("kind")?.clone()).ok()?;
    let message = json.get("message")?.get(UNTRUSTED_TAG)?.as_str()?;
    Some(Failure::new(kind, message))
}

/// Strings and keys of a plain value with their token delimiters replaced.
fn plain_value(value: &Value) -> Value {
    match value {
        Value::String(text) => Value::String(plain_text(text).into_owned()),
        Value::Array(items) => items.iter().map(plain_value).collect(),
        Value::Object(entries) => entries
            .iter()
            .map(|(key, item)| (plain_text(key).into_owned(), plain_value(item)))
            .collect::<Map<_, _>>()
            .into(),
        other => other.clone(),
    }
}

impl Session {
    fn call(&self, name: &str, args: &str) -> Result<String, Stop> {
        let mut args: Vec<Value> = serde_json::from_str(args).map_err(|error| Stop {
            reason: format!("the prelude sent {name} arguments that are not JSON: {error}"),
        })?;
        let mut shared = lock(&self.0);
        let stack = match name {
            SYNC_CHECK | SYNC_END if args.len() > 1 => Some(args.remove(1)),
            _ => None,
        };
        shared.site = stack
            .as_ref()
            .and_then(Value::as_str)
            .and_then(|stack| shared.origin.locate(stack));
        let reply = match name {
            SYNC_INPUTS => {
                let event = shared.event.clone();
                let args = plain_value(&shared.args);
                Ok(json!({ "args": args, "event": shared.handles.adopt_tagged(&event) }))
            }
            SYNC_STATE => {
                let loaded = shared.loaded.clone();
                Ok(shared.handles.adopt_tagged(&loaded))
            }
            SYNC_NOW => shared.now(),
            SYNC_UNTRUSTED => shared.untrusted(&args),
            SYNC_CHECK => shared.check(&args),
            SYNC_END => shared.end(&args),
            SYNC_ADOPT => Ok(adopt(&mut shared.handles, args.first())),
            SYNC_FAILURE => Ok(adopt_failure(&mut shared.handles, args.first())),
            other => Err(Refusal::Stop(
                StopKind::Internal,
                format!("the prelude made an unknown synchronous call {other}"),
            )),
        };
        match reply {
            Ok(value) => Ok(json!({ "ok": value }).to_string()),
            Err(Refusal::Invalid(message)) => Ok(caught(
                &mut shared.handles,
                FailureKind::InvalidArgument,
                &message,
            )),
            Err(Refusal::Failure(kind, message)) => Ok(caught(&mut shared.handles, kind, &message)),
            Err(Refusal::Stop(kind, message)) => {
                if shared.halt.is_none() {
                    let error = FiringError::stop(kind, message.clone()).at(shared.site.as_ref());
                    shared.halt = Some(Halt::Stop(error));
                }
                Err(Stop { reason: message })
            }
        }
    }
}

/// A settled call's JSON text as the guest reads it, its wrapped values handles.
fn adopt(handles: &mut Handles, json: Option<&Value>) -> Value {
    let parsed = json
        .and_then(Value::as_str)
        .and_then(|text| serde_json::from_str::<Value>(text).ok())
        .unwrap_or(Value::Null);
    handles.adopt_tagged(&parsed)
}

/// A rejected call's text as the guest's failure: its kind, and its message a handle that
/// remembers the kind.
fn adopt_failure(handles: &mut Handles, json: Option<&Value>) -> Value {
    let text = json.and_then(Value::as_str).unwrap_or_default();
    let failure = serde_json::from_str::<Value>(text)
        .ok()
        .as_ref()
        .and_then(failure_from_json)
        .unwrap_or_else(|| Failure::new(FailureKind::Unavailable, text));
    let token = handles.adopt_failure(failure.kind, &failure.message);
    json!({ "kind": failure.kind, "message": { HANDLE_TAG: token } })
}

/// A refusal the script may catch, as the prelude's error reply.
fn caught(handles: &mut Handles, kind: FailureKind, message: &str) -> String {
    let token = handles.adopt_failure(kind, message);
    json!({ "err": { "kind": kind, "message": { HANDLE_TAG: token } } }).to_string()
}

type Checked<T> = Result<T, Refusal>;

impl Shared {
    fn now(&self) -> Checked<Value> {
        let zoned = Timestamp::from_millisecond(self.now_ms)
            .map_err(|error| {
                Refusal::Stop(StopKind::Internal, format!("{CLOCK_OUT_OF_RANGE}: {error}"))
            })?
            .to_zoned(self.timezone.clone());
        let tz = self
            .timezone
            .iana_name()
            .map_or_else(|| zoned.offset().to_string(), str::to_owned);
        Ok(json!({
            "unix": self.now_ms.div_euclid(MILLIS_PER_SECOND),
            "iso": zoned.strftime(ISO_FORMAT).to_string(),
            "date": zoned.date().to_string(),
            "weekday": weekday_name(zoned.weekday()),
            "hour": zoned.hour(),
            "minute": zoned.minute(),
            "tz": tz,
        }))
    }

    fn untrusted(&mut self, args: &[Value]) -> Checked<Value> {
        let token = args.first().and_then(Value::as_str).unwrap_or_default();
        let method = args.get(1).and_then(Value::as_str).unwrap_or_default();
        let rest = args.get(2..).unwrap_or_default();
        self.handles
            .call(token, method, rest)
            .map_err(|error| match error {
                MethodError::Broken(broken) => broken.into(),
                MethodError::Invalid(message) => Refusal::Invalid(message),
                MethodError::Exhausted => {
                    Refusal::Stop(StopKind::FiringLimit, DERIVED_EXCEEDED.to_owned())
                }
            })
    }

    /// Checks one host function's arguments and the firing's capabilities and limits, and
    /// holds the request for the host call that follows.
    fn check(&mut self, args: &[Value]) -> Checked<Value> {
        let function = args.first().and_then(Value::as_str).unwrap_or_default();
        let arg = |index: usize| args.get(index + 1).unwrap_or(&Value::Null);
        let pending = match function {
            FN_GIT_COMPARE => {
                if self.git_queries >= MAX_GIT_QUERIES {
                    return Err(Refusal::Stop(
                        StopKind::FiringLimit,
                        GIT_QUERIES_EXCEEDED.to_owned(),
                    ));
                }
                self.git_queries += 1;
                Pending::GitCompare(self.text(arg(0), FN_GIT_COMPARE)?.text)
            }
            _ => {
                let request = self.request(function, arg(0), arg(1), arg(2))?;
                self.authorize(&request)?;
                let kind = request.kind();
                self.within_limits(kind)?;
                let site = self.count(kind);
                Pending::Action(site, Box::new(request))
            }
        };
        let journaled = match &pending {
            Pending::Action(_, request) => request.to_journal(),
            Pending::GitCompare(base) => json!({ "kind": FN_GIT_COMPARE, "base": base }),
        };
        self.pending.push_back(pending);
        Ok(journaled)
    }

    fn request(
        &self,
        function: &str,
        first: &Value,
        second: &Value,
        third: &Value,
    ) -> Checked<ActionRequest> {
        Ok(match function {
            FN_MESSAGE => self.message(first, second)?,
            FN_SET_GOAL => self.set_goal(first, second)?,
            FN_NOTIFY => ActionRequest::Notify {
                text: self.text(first, FN_NOTIFY)?.text,
            },
            FN_HTTP => self.http(first)?,
            FN_REPLY => ActionRequest::Reply {
                text: self.text(first, FN_REPLY)?.text,
            },
            FN_SEND => {
                let mut options = Options::read(FN_SEND, third, &SEND_OPTIONS)?;
                ActionRequest::Send(SendRequest {
                    to: self.text(first, FN_SEND)?.text,
                    text: self.text(second, FN_SEND)?.text,
                    reply_to: options
                        .take(OPT_REPLY_TO)
                        .map(|value| self.text(&value, OPT_REPLY_TO).map(|text| text.text))
                        .transpose()?,
                })
            }
            FN_PUBLISH => ActionRequest::Publish {
                topic: self.text(first, FN_PUBLISH)?.text,
                text: self.text(second, FN_PUBLISH)?.text,
            },
            FN_BROADCAST => ActionRequest::Broadcast {
                text: self.text(first, FN_BROADCAST)?.text,
            },
            FN_START_WORKFLOW => {
                let mut options = Options::read(FN_START_WORKFLOW, third, &WORKFLOW_OPTIONS)?;
                ActionRequest::StartWorkflow(WorkflowRequest {
                    name: self.text(first, FN_START_WORKFLOW)?.text,
                    args: self.plain_json(second)?,
                    agent_budget: options
                        .take(OPT_AGENT_BUDGET)
                        .map(|value| positive(&value, OPT_AGENT_BUDGET))
                        .transpose()?,
                })
            }
            FN_PAUSE => ActionRequest::Pause {
                reason: self.text(first, FN_PAUSE)?.text,
            },
            FN_LOG => ActionRequest::Log {
                text: self.text(first, FN_LOG)?.text,
            },
            other => {
                return Err(Refusal::Stop(
                    StopKind::Internal,
                    format!("{other} is not a host function"),
                ));
            }
        })
    }

    /// The end of the firing `skip()`, `release()` or `done()` asks for, with the state the
    /// script left.
    fn end(&mut self, args: &[Value]) -> Checked<Value> {
        let kind = args.first().and_then(Value::as_str).unwrap_or_default();
        let reason = self.text(args.get(1).unwrap_or(&Value::Null), kind)?.text;
        let state = args.get(2).cloned().unwrap_or(Value::Null);
        let halt = match kind {
            FN_SKIP => Halt::Skip { reason, state },
            FN_RELEASE if self.consumed == Consumed::Nothing => {
                return Err(Refusal::Stop(
                    StopKind::NoConsumedMessage,
                    NO_CONSUMED_MESSAGE.to_owned(),
                ));
            }
            FN_RELEASE => Halt::Release { reason, state },
            FN_DONE => {
                self.within_limits(ActionKind::Done)?;
                let site = self.count(ActionKind::Done);
                Halt::Done {
                    site,
                    reason,
                    state,
                }
            }
            other => {
                return Err(Refusal::Stop(
                    StopKind::Internal,
                    format!("{other} is not an ending"),
                ));
            }
        };
        self.halt = Some(halt);
        Err(Refusal::Stop(StopKind::Internal, format!("{kind}()")))
    }

    /// The choke point for a text argument: tokens resolved, and their presence reported.
    fn text(&self, value: &Value, what: &str) -> Checked<Resolved> {
        match value {
            Value::String(text) => Ok(self.handles.resolve(text)?),
            other => Err(Refusal::Invalid(format!(
                "{what} must be text, got {}",
                type_name(other)
            ))),
        }
    }

    /// Text that becomes this session's instructions, which must be trusted.
    fn instructions(&self, value: &Value, what: &str) -> Checked<String> {
        let resolved = self.text(value, what)?;
        if resolved.untrusted {
            return Err(Refusal::Stop(
                StopKind::Untrusted,
                UNTRUSTED_INSTRUCTIONS.to_owned(),
            ));
        }
        Ok(resolved.text)
    }

    /// A value as the plain JSON an outgoing payload carries, tokens resolved.
    fn plain_json(&self, value: &Value) -> Checked<Value> {
        Ok(self.handles.resolve_value(value)?.0)
    }

    fn duration(&self, value: &Value, option: &str, max: Duration) -> Checked<Duration> {
        let text = self.text(value, option)?.text;
        let duration = humantime::parse_duration(&text).map_err(|_| {
            Refusal::Invalid(format!(
                "{option} must be a duration such as \"10m\", got {text:?}"
            ))
        })?;
        if duration.is_zero() || duration > max {
            return Err(Refusal::Invalid(format!(
                "{option} must be more than 0s and at most {}",
                humantime::format_duration(max)
            )));
        }
        Ok(duration)
    }

    fn text_map(&self, value: &Value, option: &str) -> Checked<BTreeMap<String, String>> {
        let Value::Object(entries) = value else {
            return Err(Refusal::Invalid(format!("{option} must be an object")));
        };
        entries
            .iter()
            .map(|(key, value)| {
                Ok((
                    self.handles.resolve(key)?.text,
                    self.text(value, option)?.text,
                ))
            })
            .collect()
    }

    fn header_map(&self, value: &Value, option: &str) -> Checked<BTreeMap<String, String>> {
        let headers = self.text_map(value, option)?;
        if headers
            .iter()
            .any(|(name, value)| name.contains(LINE_BREAKS) || value.contains(LINE_BREAKS))
        {
            return Err(Refusal::Invalid(format!(
                "{option}: {LINE_BREAK_IN_HEADER}"
            )));
        }
        Ok(headers)
    }

    fn message(&self, text: &Value, options: &Value) -> Checked<ActionRequest> {
        let text = self.instructions(text, FN_MESSAGE)?;
        let mut options = Options::read(FN_MESSAGE, options, &MESSAGE_OPTIONS)?;
        let attach = options
            .take(OPT_ATTACH)
            .map(|value| self.plain_json(&value))
            .transpose()?;
        let delivery = options
            .take(OPT_DELIVERY)
            .map(|value| {
                let name = self.text(&value, OPT_DELIVERY)?.text;
                named::<DeliveryMode>(&name).ok_or_else(|| {
                    Refusal::Invalid(format!(
                        "{OPT_DELIVERY} must be \"next\" or \"guide\", got {name:?}"
                    ))
                })
            })
            .transpose()?
            .unwrap_or_default();
        let expires = options
            .take(OPT_EXPIRES)
            .map(|value| self.duration(&value, OPT_EXPIRES, MAX_EXPIRES))
            .transpose()?;
        Ok(ActionRequest::Message(MessageRequest {
            text,
            attach,
            delivery,
            expires,
        }))
    }

    fn set_goal(&self, condition: &Value, options: &Value) -> Checked<ActionRequest> {
        let condition = self.instructions(condition, FN_SET_GOAL)?;
        let mut options = Options::read(FN_SET_GOAL, options, &GOAL_OPTIONS)?;
        let continuation_limit = options
            .take(OPT_CONTINUATION_LIMIT)
            .map(|value| positive(&value, OPT_CONTINUATION_LIMIT))
            .transpose()?;
        let replace = options
            .take(OPT_REPLACE)
            .map(|value| {
                value
                    .as_bool()
                    .ok_or_else(|| Refusal::Invalid(format!("{OPT_REPLACE} must be true or false")))
            })
            .transpose()?
            .unwrap_or_default();
        let expires = options
            .take(OPT_EXPIRES)
            .map(|value| self.duration(&value, OPT_EXPIRES, MAX_EXPIRES))
            .transpose()?;
        Ok(ActionRequest::SetGoal(GoalRequest {
            condition,
            continuation_limit,
            replace,
            expires,
        }))
    }

    fn http(&self, request: &Value) -> Checked<ActionRequest> {
        let mut options = Options::read(FN_HTTP, request, &HTTP_OPTIONS)?;
        let method = options
            .take(OPT_METHOD)
            .ok_or_else(|| Refusal::Invalid(METHOD_REQUIRED.to_owned()))?;
        let method = self.text(&method, OPT_METHOD)?.text;
        let method = named::<HttpMethod>(&method.to_ascii_uppercase())
            .ok_or_else(|| Refusal::Invalid(format!("{METHOD_REQUIRED}, not {method:?}")))?;
        let target = match (options.take(OPT_URL), options.take(OPT_URL_ENV)) {
            (Some(url), None) => {
                let url = self.text(&url, OPT_URL)?.text;
                Url::parse(&url).map_err(|error| {
                    Refusal::Invalid(format!("{OPT_URL} {url:?} is not a URL: {error}"))
                })?;
                HttpTarget::Url(url)
            }
            (None, Some(name)) => HttpTarget::UrlEnv(self.text(&name, OPT_URL_ENV)?.text),
            _ => return Err(Refusal::Invalid(URL_TARGET.to_owned())),
        };
        let query = options
            .take(OPT_QUERY)
            .map(|value| self.text_map(&value, OPT_QUERY))
            .transpose()?
            .unwrap_or_default();
        let headers = options
            .take(OPT_HEADERS)
            .map(|value| self.header_map(&value, OPT_HEADERS))
            .transpose()?
            .unwrap_or_default();
        let bearer_env = options
            .take(OPT_BEARER_ENV)
            .map(|value| self.text(&value, OPT_BEARER_ENV).map(|text| text.text))
            .transpose()?;
        let secret_headers = options
            .take(OPT_SECRET_HEADERS)
            .map(|value| self.header_map(&value, OPT_SECRET_HEADERS))
            .transpose()?
            .unwrap_or_default();
        let payload = match (options.take(OPT_JSON), options.take(OPT_BODY)) {
            (Some(_), Some(_)) => return Err(Refusal::Invalid(PAYLOAD_CONFLICT.to_owned())),
            (Some(json), None) => Some(HttpPayload::Json(self.plain_json(&json)?)),
            (None, Some(body)) => Some(HttpPayload::Body(self.text(&body, OPT_BODY)?.text)),
            (None, None) => None,
        };
        let timeout = options
            .take(OPT_TIMEOUT)
            .map(|value| self.duration(&value, OPT_TIMEOUT, MAX_HTTP_TIMEOUT))
            .transpose()?
            .unwrap_or(MAX_HTTP_TIMEOUT);
        Ok(ActionRequest::Http(HttpRequest {
            method,
            target,
            query,
            headers,
            bearer_env,
            secret_headers,
            payload,
            timeout,
        }))
    }

    /// The header's capabilities, and the consumed message `reply()` answers.
    fn authorize(&self, request: &ActionRequest) -> Checked<()> {
        let messaging = &self.meta.messaging;
        let refusal = match request {
            ActionRequest::Http(http) => self.http_refusal(http),
            ActionRequest::Reply { .. } => return self.reply_target(),
            ActionRequest::Send(send) => (!send_allowed(messaging, &send.to))
                .then(|| format!("{FN_SEND}() may reach only messaging.send, not {}", send.to)),
            ActionRequest::Publish { topic, .. } => (!publish_allowed(messaging, Some(topic)))
                .then(|| format!("{FN_PUBLISH}() may use only messaging.publish, not {topic}")),
            ActionRequest::Broadcast { .. } => (!publish_allowed(messaging, None))
                .then(|| format!("{FN_BROADCAST}() needs \"broadcast\" in messaging.publish")),
            ActionRequest::StartWorkflow(run) => {
                (!self.meta.workflows.contains(&run.name)).then(|| {
                    format!(
                        "{FN_START_WORKFLOW}() may start only meta.workflows, not {}",
                        run.name
                    )
                })
            }
            ActionRequest::Message(_)
            | ActionRequest::SetGoal(_)
            | ActionRequest::Notify { .. }
            | ActionRequest::Pause { .. }
            | ActionRequest::Done { .. }
            | ActionRequest::Log { .. } => None,
        };
        refusal.map_or(Ok(()), |message| {
            Err(Refusal::Stop(StopKind::Capability, message))
        })
    }

    fn http_refusal(&self, request: &HttpRequest) -> Option<String> {
        if let HttpTarget::Url(url) = &request.target {
            let origin = Url::parse(url)
                .map(|url| url.origin().ascii_serialization())
                .unwrap_or_default();
            if !self.meta.network.contains(&origin) {
                return Some(format!(
                    "{FN_HTTP}() may reach only the origins in meta.network, not {origin}"
                ));
            }
        }
        let url_env = match &request.target {
            HttpTarget::UrlEnv(name) => Some(name),
            HttpTarget::Url(_) => None,
        };
        url_env
            .into_iter()
            .chain(&request.bearer_env)
            .chain(request.secret_headers.values())
            .find(|name| !self.meta.secrets.contains(name))
            .map(|name| {
                format!("{FN_HTTP}() may read only the variables in meta.secrets, not {name}")
            })
    }

    fn reply_target(&self) -> Checked<()> {
        if !self.meta.messaging.reply {
            return Err(Refusal::Stop(
                StopKind::Capability,
                NO_REPLY_CAPABILITY.to_owned(),
            ));
        }
        match self.consumed {
            Consumed::Nothing => Err(Refusal::Stop(
                StopKind::NoConsumedMessage,
                NO_CONSUMED_MESSAGE.to_owned(),
            )),
            Consumed::FromScript => Err(Refusal::Failure(
                FailureKind::NoReplyTarget,
                NO_REPLY_TARGET.to_owned(),
            )),
            Consumed::FromSession => Ok(()),
        }
    }

    fn within_limits(&self, kind: ActionKind) -> Checked<()> {
        let limits = &self.limits;
        let exceeded = if kind == ActionKind::Log {
            (self.logs >= limits.max_logs).then_some(LOGS_EXCEEDED)
        } else if self.actions >= limits.max_actions {
            Some(ACTIONS_EXCEEDED)
        } else {
            (kind.delivers() && self.deliveries >= limits.max_deliveries)
                .then_some(DELIVERIES_EXCEEDED)
        };
        exceeded.map_or(Ok(()), |message| {
            Err(Refusal::Stop(StopKind::FiringLimit, message.to_owned()))
        })
    }

    /// Counts a checked request and returns its place in call order.
    fn count(&mut self, kind: ActionKind) -> CallSite {
        let site = CallSite {
            seq: self.actions + self.logs,
            line: self.site.as_ref().map(|site| site.line),
            column: self.site.as_ref().map(|site| site.column),
        };
        if kind == ActionKind::Log {
            self.logs += 1;
        } else {
            self.actions += 1;
        }
        if kind.delivers() {
            self.deliveries += 1;
        }
        site
    }
}

impl Options {
    fn read(function: &str, value: &Value, accepted: &[&str]) -> Checked<Self> {
        let entries = match value {
            Value::Null => Map::new(),
            Value::Object(entries) => entries.clone(),
            _ => {
                return Err(Refusal::Invalid(format!(
                    "{function}() takes its options as an object"
                )));
            }
        };
        if let Some(key) = entries.keys().find(|key| !accepted.contains(&key.as_str())) {
            return Err(Refusal::Invalid(format!(
                "{function}() has no option `{key}`; expected one of {}",
                accepted.join(", ")
            )));
        }
        Ok(Self(entries))
    }

    fn take(&mut self, key: &str) -> Option<Value> {
        self.0.remove(key).filter(|value| !value.is_null())
    }
}

/// The unit enum a script names by its serde name.
fn named<T: DeserializeOwned>(name: &str) -> Option<T> {
    serde_json::from_value(Value::String(name.to_owned())).ok()
}

fn positive(value: &Value, option: &str) -> Checked<u32> {
    value
        .as_u64()
        .and_then(|number| u32::try_from(number).ok())
        .filter(|number| *number > 0)
        .ok_or_else(|| Refusal::Invalid(format!("{option} must be a positive integer")))
}

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "text",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

fn weekday_name(day: Weekday) -> &'static str {
    WEEKDAYS[usize::from(day.to_monday_zero_offset().unsigned_abs())]
}

#[cfg(test)]
mod tests;
