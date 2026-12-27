//! Compiles an app's `app.ts` and runs one tool call in a fresh Workcell QuickJS isolate.
//!
//! [`Program::compile`] reads the header and strips the types; [`check`] type checks the source
//! against [`DECLARATIONS`]. A call restores the process's prepared image of the prelude, runs
//! the app's JavaScript with the tool's name appended, and serves `ctx` from the host side:
//! state from an [`Overlay`], `log` and `now` synchronously, and `http` and `connections` as
//! promises the driver settles once the request is sent. Policy refusals and limits end the call uncatchably;
//! failures the tool may handle reject its promise.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use caudra_storage::apps::{AppBinding, StateWrite};
use jsonschema::Validator;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use workcell_js_runtime::{
    Category, Checker, Diagnostic, Error as RuntimeError, Image, Limits, Location, Phase,
    PhaseSink, RunOptions, Runtime, SourceMap, State, Stop, Termination, sha256_hex,
};

use crate::connections;
use crate::decisions::{self, DecisionKind};
use crate::embeddings::{self, EmbeddingKind};
use crate::endpoints::{EndpointCause, Origin};
use crate::host::{
    AppHost, CommissionRequest, FailureKind, MessageRequest, Method, NotifyRequest, Redactor,
};
use crate::http::{self, Refusal as HttpRefusal};
use crate::mcp::{self, McpCause};
use crate::meta::{
    AppMeta, MetaError, ToolSpec, Uses, commission_handler, compile_schema, parse_app,
};
use crate::models;
use crate::state::{Committed, DEFAULT_LIST_LIMIT, Op, Overlay, STATE_TOO_LARGE, StateError};
use crate::{notify, sessions};

/// The `ctx` API every app is checked against.
pub const DECLARATIONS: &str = include_str!("app.d.ts");
const PRELUDE: &str = include_str!("prelude.js");
const RUN_OPEN: &str = "\n;return __app_run(";
const RUN_CLOSE: &str = ");\n";
const BYTES_PER_MIB: usize = 1024 * 1024;

pub const DEFAULT_WALL_TIME: Duration = Duration::from_secs(30);
pub const DEFAULT_MEMORY_BYTES: usize = 64 << 20;
/// QuickJS interrupt polls: several seconds of busy loop.
pub const DEFAULT_POLLS: u64 = 100_000;
pub const DEFAULT_HOST_CALLS: u32 = 1_000;
pub const DEFAULT_MAX_LOGS: u32 = 100;
pub const DEFAULT_MAX_LOG_BYTES: usize = 64 * 1024;
pub const DEFAULT_MAX_INPUT_BYTES: usize = 256 * 1024;
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 1024 * 1024;
pub const DEFAULT_STATE_BYTES: u64 = 16 * 1024 * 1024;

const SYNC_INPUT: &str = "input";
const SYNC_NOW: &str = "now";
const SYNC_LOG: &str = "log";
const SYNC_GET: &str = "state_get";
const SYNC_PUT: &str = "state_put";
const SYNC_DELETE: &str = "state_delete";
const SYNC_LIST: &str = "state_list";
const SYNC_BATCH: &str = "state_batch";
const SYNC_HTTP: &str = "http";
const SYNC_ROLES: &str = "roles";
const SYNC_CONNECTION: &str = "connection";
const SYNC_COMMISSION: &str = "commission";
const SYNC_MESSAGE: &str = "message";
const SYNC_NOTIFY: &str = "notify";
const SYNC_DECIDE: &str = "decide";
const SYNC_RERANK: &str = "rerank";
const SYNC_STRUCTURED: &str = "structured";
const SYNC_EMBED: &str = "embed";
const SYNC_RANK: &str = "rank";
const SYNC_MCP_ROLES: &str = "mcp_roles";
const SYNC_MCP: &str = "mcp";

pub const POLLS_EXCEEDED: &str = "the call used up its compute budget";
pub const WALL_TIME_EXCEEDED: &str = "the call ran past its wall-time limit";
pub const HOST_CALLS_EXCEEDED: &str = "the call made more ctx calls than its limit";
pub const LOGS_EXCEEDED: &str = "the call logged more than its limit";
pub const STACK_EXCEEDED: &str = "the call recursed too deeply";
pub const NEVER_SETTLES: &str =
    "the tool awaits a promise nothing will settle, so it can never finish";
pub const READ_ONLY_WRITE: &str = "a read-only tool may not write state";
pub const OUTPUT_TOO_LARGE: &str = "the result is larger than its limit of";
pub const OUTPUT_MISMATCH: &str = "the result does not match the tool's output schema";
pub const CANCELLED: &str = "the call was cancelled";
const NOT_A_STRING: &str = "must be a string";
const UNKNOWN_CALL: &str = "the guest made a call the engine does not know";

/// Bounds on one tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppLimits {
    /// Host calls included.
    pub wall_time: Duration,
    pub memory_bytes: usize,
    /// QuickJS interrupt polls, the deterministic compute budget.
    pub polls: u64,
    /// Calls of `ctx` functions.
    pub host_calls: u32,
    pub max_logs: u32,
    pub max_log_bytes: usize,
    pub max_input_bytes: usize,
    pub max_output_bytes: usize,
    /// The bytes of keys and values an app may keep.
    pub state_bytes: u64,
}

