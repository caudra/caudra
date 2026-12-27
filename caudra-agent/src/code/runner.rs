//! The boundary between the gateway and whatever executes a snippet.
//!
//! The agent defines it and Caudra installs the JavaScript runner ([`super::js::JsRunner`]). The
//! script language is the runner's business; the gateway only answers the [`ScriptHost`]
//! questions: what the snippet can call, and what a call returns.

use std::{
    any::Any,
    collections::BTreeMap,
    fmt,
    future::{Future, ready},
    pin::Pin,
    sync::{Arc, OnceLock},
    time::Duration,
};

use async_lock::{Mutex as AsyncMutex, MutexGuardArc};
use caudra_config::limits::Refusal;
use caudra_storage::StateDir;
use caudra_storage::id::SessionId;
use serde_json::{Map, Value};

use super::output::Unobserved;
use crate::cancel::CancelToken;
use crate::tools::ToolFailure;
use crate::tools::registry::ToolError;

const NO_RESUME: &str = "this code runner keeps no journal to resume a run from";
const NO_REATTACH: &str = "this host cannot wait again on work an earlier attempt started";

pub type ScriptReply = Result<Value, ScriptError>;
/// A deferred call. It must do nothing until first polled: a call the snippet never awaits is
/// dropped unpolled.
pub type ScriptFuture = Pin<Box<dyn Future<Output = ScriptReply> + Send>>;
pub type RunFuture = Pin<Box<dyn Future<Output = ScriptOutcome> + Send>>;

static INSTALLED: OnceLock<Arc<dyn ScriptRunner>> = OnceLock::new();

/// What a name the snippet reads resolves to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScriptName {
    /// An object whose members are looked up and called through the host.
    Namespace,
    Function,
    /// Not defined. The message, when given, replaces the interpreter's own.
    Undefined(Option<String>),
}

/// One call the snippet made. `namespace` is set for a member of a [`ScriptName::Namespace`].
#[derive(Clone, Debug, PartialEq)]
pub struct ScriptCall {
    pub namespace: Option<String>,
    pub name: String,
    pub args: Vec<Value>,
    pub kwargs: Map<String, Value>,
    /// How long the call may run once it is let through, never past the run's deadline.
    pub timeout: Option<Duration>,
    /// `{run_id}:{call_id}`, the same on every attempt at the call, so a module can make a
    /// repeated call land on what the first did. `None` for a call no snippet's run made.
    pub key: Option<String>,
}

pub enum ScriptInvocation {
    /// Answered before the snippet resumes, as a plain function's value.
    Ready(ScriptReply),
    /// Answered later, as an awaitable.
    Deferred(ScriptFuture),
    /// Answered once work that outlives its start is done. The future reports the handle the
    /// start returned to [`Started`] before it waits, so a resume waits on that work again.
    Durable(Box<dyn FnOnce(Started) -> ScriptFuture + Send>),
}

impl ScriptInvocation {
    /// The reply, for a caller that keeps no journal and so ignores a durable call's handle.
    pub async fn reply(self) -> ScriptReply {
        match self {
            Self::Ready(reply) => reply,
            Self::Deferred(future) => future.await,
            Self::Durable(start) => start(Started::new(drop)).await,
        }
    }
}

/// Where a durable call reports the handle its start returned.
pub struct Started(Box<dyn FnOnce(Value) + Send>);

impl Started {
    pub fn new(report: impl FnOnce(Value) + Send + 'static) -> Self {
        Self(Box::new(report))
    }

    pub fn report(self, handle: Value) {
        (self.0)(handle);
    }
}

/// The error a refused or failed call throws inside the snippet.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScriptErrorKind {
    /// A tool reported an error, a server is unreachable, or a result is too large.
    Runtime,
    /// The call was denied, refused by policy, or blocked by the session's mode.
    Permission,
    /// Arguments do not fit the signature.
    Type,
    Value,
    Attribute,
    Name,
}