/// Something a call did outside its own state, in the order it did it. Never holds query
/// values, headers or bodies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Effect {
    Http {
        method: Method,
        origin: String,
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<FailureKind>,
    },
    Connection {
        role: String,
        /// How the bound connection is shown, such as its host.
        connection: String,
        method: Method,
        /// Under the service's API root. Absent for a typed operation.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        /// A typed operation, such as `issue`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operation: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<FailureKind>,
        /// `unknown` when a write may have reached the service before the call gave up on it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        outcome: Option<Outcome>,
    },
    /// A session a trigger's handler opened. Never holds the prompt.
    Commission {
        cwd: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<FailureKind>,
        /// `unknown` when the session may have opened, or taken its prompt, before the call
        /// gave up on it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        outcome: Option<Outcome>,
    },
    /// A message a trigger's handler sent into a session. Never holds the text.
    Message {
        target: String,
        /// How the hub took it, such as `queued` or `held`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<FailureKind>,
        /// `unknown` when the message may have gone out before the call gave up on it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        outcome: Option<Outcome>,
    },
    /// A notification a trigger's handler pushed. Never holds its title or text.
    Notify {
        /// `queued`, or `off` when the server pushes nothing.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<FailureKind>,
    },
    /// A question put to the decision engine. Never holds what was judged or the answer.
    Decision {
        call: DecisionKind,
        /// Questions or candidates.
        items: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<FailureKind>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cause: Option<EndpointCause>,
    },
    /// Texts sent to the embedding endpoint. Never holds the texts or the answer.
    Embedding {
        call: EmbeddingKind,
        /// Texts, without a `rank`'s query.
        items: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<FailureKind>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cause: Option<EndpointCause>,
    },
    /// A question put to a model of the user's accounts. Never holds the question or the answer.
    Model {
        model: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<FailureKind>,
    },
    /// A tool called on an MCP server a role is bound to. Never holds the arguments or the
    /// result.
    Mcp {
        role: String,
        server: String,
        tool: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<FailureKind>,
        /// `unknown` when a write may have reached the server before the call gave up on it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        outcome: Option<Outcome>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cause: Option<McpCause>,
    },
}

/// What is known of whether a connection call took effect, when that is in doubt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Unknown,
}

/// Why a call did not return a result, placed at its line in `app.ts` when known.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolError {
    pub kind: ErrorKind,
    pub message: String,
    pub line: Option<u32>,
    pub column: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    /// The tool threw, or let a failed `ctx` call's error escape.
    Script,
    /// The result is not what the tool declares: too large, or against its output schema.
    Output,
    /// An origin, secret or role `meta.uses` does not declare, a method no grant allows, or a
    /// connection path that could leave the service's API.
    Capability,
    /// A read-only tool wrote state or sent a request other than GET or HEAD.
    ReadOnly,
    /// Compute, wall time, memory, `ctx` calls, logs or state size.
    Limit,
    Cancelled,
    /// A write through a connection may have reached the service before its timeout or
    /// cancellation. Nothing retries it.
    UnknownOutcome,
    /// The runtime or storage failed: not the tool's doing.
    Internal,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EngineError {
    #[error(transparent)]
    Meta(#[from] MetaError),
    #[error("app.ts does not compile:\n{0}")]
    Syntax(String),
    #[error("the JavaScript runtime is unavailable: {0}")]
    Unavailable(String),
}

/// A compiled `app.ts`: its header, its JavaScript and the schemas of its tools.
pub struct Program {
    meta: AppMeta,
    /// SHA-256 of `app.ts`, which is all the code a call runs.
    source_digest: String,
    javascript: String,
    source_map: Arc<SourceMap>,
    schemas: HashMap<String, Schemas>,
}

struct Schemas {
    input: Validator,
    output: Option<Validator>,
}

/// One tool call, ready to run.
pub(crate) struct Call<'a> {
    pub(crate) program: &'a Program,
    pub(crate) tool: &'a ToolSpec,
    pub(crate) input: Value,
    pub(crate) committed: Box<dyn Committed>,
    pub(crate) host: &'a dyn AppHost,
    pub(crate) limits: &'a AppLimits,
    /// The installation's roles bound to connections, with their grants.
    pub(crate) bindings: &'a [AppBinding],
    /// A trigger's handler runs, rather than a tool.
    pub(crate) handler: bool,
}

/// What a call came to. `writes` is empty unless it returned a result.
pub(crate) struct Execution {
    pub(crate) end: Result<Value, ToolError>,
    pub(crate) effects: Vec<Effect>,
    pub(crate) logs: Vec<String>,
    pub(crate) writes: Vec<StateWrite>,
}

/// A checked request waiting for its turn.
enum Outbound {
    Http(http::Pending),
    Connection(connections::Pending),
    Commission(CommissionRequest),
    Message(MessageRequest),
    Notify(NotifyRequest),
    Decision(decisions::Pending),
    Model(models::Pending),
    Embedding(embeddings::Pending),
    Mcp(mcp::Pending),
}

/// What a `ctx` call came to: its reply, a failure the tool may catch, or the end of the call.
enum Refusal {
    Fail(FailureKind, String),
    Stop(ErrorKind, String),
}

/// What the guest's synchronous calls and the driver share during one call.
struct Shared {
    input: Value,
    overlay: Overlay,
    uses: Uses,
    bindings: Vec<AppBinding>,
    read_only: bool,
    handler: bool,
    /// `on_commission_finished` runs, which may open no session.
    finishing: bool,
    commissions: u32,
    messages: u32,
    notifications: u32,
    decisions: u32,
    model_calls: u32,
    embeddings: u32,
    mcp_calls: u32,
    limits: AppLimits,
    calls: u32,
    logs: Vec<String>,
    log_bytes: usize,
    now_ms: u64,
    /// Checked requests in the order the guest made them, which is the order their calls issue.
    pending: VecDeque<Outbound>,
    halt: Option<ToolError>,
    source_map: Arc<SourceMap>,
}

/// The guest's synchronous calls.
struct Session(Arc<Mutex<Shared>>);

static IMAGES: Mutex<Vec<Image>> = Mutex::new(Vec::new());

impl Default for AppLimits {
    fn default() -> Self {
        Self {
            wall_time: DEFAULT_WALL_TIME,
            memory_bytes: DEFAULT_MEMORY_BYTES,
            polls: DEFAULT_POLLS,
            host_calls: DEFAULT_HOST_CALLS,
            max_logs: DEFAULT_MAX_LOGS,
            max_log_bytes: DEFAULT_MAX_LOG_BYTES,
            max_input_bytes: DEFAULT_MAX_INPUT_BYTES,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
            state_bytes: DEFAULT_STATE_BYTES,
        }
    }
}

impl AppLimits {
    fn runtime(&self) -> Limits {
        Limits {
            polls: self.polls,
            wall_time: self.wall_time,
            memory_bytes: self.memory_bytes,
            host_calls: self.host_calls,
            ..Limits::default()
        }
    }
}

impl ToolError {
    pub(crate) fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            line: None,
            column: None,
        }
    }

    fn at(self, location: Option<Location>) -> Self {
        Self {
            line: location.as_ref().map(|location| location.line),
            column: location.as_ref().map(|location| location.column),
            ..self
        }
    }
}

impl fmt::Display for ToolError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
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
            Self::Script => "script",
            Self::Output => "output",
            Self::Capability => "capability",
            Self::ReadOnly => "read_only",
            Self::Limit => "limit",
            Self::Cancelled => "cancelled",
            Self::UnknownOutcome => "unknown_outcome",
            Self::Internal => "internal",
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn unavailable(error: RuntimeError) -> EngineError {
    EngineError::Unavailable(error.to_string())
}

pub(crate) fn no_progress() -> Arc<dyn PhaseSink> {
    Arc::new(|_: Phase| {})
}

pub(crate) fn checker() -> Result<&'static Checker, EngineError> {
    smol::block_on(Checker::shared(&|_: Phase| {})).map_err(unavailable)
}

/// The process's image of the prelude for `limits`, prepared on first use.
fn image(limits: &AppLimits) -> Result<Image, EngineError> {
    let runtime_limits = limits.runtime();
    if let Some(image) = lock(&IMAGES)
        .iter()
        .find(|image| image.fingerprint().limits == runtime_limits)
    {
        return Ok(image.clone());
    }
    let runtime = smol::block_on(Runtime::shared()).map_err(unavailable)?;
    let image = Image::prepare(&runtime, PRELUDE, runtime_limits).map_err(unavailable)?;
    lock(&IMAGES).push(image.clone());
    Ok(image)
}

/// The type errors of `app.ts` against [`DECLARATIONS`], each at its line in the source. Blocks.
pub fn check(source: &str) -> Result<Vec<Diagnostic>, EngineError> {
    let parsed = parse_app(source)?;
    let diagnostics = checker()?
        .check(DECLARATIONS, &parsed.body, &no_progress())
        .map_err(unavailable)?;
    Ok(diagnostics
        .into_iter()
        .filter(|diagnostic| diagnostic.category == Category::Error)
        .collect())
}

impl Program {
    /// Reads the header and strips the types, which refuses only syntax errors. Blocks.
    pub fn compile(source: &str) -> Result<Self, EngineError> {
        let parsed = parse_app(source)?;
        let checked = checker()?
            .strip(&parsed.body, &no_progress())
            .map_err(unavailable)?;
        let errors: Vec<String> = checked
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.category == Category::Error)
            .map(Diagnostic::to_string)
            .collect();
        let javascript = match checked.javascript {
            Some(javascript) if errors.is_empty() => javascript,
            _ => return Err(EngineError::Syntax(errors.join("\n"))),
        };
        let schemas = parsed
            .meta
            .tools
            .iter()
            .map(|tool| {
                let path = format!("meta.tools.{}", tool.name);
                Ok((
                    tool.name.clone(),
                    Schemas {
                        input: compile_schema(&path, &tool.input)?,
                        output: tool
                            .output
                            .as_ref()
                            .map(|output| compile_schema(&path, output))
                            .transpose()?,
                    },
                ))
            })
            .collect::<Result<_, MetaError>>()?;
        Ok(Self {
            meta: parsed.meta,
            source_digest: sha256_hex(&[source.as_bytes()]),
            javascript,
            source_map: Arc::new(checked.source_map),
            schemas,
        })
    }

    pub fn meta(&self) -> &AppMeta {
        &self.meta
    }

    pub(crate) fn source_digest(&self) -> &str {
        &self.source_digest
    }

    /// The schema errors of `input` for `tool`, at most `limit` of them.
    pub(crate) fn input_errors(&self, tool: &str, input: &Value, limit: usize) -> Vec<String> {
        self.schemas.get(tool).map_or_else(Vec::new, |schemas| {
            schemas
                .input
                .iter_errors(input)
                .take(limit)
                .map(|error| error.to_string())
                .collect()
        })
    }

    fn output_errors(&self, tool: &str, output: &Value) -> Vec<String> {
        self.schemas
            .get(tool)
            .and_then(|schemas| schemas.output.as_ref())
            .map_or_else(Vec::new, |validator| {
                validator
                    .iter_errors(output)
                    .map(|error| error.to_string())
                    .collect()
            })
    }
}

/// Runs one call to its end on the calling thread, which it blocks. Every secret the call
/// resolved is hidden in its result, error, logs and effects.
pub(crate) fn execute(call: Call<'_>) -> Execution {
    let Call {
        program,
        tool,
        input,
        committed,
        host,
        limits,
        bindings,
        handler,
    } = call;
    let shared = Arc::new(Mutex::new(Shared {
        input,
        overlay: Overlay::new(
            committed,
            usize::try_from(limits.state_bytes).unwrap_or(usize::MAX),
        ),
        uses: program.meta.uses.clone(),
        bindings: bindings.to_vec(),
        read_only: tool.read_only,
        handler,
        finishing: handler && tool.name == commission_handler(),
        commissions: 0,
        messages: 0,
        notifications: 0,
        decisions: 0,
        model_calls: 0,
        embeddings: 0,
        mcp_calls: 0,
        limits: limits.clone(),
        calls: 0,
        logs: Vec::new(),
        log_bytes: 0,
        now_ms: host.now_ms(),
        pending: VecDeque::new(),
        halt: None,
        source_map: Arc::clone(&program.source_map),
    }));
    let mut effects = Vec::new();
    let mut redactor = Redactor::default();
    let end = drive(
        program,
        tool,
        host,
        limits,
        &shared,
        &mut effects,
        &mut redactor,
    )
    .and_then(|value| {
        let text = value.to_string();
        if text.len() > limits.max_output_bytes {
            return Err(ToolError::new(
                ErrorKind::Output,
                format!("{OUTPUT_TOO_LARGE} {} bytes", limits.max_output_bytes),
            ));
        }
        let errors = program.output_errors(&tool.name, &value);
        if !errors.is_empty() {
            return Err(ToolError::new(
                ErrorKind::Output,
                format!("{OUTPUT_MISMATCH}: {}", errors.join("; ")),
            ));
        }
        Ok(value)
    });
    let shared = lock(&shared);
    let writes = match &end {
        Ok(_) => shared.overlay.writes(),
        Err(_) => Vec::new(),
    };
    Execution {
        end: end
            .map(|value| redactor.value(value))
            .map_err(|error| ToolError {
                message: redactor.text(&error.message),
                ..error
            }),
        effects: effects
            .into_iter()
            .map(|effect| match effect {
                Effect::Http {
                    method,
                    origin,
                    path,
                    status,
                    error,
                } => Effect::Http {
                    method,
                    origin: redactor.text(&origin),
                    path: redactor.text(&path),
                    status,
                    error,
                },
                Effect::Connection {
                    role,
                    connection,
                    method,
                    path,
                    operation,
                    status,
                    error,
                    outcome,
                } => Effect::Connection {
                    role,
                    connection: redactor.text(&connection),
                    method,
                    path: path.map(|path| redactor.text(&path)),
                    operation,
                    status,
                    error,
                    outcome,
                },
                Effect::Commission {
                    cwd,
                    model,
                    session,
                    error,
                    outcome,
                } => Effect::Commission {
                    cwd: redactor.text(&cwd),
                    model,
                    session,
                    error,
                    outcome,
                },
                unredacted @ (Effect::Message { .. }
                | Effect::Notify { .. }
                | Effect::Decision { .. }
                | Effect::Model { .. }
                | Effect::Embedding { .. }
                | Effect::Mcp { .. }) => unredacted,
            })
            .collect(),
        logs: shared.logs.iter().map(|line| redactor.text(line)).collect(),
        writes,
    }
}