/// Why a call failed, for a snippet to branch on as `err.code`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ErrorCode {
    Denied,
    Cancelled,
    Timeout,
    NotFound,
    InvalidInput,
    /// In flight when Caudra stopped, and not safe to make again.
    Interrupted,
    CallLimit,
    TooLarge,
    Unavailable,
    /// The call's reference must be read first; the error holds it, and a retry runs.
    ReadFirst,
    Other,
}

impl ErrorCode {
    pub const ALL: [Self; 11] = [
        Self::Denied,
        Self::Cancelled,
        Self::Timeout,
        Self::NotFound,
        Self::InvalidInput,
        Self::Interrupted,
        Self::CallLimit,
        Self::TooLarge,
        Self::Unavailable,
        Self::ReadFirst,
        Self::Other,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Denied => "denied",
            Self::Cancelled => "cancelled",
            Self::Timeout => "timeout",
            Self::NotFound => "not_found",
            Self::InvalidInput => "invalid_input",
            Self::Interrupted => "interrupted",
            Self::CallLimit => "call_limit",
            Self::TooLarge => "too_large",
            Self::Unavailable => "unavailable",
            Self::ReadFirst => "read_first",
            Self::Other => "other",
        }
    }
}

impl From<ToolFailure> for ErrorCode {
    fn from(failure: ToolFailure) -> Self {
        match failure {
            ToolFailure::Cancelled => Self::Cancelled,
            ToolFailure::Timeout => Self::Timeout,
            ToolFailure::Denied => Self::Denied,
            ToolFailure::NotFound => Self::NotFound,
            ToolFailure::InvalidInput => Self::InvalidInput,
            ToolFailure::Other => Self::Other,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScriptError {
    pub kind: ScriptErrorKind,
    pub message: String,
    pub code: Option<ErrorCode>,
    /// Names the snippet may have meant.
    pub suggestions: Vec<String>,
}

impl From<Refusal> for ScriptError {
    fn from(refusal: Refusal) -> Self {
        Self::new(ScriptErrorKind::Permission, refusal.to_string())
    }
}

impl From<ToolError> for ScriptError {
    fn from(error: ToolError) -> Self {
        let kind = match error.failure {
            ToolFailure::Denied => ScriptErrorKind::Permission,
            _ => ScriptErrorKind::Runtime,
        };
        Self::new(kind, error.message).with_code(error.failure)
    }
}

impl ScriptError {
    pub fn new(kind: ScriptErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            code: None,
            suggestions: Vec::new(),
        }
    }

    #[must_use]
    pub fn with_code(self, code: impl Into<ErrorCode>) -> Self {
        Self {
            code: Some(code.into()),
            ..self
        }
    }

    #[must_use]
    pub fn with_suggestions(
        self,
        suggestions: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        Self {
            suggestions: suggestions.into_iter().map(Into::into).collect(),
            ..self
        }
    }
}

/// The host side of one run.
pub trait ScriptHost: Send + Sync {
    fn call(&self, call: ScriptCall) -> ScriptInvocation;
    /// Waits again on `call`, a durable call whose start an earlier attempt of the run already
    /// made and which returned `handle`, without starting it again or asking again.
    fn reattach(&self, _call: ScriptCall, _handle: Value) -> ScriptInvocation {
        ScriptInvocation::Ready(Err(ScriptError::new(ScriptErrorKind::Runtime, NO_REATTACH)
            .with_code(ErrorCode::Unavailable)))
    }
    /// TypeScript declarations for everything the host exposes, checked before the snippet runs.
    fn declarations(&self) -> String {
        String::new()
    }
    /// The namespaces [`declarations`](Self::declarations) declares, sorted. A run records them
    /// when it starts, and its resumes resolve the same globals.
    fn namespaces(&self) -> Vec<String> {
        Vec::new()
    }
    /// What each of [`namespaces`](Self::namespaces) that could name something else later is
    /// bound to now, as an MCP server's namespace names a server and its methods tools. A run
    /// records them when it starts, and its resumes refuse a namespace bound otherwise since.
    fn bindings(&self) -> BTreeMap<String, Value> {
        BTreeMap::new()
    }
    /// The references the agent has read, which a run records when it starts. Those a call adds
    /// while the host answers it are recorded with that call's settlement.
    fn read(&self) -> Vec<String> {
        Vec::new()
    }
    /// Marks `read` as read again once a resume's journal was accepted: what the run recorded at
    /// its start, and what its settled calls recorded as shown since.
    fn resuming(&self, _read: Vec<String>) {}
    /// The namespace a call reaches through an argument, as `mcp.read_resource(server, uri)`
    /// reaches the server's, when the argument names one now or one of `started`, the
    /// [`bindings`](Self::bindings) its run started with.
    fn reached(&self, _call: &ScriptCall, _started: &BTreeMap<String, Value>) -> Option<String> {
        None
    }
    /// A JavaScript call `name(...args)`: positional arguments, then the options object a member
    /// takes as keywords.
    fn javascript_call(&self, namespace: Option<&str>, name: &str, args: Vec<Value>) -> ScriptCall {
        ScriptCall {
            namespace: namespace.map(str::to_owned),
            name: name.to_owned(),
            args,
            kwargs: Map::new(),
            timeout: None,
            key: None,
        }
    }
    /// Whether `call`, still in flight when its run stopped, may be made again when it resumes.
    fn replay_safe(&self, _call: &ScriptCall) -> bool {
        false
    }
    /// Whether what `call` answers or throws may hold text strangers wrote.
    fn external(&self, _call: &ScriptCall) -> bool {
        true
    }
    /// What the run's card says it is doing; empty clears it.
    fn status(&self, _status: &str) {}
}

/// Where a run is kept, so a crash loses nothing and its stores reach the next run.
#[derive(Clone, Debug)]
pub struct RunRecord {
    pub state_dir: StateDir,
    pub session_id: SessionId,
    pub tool_use_id: String,
    /// The `code` calls of this agent's conversation, this run's among them: a run starts from
    /// the store of the newest finished one, so a rewound conversation drops later stores.
    pub conversation: Vec<String>,
}

/// A saved interpreter session. Only the runner that produced it can read it.
pub struct ReplState {
    bytes: usize,
    inner: Box<dyn Any + Send + Sync>,
}

impl ReplState {
    pub fn new(bytes: usize, inner: impl Any + Send + Sync) -> Self {
        Self {
            bytes,
            inner: Box::new(inner),
        }
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn into_inner<T: Any>(self) -> Option<T> {
        self.inner.downcast::<T>().ok().map(|inner| *inner)
    }
}

/// The variables one agent's `code` runs keep, held only in memory.
pub struct ReplSlot {
    state: Option<ReplState>,
    /// Earlier runs kept variables in an agent that has since gone: Caudra restarted, or the
    /// conversation was resumed, rewound or forked. The next run says so.
    forgotten: bool,
}

pub type SharedRepl = Arc<AsyncMutex<ReplSlot>>;

impl ReplSlot {
    pub fn shared(ran_before: bool) -> SharedRepl {
        Arc::new(AsyncMutex::new(Self {
            state: None,
            forgotten: ran_before,
        }))
    }
}

/// One run's hold on its agent's variables. The run puts its session back before letting go, so
/// one cancelled or dropped part-way still hands its variables on, and the next run waits until
/// the last one has really stopped.
pub struct ReplLease(MutexGuardArc<ReplSlot>);

impl ReplLease {
    pub async fn acquire(slot: &SharedRepl) -> Self {
        Self(slot.lock_arc().await)
    }

    pub fn take(&mut self) -> Option<ReplState> {
        self.0.state.take()
    }

    pub fn keep(&mut self, state: Option<ReplState>) {
        self.0.state = state;
    }

    /// Whether earlier runs' variables died with an earlier agent, said once.
    pub(super) fn take_forgotten(&mut self) -> bool {
        std::mem::take(&mut self.0.forgotten)
    }
}

impl fmt::Debug for ReplState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ReplState")
            .field("bytes", &self.bytes)
            .finish_non_exhaustive()
    }
}

/// Why a run did not carry its session forward as expected.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReplNote {
    /// The saved session could not be restored, so the run started empty.
    RestoreFailed,
    /// The run ended without a session to save; the variables from before it were kept.
    RunDiscarded,
    /// The session outgrew the cap and was dropped, so the next run starts empty.
    TooLarge { bytes: usize },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScriptStatus {
    Completed,
    /// The snippet threw.
    Exception,
    /// The snippet never ran: type checking or the parser refused it.
    Rejected,
    /// A time, memory, or round-trip budget stopped it.
    Limited,
    /// The runner could not service the run.
    Unavailable,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScriptException {
    pub kind: String,
    pub message: String,
    /// The `code` the thrown error carried, such as a failed call's.
    pub code: Option<String>,
    pub suggestions: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ScriptOutput {
    pub status: ScriptStatus,
    pub result: Value,
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    pub exception: Option<ScriptException>,
    /// Guidance for the next attempt, when the failure has a known cause.
    pub diagnostic: Option<String>,
    pub duration_ms: u64,
    pub timed_out: bool,
    pub unobserved: Unobserved,
}

#[derive(Debug, Default)]
pub struct ScriptOutcome {
    /// `None` when the run was cancelled.
    pub output: Option<ScriptOutput>,
    pub note: Option<ReplNote>,
    /// Whether text strangers wrote may have reached the run, through a call or a stored value.
    pub external: bool,
}

pub struct ScriptRun {
    pub code: String,
    pub host: Arc<dyn ScriptHost>,
    pub state: ReplLease,
    pub cancel: CancelToken,
    /// The run starts from nothing earlier runs kept.
    pub reset: bool,
    /// When the caller stops the run, which a durable run records as its deadline.
    pub timeout: Option<Duration>,
    /// `None` keeps the run in memory only.
    pub record: Option<RunRecord>,
}

/// A stored run a crash left running, to pick back up from its journal.
pub struct ScriptResume {
    pub state_dir: StateDir,
    pub run_id: String,
    /// The snippet its `code` call was given.
    pub code: String,
    pub host: Arc<dyn ScriptHost>,
    pub cancel: CancelToken,
}

pub trait ScriptRunner: Send + Sync {
    /// Runs one snippet. However the run ends, even dropped, the lease gets the session to keep
    /// before it is released, so a run that never started (invalid input, no worker) leaves the
    /// state it was given.
    fn run(&self, run: ScriptRun) -> RunFuture;

    /// Resumes a stored run from its journal. A runner that keeps no journal cannot.
    fn resume(&self, _resume: ScriptResume) -> RunFuture {
        Box::pin(ready(ScriptOutcome {
            output: Some(ScriptOutput::refused(ScriptStatus::Unavailable, NO_RESUME)),
            ..ScriptOutcome::default()
        }))
    }

    /// Why no snippet can run, when that is already known before one is tried.
    fn unavailable(&self) -> Option<String> {
        None
    }
}

impl ScriptOutput {
    /// The output of a run that never started.
    pub fn refused(status: ScriptStatus, diagnostic: impl Into<String>) -> Self {
        Self {
            status,
            result: Value::Null,
            stdout: String::new(),
            stderr: String::new(),
            stdout_truncated: false,
            stderr_truncated: false,
            exception: None,
            diagnostic: Some(diagnostic.into()),
            duration_ms: 0,
            timed_out: false,
            unobserved: Unobserved::default(),
        }
    }
}

/// Makes `runner` the process's runner. The first installation wins; Caudra installs one at
/// startup, whether its Workcell is embedded or remote, because MCP servers always run locally.
pub fn install(runner: Arc<dyn ScriptRunner>) {
    let _ = INSTALLED.set(runner);
}

pub fn installed() -> Option<Arc<dyn ScriptRunner>> {
    INSTALLED.get().cloned()
}

/// Why the installed runner cannot run snippets, as far as it knows without trying one.
pub fn unavailable() -> Option<String> {
    installed().and_then(|runner| runner.unavailable())
}