fn drive(
    program: &Program,
    tool: &ToolSpec,
    host: &dyn AppHost,
    limits: &AppLimits,
    shared: &Arc<Mutex<Shared>>,
    effects: &mut Vec<Effect>,
    redactor: &mut Redactor,
) -> Result<Value, ToolError> {
    let internal = |error: RuntimeError| ToolError::new(ErrorKind::Internal, error.to_string());
    let image =
        image(limits).map_err(|error| ToolError::new(ErrorKind::Internal, error.to_string()))?;
    let now_ms = lock(shared).now_ms;
    let session = Session(Arc::clone(shared));
    let mut run = image
        .instantiate(
            RunOptions {
                seed: now_ms,
                start_unix_ms: now_ms,
            },
            move |name: &str, args: &str| session.call(name, args),
        )
        .map_err(internal)?;
    host.watch(run.stop_handle());
    let deadline = Instant::now() + limits.wall_time;
    let source = format!("{}{RUN_OPEN}{}{RUN_CLOSE}", program.javascript, tool.name);
    let mut progress = run.start(&source).map_err(internal)?;
    let mut queue = VecDeque::new();
    let state = loop {
        queue.extend(progress.calls.drain(..));
        if progress.state != State::Pending {
            break progress.state;
        }
        let Some(issued) = queue.pop_front() else {
            break State::Pending;
        };
        let Some(time_left) = deadline.checked_duration_since(Instant::now()) else {
            break State::Terminated(Termination::WallTime);
        };
        let Some(pending) = lock(shared).pending.pop_front() else {
            return Err(ToolError::new(ErrorKind::Internal, UNKNOWN_CALL));
        };
        let performed = match pending {
            Outbound::Http(pending) => http::perform(pending, host, time_left, redactor),
            Outbound::Connection(pending) => {
                connections::perform(pending, host, time_left, redactor)
            }
            Outbound::Commission(request) => sessions::perform(request, host, time_left, redactor),
            Outbound::Message(request) => sessions::deliver(request, host, time_left, redactor),
            Outbound::Notify(request) => notify::perform(request, host, redactor),
            Outbound::Decision(pending) => {
                let origin = Origin {
                    app: program.meta.name.clone(),
                    runner: tool.name.clone(),
                    handler: lock(shared).handler,
                };
                decisions::perform(pending, host, origin, time_left, redactor)
            }
            Outbound::Model(pending) => models::perform(pending, host, time_left, redactor),
            Outbound::Embedding(pending) => embeddings::perform(pending, host, time_left, redactor),
            Outbound::Mcp(pending) => mcp::perform(pending, host, time_left, redactor),
        };
        effects.push(performed.effect);
        if let Some(halt) = performed.halt {
            return Err(halt);
        }
        lock(shared).now_ms = host.now_ms();
        let settlement = performed.settlement.as_deref().map_err(String::as_str);
        progress = run.settle(issued.id, settlement).map_err(internal)?;
    };
    let stopped = |message: &str| Err(ToolError::new(ErrorKind::Limit, message));
    match state {
        State::Fulfilled(json) => json.map_or(Ok(Value::Null), |json| {
            serde_json::from_str(&json)
                .map_err(|error| ToolError::new(ErrorKind::Output, error.to_string()))
        }),
        State::Rejected(thrown) => {
            let headline = thrown.lines().next().unwrap_or_default();
            Err(ToolError::new(ErrorKind::Script, headline).at(program.source_map.locate(&thrown)))
        }
        State::Pending => Err(ToolError::new(ErrorKind::Script, NEVER_SETTLES)),
        State::Terminated(Termination::Host(reason)) => Err(lock(shared)
            .halt
            .take()
            .unwrap_or_else(|| ToolError::new(ErrorKind::Internal, reason))),
        State::Terminated(Termination::PollBudget) => stopped(POLLS_EXCEEDED),
        State::Terminated(Termination::WallTime) => stopped(WALL_TIME_EXCEEDED),
        State::Terminated(Termination::MemoryCap) => stopped(&format!(
            "the call needed more than {} MiB of memory",
            limits.memory_bytes / BYTES_PER_MIB
        )),
        State::Terminated(Termination::HostCallCap) => stopped(HOST_CALLS_EXCEEDED),
        State::Terminated(Termination::StackOverflow) => stopped(STACK_EXCEEDED),
        State::Terminated(Termination::Cancelled) => {
            Err(ToolError::new(ErrorKind::Cancelled, CANCELLED))
        }
    }
}

impl Session {
    fn call(&self, name: &str, args: &str) -> Result<String, Stop> {
        let mut args: Vec<Value> = serde_json::from_str(args).map_err(|error| Stop {
            reason: format!("the prelude sent {name} arguments that are not JSON: {error}"),
        })?;
        let stack = if args.is_empty() {
            Value::Null
        } else {
            args.remove(0)
        };
        let mut shared = lock(&self.0);
        shared.calls += 1;
        let reply = if shared.calls > shared.limits.host_calls {
            Err(Refusal::Stop(
                ErrorKind::Limit,
                HOST_CALLS_EXCEEDED.to_owned(),
            ))
        } else {
            shared.serve(name, args)
        };
        match reply {
            Ok(value) => Ok(json!({ "ok": value }).to_string()),
            Err(Refusal::Fail(kind, message)) => {
                Ok(json!({ "err": { "kind": kind, "message": message } }).to_string())
            }
            Err(Refusal::Stop(kind, message)) => {
                if shared.halt.is_none() {
                    let site = stack
                        .as_str()
                        .and_then(|stack| shared.source_map.locate(stack));
                    shared.halt = Some(ToolError::new(kind, message.clone()).at(site));
                }
                Err(Stop { reason: message })
            }
        }
    }
}

impl Shared {
    fn serve(&mut self, name: &str, mut args: Vec<Value>) -> Result<Value, Refusal> {
        let mut take = |index: usize| args.get_mut(index).map(Value::take).unwrap_or_default();
        match name {
            SYNC_INPUT => Ok(self.input.clone()),
            SYNC_NOW => Ok(json!(self.now_ms)),
            SYNC_LOG => self.log(&string(take(0), SYNC_LOG)?),
            SYNC_GET => {
                let key = string(take(0), SYNC_GET)?;
                Ok(self.overlay.get(&key).map_err(state_refusal)?.map_or(
                    Value::Null,
                    |(value, revision)| json!({ "value": value, "revision": revision }),
                ))
            }
            SYNC_PUT => {
                self.writable()?;
                let key = string(take(0), SYNC_PUT)?;
                let value = take(1);
                self.overlay
                    .put(&key, value, &take(2))
                    .map_err(state_refusal)?;
                Ok(Value::Null)
            }
            SYNC_DELETE => {
                self.writable()?;
                let key = string(take(0), SYNC_DELETE)?;
                self.overlay.delete(&key, &take(1)).map_err(state_refusal)?;
                Ok(Value::Null)
            }
            SYNC_LIST => {
                let prefix = string(take(0), SYNC_LIST)?;
                let after = match take(1) {
                    Value::Null => None,
                    after => Some(string(after, SYNC_LIST)?),
                };
                let limit = match take(2) {
                    Value::Null => DEFAULT_LIST_LIMIT,
                    limit => limit
                        .as_u64()
                        .and_then(|limit| usize::try_from(limit).ok())
                        .unwrap_or_default(),
                };
                let entries = self
                    .overlay
                    .list(&prefix, after.as_deref(), limit)
                    .map_err(state_refusal)?;
                Ok(entries
                    .into_iter()
                    .map(|entry| {
                        json!({ "key": entry.key, "value": entry.value, "revision": entry.revision })
                    })
                    .collect())
            }
            SYNC_BATCH => {
                self.writable()?;
                let ops: Vec<Op> = serde_json::from_value(take(0)).map_err(|error| {
                    Refusal::Fail(FailureKind::InvalidArgument, error.to_string())
                })?;
                self.overlay.batch(ops).map_err(state_refusal)?;
                Ok(Value::Null)
            }
            SYNC_HTTP => {
                let pending = http::check(take(0), &self.uses, self.read_only).map_err(refused)?;
                self.pending.push_back(Outbound::Http(pending));
                Ok(Value::Null)
            }
            SYNC_ROLES => Ok(self
                .uses
                .connections
                .iter()
                .map(|role| Value::String(role.name.clone()))
                .collect()),
            SYNC_CONNECTION => {
                let role = string(take(0), SYNC_CONNECTION)?;
                let kind = string(take(1), SYNC_CONNECTION)?;
                let pending = connections::check(
                    &role,
                    &kind,
                    take(2),
                    &self.uses,
                    &self.bindings,
                    self.read_only,
                )
                .map_err(refused)?;
                self.pending.push_back(Outbound::Connection(pending));
                Ok(Value::Null)
            }
            SYNC_COMMISSION => {
                if self.finishing {
                    return Err(Refusal::Stop(
                        ErrorKind::Capability,
                        sessions::COMMISSION_WHILE_FINISHING.to_owned(),
                    ));
                }
                let request = sessions::check(take(0), &self.uses, self.handler, self.commissions)
                    .map_err(refused)?;
                self.commissions += 1;
                self.pending.push_back(Outbound::Commission(request));
                Ok(Value::Null)
            }
            SYNC_MESSAGE => {
                let request = sessions::check_message(
                    take(0),
                    &self.uses,
                    &self.bindings,
                    self.handler,
                    self.messages,
                )
                .map_err(refused)?;
                self.messages += 1;
                self.pending.push_back(Outbound::Message(request));
                Ok(Value::Null)
            }
            SYNC_NOTIFY => {
                let request =
                    notify::check(take(0), self.uses.notify, self.handler, self.notifications)
                        .map_err(refused)?;
                self.notifications += 1;
                self.pending.push_back(Outbound::Notify(request));
                Ok(Value::Null)
            }
            SYNC_DECIDE | SYNC_RERANK => {
                let kind = match name {
                    SYNC_DECIDE => DecisionKind::Decide,
                    _ => DecisionKind::Rerank,
                };
                let pending = decisions::check(kind, take(0), self.uses.decisions, self.decisions)
                    .map_err(refused)?;
                self.decisions += 1;
                self.pending.push_back(Outbound::Decision(pending));
                Ok(Value::Null)
            }
            SYNC_STRUCTURED => {
                let pending =
                    models::check(take(0), self.uses.models, self.model_calls).map_err(refused)?;
                self.model_calls += 1;
                self.pending.push_back(Outbound::Model(pending));
                Ok(Value::Null)
            }
            SYNC_EMBED | SYNC_RANK => {
                let kind = match name {
                    SYNC_EMBED => EmbeddingKind::Embed,
                    _ => EmbeddingKind::Rank,
                };
                let pending =
                    embeddings::check(kind, take(0), self.uses.embeddings, self.embeddings)
                        .map_err(refused)?;
                self.embeddings += 1;
                self.pending.push_back(Outbound::Embedding(pending));
                Ok(Value::Null)
            }
            SYNC_MCP_ROLES => Ok(self
                .uses
                .mcp
                .iter()
                .map(|role| Value::String(role.name.clone()))
                .collect()),
            SYNC_MCP => {
                let role = string(take(0), SYNC_MCP)?;
                let pending = mcp::check(
                    &role,
                    take(1),
                    &self.uses,
                    &self.bindings,
                    self.read_only,
                    self.mcp_calls,
                )
                .map_err(refused)?;
                self.mcp_calls += 1;
                self.pending.push_back(Outbound::Mcp(pending));
                Ok(Value::Null)
            }
            other => Err(Refusal::Stop(
                ErrorKind::Internal,
                format!("the prelude made an unknown call {other}"),
            )),
        }
    }

    fn writable(&self) -> Result<(), Refusal> {
        if self.read_only {
            return Err(Refusal::Stop(
                ErrorKind::ReadOnly,
                READ_ONLY_WRITE.to_owned(),
            ));
        }
        Ok(())
    }

    fn log(&mut self, line: &str) -> Result<Value, Refusal> {
        let bytes = self.log_bytes + line.len();
        if self.logs.len() >= self.limits.max_logs as usize || bytes > self.limits.max_log_bytes {
            return Err(Refusal::Stop(ErrorKind::Limit, LOGS_EXCEEDED.to_owned()));
        }
        self.log_bytes = bytes;
        self.logs.push(line.to_owned());
        Ok(Value::Null)
    }
}

fn string(value: Value, call: &str) -> Result<String, Refusal> {
    match value {
        Value::String(text) => Ok(text),
        _ => Err(Refusal::Fail(
            FailureKind::InvalidArgument,
            format!("{call}: the key or text {NOT_A_STRING}"),
        )),
    }
}

fn refused(refusal: HttpRefusal) -> Refusal {
    match refusal {
        HttpRefusal::Stop(kind, message) => Refusal::Stop(kind, message),
        HttpRefusal::Invalid(message) => Refusal::Fail(FailureKind::InvalidArgument, message),
    }
}

fn state_refusal(error: StateError) -> Refusal {
    match error {
        StateError::Invalid(message) => Refusal::Fail(FailureKind::InvalidArgument, message),
        StateError::Conflict(message) => Refusal::Fail(FailureKind::Conflict, message),
        StateError::TooLarge => Refusal::Stop(ErrorKind::Limit, STATE_TOO_LARGE.to_owned()),
        StateError::Storage(message) => Refusal::Stop(ErrorKind::Internal, message),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use serde_json::json;
    use test_case::test_case;

    use super::*;
    use crate::host::{HostFailure, HttpAnswer, MAX_RESPONSE_BYTES, OutboundRequest, Secret};
    use crate::http::URL_CREDENTIALS;
    use crate::state::Memory;

    const SECRET: &str = "s3cr3t-value";
    const ORIGIN: &str = "https://api.example.com";
    const ECHO_HEADER: &str = "x-echo";
    const BOOM: &str = "boom";
    const QUOTED_SECRET: &str = "s3\"cr\\3t";
    const NUMERIC_SECRET: &str = "4815162342";
    const PLACEHOLDER: &str = "[secret:API_TOKEN]";
    const SECRET_PREFIX_BYTES: usize = 3;

    type Headers = Vec<(String, String)>;

    /// Answers every request with the headers it was sent, as JSON and in [`ECHO_HEADER`].
    #[derive(Default)]
    struct EchoHost {
        sent: Mutex<Vec<(String, Headers)>>,
    }

    impl AppHost for EchoHost {
        fn now_ms(&self) -> u64 {
            0
        }

        fn secret(&self, _name: &str) -> Result<Secret, HostFailure> {
            Ok(Secret::new(SECRET))
        }

        fn send(&self, request: OutboundRequest) -> Result<HttpAnswer, HostFailure> {
            let headers: serde_json::Map<String, Value> = request
                .headers
                .iter()
                .map(|(name, value)| (name.clone(), Value::String(value.clone())))
                .collect();
            let echoed = request
                .headers
                .iter()
                .map(|(_, value)| value.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            self.sent
                .lock()
                .unwrap()
                .push((request.url.to_string(), request.headers));
            Ok(HttpAnswer {
                status: 200,
                headers: vec![(ECHO_HEADER.to_owned(), echoed)],
                body: json!({ "headers": headers }).to_string().into_bytes(),
                truncated: false,
            })
        }
    }

    /// Answers every request with the same body, as a server that repeats a token it was sent
    /// once would.
    struct FixedHost {
        secret: &'static str,
        body: Vec<u8>,
    }

    impl AppHost for FixedHost {
        fn now_ms(&self) -> u64 {
            0
        }

        fn secret(&self, _name: &str) -> Result<Secret, HostFailure> {
            Ok(Secret::new(self.secret))
        }

        fn send(&self, _request: OutboundRequest) -> Result<HttpAnswer, HostFailure> {
            Ok(HttpAnswer {
                status: 200,
                headers: Vec::new(),
                body: self.body.clone(),
                truncated: false,
            })
        }
    }

    /// An app whose one tool `run` has `body`, optionally read-only, with `extra` header keys.
    fn app(read_only: bool, extra: &str, body: &str) -> String {
        format!(
            "export const meta = {{\n  name: \"probe\",\n  description: \"Probe\",\n  tools: {{ run: {{ description: \"Run\", input: {{ type: \"object\" }}, read_only: {read_only}{extra} }} }},\n  uses: {{ http: [\"{ORIGIN}\"], secrets: [\"API_TOKEN\"] }},\n}};\nexport async function run(input: any, ctx: AppContext) {{\n{body}\n}}\n"
        )
    }

    fn line_of(source: &str, needle: &str) -> u32 {
        let index = source
            .lines()
            .position(|line| line.contains(needle))
            .unwrap();
        u32::try_from(index + 1).unwrap()
    }

    fn execute_with(
        source: &str,
        state: &[(&str, Value)],
        limits: AppLimits,
        host: &dyn AppHost,
    ) -> Execution {
        let program = Program::compile(source).unwrap();
        let tool = program.meta().tool("run").unwrap().clone();
        let memory = Memory::new(
            state
                .iter()
                .map(|(key, value)| ((*key).to_owned(), value.clone())),
        );
        execute(Call {
            program: &program,
            tool: &tool,
            input: json!({}),
            committed: Box::new(memory),
            host,
            limits: &limits,
            bindings: &[],
            handler: false,
        })
    }

    fn run(source: &str) -> Execution {
        execute_with(source, &[], AppLimits::default(), &EchoHost::default())
    }

    /// A read-only app whose tool `run` has `body`, declaring decisions when `declared`.
    fn deciding(declared: bool, body: &str) -> String {
        format!(
            "export const meta = {{\n  name: \"judge\",\n  description: \"Judge\",\n  tools: {{ run: {{ description: \"Run\", input: {{ type: \"object\" }}, read_only: true }} }},\n  uses: {{ decisions: {declared} }},\n}};\nconst question = {{ type: \"predicate\", name: \"bug\", instructions: \"A bug?\" }};\nexport async function run(input: any, ctx: AppContext) {{\n{body}\n}}\n"
        )
    }

    #[test]
    fn a_decision_without_an_engine_fails_catchably_and_keeps_no_input() {
        let source = deciding(
            true,
            "try { await ctx.decisions.decide({ body: \"secret report\" }, [question]); } catch (error) { return error.kind; }",
        );
        let execution = run(&source);

        assert_eq!(execution.end.unwrap(), json!("unavailable"));
        assert_eq!(
            execution.effects,
            vec![Effect::Decision {
                call: DecisionKind::Decide,
                items: 1,
                error: Some(FailureKind::Unavailable),
                cause: None,
            }]
        );
    }

    #[test_case(false, "await ctx.decisions.rerank(\"crash\", [\"a\"]);", ErrorKind::Capability, decisions::UNDECLARED_DECISIONS ; "undeclared")]
    #[test_case(true, "for (let call = 0; call < 17; call++) { try { await ctx.decisions.decide({}, [question]); } catch {} }", ErrorKind::Limit, "a run makes at most 16 decision calls" ; "past_the_limit")]
    fn a_decision_the_run_may_not_make_stops_it(
        declared: bool,
        body: &str,
        kind: ErrorKind,
        wanted: &str,
    ) {
        let error = error(run(&deciding(declared, body)));

        assert_eq!(error.kind, kind);
        assert!(error.message.starts_with(wanted), "{}", error.message);
    }

    #[test]
    fn an_embedding_without_an_endpoint_fails_catchably_and_keeps_no_text() {
        let source = deciding(
            false,
            "try { await ctx.embeddings.rank(\"crash\", [\"secret report\"], { top_k: 1 }); } catch (error) { return error.kind; }",
        )
        .replace("decisions: false", "embeddings: true");
        let execution = run(&source);

        assert_eq!(execution.end.unwrap(), json!("unavailable"));
        assert_eq!(
            execution.effects,
            vec![Effect::Embedding {
                call: EmbeddingKind::Rank,
                items: 1,
                error: Some(FailureKind::Unavailable),
                cause: None,
            }]
        );
    }

    #[test]
    fn an_undeclared_embedding_stops_the_run() {
        let error = error(run(&deciding(
            true,
            "try { await ctx.embeddings.embed([\"a\"]); } catch {}",
        )));

        assert_eq!(error.kind, ErrorKind::Capability);
        assert_eq!(error.message, embeddings::UNDECLARED_EMBEDDINGS);
    }

    fn error(execution: Execution) -> ToolError {
        execution.end.unwrap_err()
    }

    #[test]
    fn a_tool_reads_its_own_writes_and_returns_them_with_its_writes() {
        let source = app(
            false,
            "",
            "await ctx.state.put(\"count\", 1);\nreturn { count: await ctx.state.get(\"count\"), entry: await ctx.state.entry(\"count\") };",
        );
        let execution = run(&source);
        assert_eq!(
            execution.end.unwrap(),
            json!({ "count": 1, "entry": { "key": "count", "value": 1, "revision": null } })
        );
        assert_eq!(execution.writes.len(), 1);
    }

    #[test]
    fn an_uncaught_error_is_placed_at_its_authored_line_and_writes_nothing() {
        let source = app(
            false,
            "",
            &format!("await ctx.state.put(\"count\", 1);\n\n  throw new Error(\"{BOOM}\");"),
        );
        let execution = run(&source);
        assert!(execution.writes.is_empty());
        let error = error(execution);
        assert_eq!(error.kind, ErrorKind::Script);
        assert!(error.message.contains(BOOM));
        assert_eq!(error.line, Some(line_of(&source, BOOM)));
    }

    #[test]
    fn a_busy_loop_is_stopped_by_its_compute_budget() {
        let limits = AppLimits {
            polls: 50,
            ..AppLimits::default()
        };
        let source = app(false, "", "while (true) {}");
        let error = error(execute_with(&source, &[], limits, &EchoHost::default()));
        assert_eq!(
            (error.kind, error.message.as_str()),
            (ErrorKind::Limit, POLLS_EXCEEDED)
        );
    }

    #[test]
    fn logs_past_their_limit_stop_the_call() {
        let limits = AppLimits {
            max_logs: 2,
            ..AppLimits::default()
        };
        let source = app(
            false,
            "",
            "for (let i = 0; i < 3; i++) ctx.log(\"line\", i);",
        );
        let error = error(execute_with(&source, &[], limits, &EchoHost::default()));
        assert_eq!(
            (error.kind, error.message.as_str()),
            (ErrorKind::Limit, LOGS_EXCEEDED)
        );
    }

    #[test]
    fn a_read_only_tool_that_writes_is_stopped_even_when_it_catches() {
        let source = app(
            true,
            "",
            "try {\n  await ctx.state.put(\"count\", 1);\n} catch {}\nreturn 1;",
        );
        let error = error(run(&source));
        assert_eq!(
            (error.kind, error.message.as_str()),
            (ErrorKind::ReadOnly, READ_ONLY_WRITE)
        );
        assert_eq!(error.line, Some(line_of(&source, "ctx.state.put")));
    }

    #[test_case(true, "method: \"POST\", url: \"https://api.example.com/x\"", ErrorKind::ReadOnly ; "a_read_only_post")]
    #[test_case(false, "url: \"https://other.example.com/x\"", ErrorKind::Capability ; "an_undeclared_origin")]
    #[test_case(false, "url: \"https://api.example.com/x\", bearer: \"OTHER\"", ErrorKind::Capability ; "an_undeclared_secret")]
    fn a_request_the_app_may_not_send_is_stopped_before_it_is_sent(
        read_only: bool,
        request: &str,
        expected: ErrorKind,
    ) {
        let host = EchoHost::default();
        let source = app(
            read_only,
            "",
            &format!("try {{ await ctx.http({{ {request} }}); }} catch {{}}\nreturn 1;"),
        );
        let error = error(execute_with(&source, &[], AppLimits::default(), &host));
        assert_eq!(error.kind, expected);
        assert!(host.sent.lock().unwrap().is_empty());
    }

    #[test]
    fn a_secret_is_sent_and_never_seen_by_the_tool() {
        let host = EchoHost::default();
        let source = app(
            true,
            "",
            &format!(
                "const response = await ctx.http({{ url: \"{ORIGIN}/me\", bearer: \"API_TOKEN\", query: {{ page: 2 }} }});\nctx.log(response.text, response.headers);\nreturn response;"
            ),
        );
        let execution = execute_with(&source, &[], AppLimits::default(), &host);
        let result = execution.end.unwrap();
        let sent = host.sent.lock().unwrap();
        assert_eq!(sent[0].0, format!("{ORIGIN}/me?page=2"));
        assert!(sent[0].1.iter().any(|(_, value)| value.contains(SECRET)));
        let seen = format!("{result} {:?} {:?}", execution.logs, execution.effects);
        assert!(!seen.contains(SECRET));
        assert!(seen.contains("[secret:API_TOKEN]"));
        assert_eq!(
            serde_json::to_value(&execution.effects).unwrap(),
            json!([{ "kind": "http", "method": "GET", "origin": ORIGIN, "path": "/me", "status": 200 }])
        );
    }

    #[test]
    fn a_secret_one_request_sent_is_hidden_in_every_later_response() {
        let host = FixedHost {
            secret: SECRET,
            body: format!("you sent {SECRET} before").into_bytes(),
        };
        let source = app(
            true,
            "",
            &format!(
                "await ctx.http({{ url: \"{ORIGIN}/a\", bearer: \"API_TOKEN\" }});\nconst later = await ctx.http({{ url: \"{ORIGIN}/b\" }});\nctx.log(later.text);\nreturn later.text;"
            ),
        );
        let execution = execute_with(&source, &[], AppLimits::default(), &host);
        let seen = format!("{:?} {:?}", execution.end, execution.logs);
        assert!(!seen.contains(SECRET), "{seen}");
        assert!(seen.contains(PLACEHOLDER), "{seen}");
    }

    #[test_case(QUOTED_SECRET, json!({ "token": QUOTED_SECRET }).to_string() ; "an_escaped_secret_in_json")]
    #[test_case(NUMERIC_SECRET, format!("{{\"pin\":{NUMERIC_SECRET}}}") ; "a_numeric_secret_in_json")]
    #[test_case(SECRET, format!("{}{SECRET}", "x".repeat(MAX_RESPONSE_BYTES - SECRET_PREFIX_BYTES)) ; "a_secret_split_by_the_cut")]
    fn every_spelling_of_a_secret_is_hidden(secret: &'static str, body: String) {
        let host = FixedHost {
            secret,
            body: body.into_bytes(),
        };
        let source = app(
            true,
            "",
            &format!(
                "const response = await ctx.http({{ url: \"{ORIGIN}/me\", bearer: \"API_TOKEN\" }});\nreturn {{ tail: response.text.slice(-64), json: response.json ?? null }};"
            ),
        );
        let result = execute_with(&source, &[], AppLimits::default(), &host)
            .end
            .unwrap()
            .to_string();
        let escaped = serde_json::to_string(secret).unwrap();
        for form in [
            secret,
            escaped.trim_matches('"'),
            &secret[..SECRET_PREFIX_BYTES],
        ] {
            assert!(!result.contains(form), "{form} leaked into {result}");
        }
    }

    #[test]
    fn a_url_with_credentials_is_refused_before_it_is_sent() {
        let host = EchoHost::default();
        let source = app(
            true,
            "",
            "try {\n  await ctx.http({ url: \"https://user:pass@api.example.com/x\" });\n} catch (error) {\n  return error.message;\n}",
        );
        let execution = execute_with(&source, &[], AppLimits::default(), &host);
        assert_eq!(execution.end.unwrap(), json!(URL_CREDENTIALS));
        assert!(host.sent.lock().unwrap().is_empty());
    }

    #[test]
    fn a_tool_may_catch_a_conflict_on_an_explicit_expectation() {
        let source = app(
            false,
            "",
            "try {\n  await ctx.state.put(\"count\", 2, { expect: \"absent\" });\n} catch (error) {\n  return error.kind;\n}",
        );
        let execution = execute_with(
            &source,
            &[("count", json!(1))],
            AppLimits::default(),
            &EchoHost::default(),
        );
        assert_eq!(execution.end.unwrap(), json!("conflict"));
        assert!(execution.writes.is_empty());
    }

    #[test]
    fn a_result_against_the_output_schema_fails_and_writes_nothing() {
        let source = app(
            false,
            ", output: { type: \"integer\" }",
            "await ctx.state.put(\"count\", 1);\nreturn \"one\";",
        );
        let execution = run(&source);
        assert!(execution.writes.is_empty());
        let error = error(execution);
        assert_eq!(error.kind, ErrorKind::Output);
        assert!(error.message.starts_with(OUTPUT_MISMATCH));
    }

    #[test]
    fn an_undefined_result_is_null() {
        assert_eq!(run(&app(true, "", "")).end.unwrap(), Value::Null);
    }

    #[test]
    fn a_type_error_is_reported_at_its_line() {
        let source = app(true, "", "const count: number = \"one\";\nreturn count;");
        let diagnostics = check(&source).unwrap();
        assert_eq!(
            diagnostics[0]
                .location
                .as_ref()
                .map(|location| location.line),
            Some(line_of(&source, "const count"))
        );
    }
}
