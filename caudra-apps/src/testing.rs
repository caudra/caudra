//! Fixture tests in a draft's `tests/*.json`. Each runs one tool call against the state it gives,
//! in memory, with a scripted host: no network and no credentials. A request the test does not
//! script fails it, and so does a scripted request the call never makes.
//!
//! ```json
//! {
//!   "tool": "add_note",
//!   "input": { "text": "ship it" },
//!   "state": { "notes/2026-01-01": [] },
//!   "http": [{ "request": { "method": "GET", "url": "https://status.example.com/api" },
//!              "response": { "status": 200, "json": { "ok": true } } }],
//!   "connections": [{ "role": "tracker", "request": { "method": "GET", "path": "rest/api/3/myself" },
//!                     "response": { "json": { "accountId": "1" } } }],
//!   "expect": { "result": { "count": 1 }, "effects": [], "state": { "notes/2026-01-01": [] } }
//! }
//! ```
//!
//! A test names a `trigger` in place of a `tool` to run the trigger's handler with a synthetic
//! event: a schedule's fires at the test clock, and a webhook's carries the test's
//! `event.headers` and `event.body`. A test names the trigger `commission_finished` to run
//! `on_commission_finished` with the test's `event.trigger`, `event.session`, `event.outcome`
//! and `event.reply` text.
//!
//! A handler's `ctx.sessions.commission` answers `test-session-<n>`, counting from 1, and opens
//! nothing; `expect.commissions` lists each as `{ prompt, cwd, model?, attach? }`. Its
//! `ctx.sessions.message` answers `queued`, or what the test's `messages` script, and sends
//! nothing; `expect.messages` lists each as `{ session, text }`. Its `ctx.notify` answers
//! `queued` and pushes nothing; `expect.notifications` lists each as `{ text, title? }`. Each
//! messaging name is bound to a session of that name.
//!
//! `ctx.decisions` asks no engine: each `decide` or `rerank` takes the next of the test's
//! `decisions`, in order, as `{ "answer": ... }`, the value the call returns, or
//! `{ "error": "unavailable" }`, the kind it fails with. A call past the list fails the test, and
//! so does a scripted answer the call never asked for.
//!
//! `ctx.models` asks no model: each call takes the next of the test's `models`, in order, in the
//! same form as `decisions`.
//!
//! `ctx.embeddings` sends no text: each `embed` or `rank` takes the next of the test's
//! `embeddings`, which are written as `decisions` are and fail the test as they do.
//!
//! `ctx.mcp` reaches no server: each call takes the next of the test's `mcp`, in order, which
//! names its `role` and `tool`, optionally the `arguments` it must send, and answers
//! `{ "text": ..., "structured": ..., "is_error": false }`, each optional, or fails with
//! `{ "error": "unavailable" }`'s kind. Every tool a role declares is granted as a read. A call
//! the next entry does not script fails the test, and so does an entry the call never made.
//!
//! `expect.error` matches a substring of the call's error; `expect.state` checks the listed
//! keys, `null` meaning absent. A secret resolves to `test-secret-<NAME>`. Each role is bound to
//! a connection named after it, with every write method it declares granted. A typed call is
//! scripted as `{ "issue": "KEY-1" }` or `{ "search": "query" }`, its `json` the data it returns.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value, json};
use url::Url;

use crate::bindings::stand_ins;
use crate::bundle::{Bundle, BundleError};
use crate::decisions::DecisionCall;
use crate::embeddings::EmbeddingCall;
use crate::endpoints::EndpointFailure;
use crate::engine::{
    AppLimits, Call, EngineError, ErrorKind, Execution, Program, ToolError, execute,
};
use crate::host::{
    AppHost, CommissionFailure, CommissionRequest, ConnectionAnswer, ConnectionCall,
    ConnectionReply, FailureKind, HostFailure, HttpAnswer, MessageRequest, Method, NotifyRequest,
    Operation, OutboundRequest, Secret,
};
use crate::mcp::{McpAnswer, McpCall, McpFailure};
use crate::meta::{AppMeta, COMMISSION_FINISHED, ToolSpec, TriggerKind, commission_tool};
use crate::models::ModelCall;
use crate::notify;
use crate::state::Memory;
use crate::triggers::{CommissionOutcome, Reply, commission_event, schedule_event};
use crate::webhook::webhook_event;

/// The clock every test runs at: 2026-01-01T00:00:00Z.
pub const TEST_NOW_MS: u64 = 1_767_225_600_000;
pub const TEST_SECRET_PREFIX: &str = "test-secret-";
pub const TEST_SESSION_PREFIX: &str = "test-session-";
pub const SCRIPTED_FAILURE: &str = "the test fails this commission";
pub const SCRIPTED_MESSAGE_FAILURE: &str = "the test fails this message";
/// How a message the test does not script is taken.
pub const TEST_MESSAGE_STATUS: &str = "queued";
/// How the test host takes every notification.
pub const TEST_NOTIFY_STATUS: &str = notify::QUEUED;
const NOTIFICATION_TEXT: &str = "text";
const NOTIFICATION_TITLE: &str = "title";
const EVENT_HEADERS: &str = "headers";
const EVENT_BODY: &str = "body";
const EVENT_TRIGGER: &str = "trigger";
const EVENT_SESSION: &str = "session";
const EVENT_OUTCOME: &str = "outcome";
const EVENT_REPLY: &str = "reply";
const COMMISSION_PROMPT: &str = "prompt";
const COMMISSION_CWD: &str = "cwd";
const COMMISSION_MODEL: &str = "model";
const COMMISSION_ATTACH: &str = "attach";
const MESSAGE_SESSION: &str = "session";
const MESSAGE_TEXT: &str = "text";
const DEFAULT_STATUS: u16 = 200;
const MAX_SCHEMA_ERRORS: usize = 8;

pub const UNSCRIPTED_REQUEST: &str = "the call sent a request the test does not script:";
pub const UNSENT_REQUEST: &str = "the test scripts a request the call never sent:";
pub const UNSCRIPTED_CONNECTION: &str =
    "the call used a connection in a way the test does not script:";
pub const UNSENT_CONNECTION: &str = "the test scripts a connection call the call never made:";
pub const UNSCRIPTED_DECISION: &str = "the call asked a decision the test does not script:";
pub const UNASKED_DECISIONS: &str = "the test scripts decisions the call never asked for:";
pub const SCRIPTED_DECISION_FAILURE: &str = "the test fails this decision";
pub const UNSCRIPTED_MODEL_CALL: &str = "the call asked a model the test does not script:";
pub const UNASKED_MODELS: &str = "the test scripts model answers the call never asked for:";
pub const SCRIPTED_MODEL_FAILURE: &str = "the test fails this model call";
pub const UNSCRIPTED_EMBEDDING: &str = "the call asked for embeddings the test does not script:";
pub const UNASKED_EMBEDDINGS: &str = "the test scripts embeddings the call never asked for:";
pub const SCRIPTED_EMBEDDING_FAILURE: &str = "the test fails this embedding call";
pub const UNSCRIPTED_MCP: &str = "the call made an MCP call the test does not script:";
pub const UNMADE_MCP: &str = "the test scripts an MCP call the call never made:";
pub const SCRIPTED_MCP_FAILURE: &str = "the test fails this MCP call";
pub const UNEXPECTED_ERROR: &str = "the call failed:";
pub const UNEXPECTED_RESULT: &str = "the call returned instead of failing:";
pub const MISSING_ERROR: &str = "the call's error does not mention";
pub const INVALID_INPUT: &str = "the input does not match the tool's input schema:";
pub const UNKNOWN_TOOL: &str = "meta.tools has no tool";
pub const UNKNOWN_TRIGGER: &str = "meta.triggers has no trigger";
pub const NO_TARGET: &str = "a test names exactly one of tool and trigger";
pub const UNKNOWN_OUTCOME: &str =
    "event.outcome must be \"completed\", \"failed\" or \"cancelled\", not";
pub const UNREADABLE_TEST: &str = "the test does not parse:";

/// One fixture test.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TestCase {
    pub tool: Option<String>,
    /// Runs the trigger's handler in place of a tool.
    pub trigger: Option<String>,
    /// A webhook's `headers` and `body`.
    #[serde(default = "empty_object")]
    pub event: Value,
    #[serde(default = "empty_object")]
    pub input: Value,
    /// The committed state before the call.
    #[serde(default)]
    pub state: Map<String, Value>,
    /// The requests the call makes, in order, with their answers.
    #[serde(default)]
    pub http: Vec<Exchange>,
    /// The connection calls the call makes, in order, with their answers.
    #[serde(default)]
    pub connections: Vec<ConnectionExchange>,
    /// How the host answers the handler's commissions, in order; one past the list opens.
    #[serde(default)]
    pub commissions: Vec<ScriptedCommission>,
    /// How the host takes the handler's messages, in order; one past the list is queued.
    #[serde(default)]
    pub messages: Vec<ScriptedMessage>,
    /// How the engine answers the call's `ctx.decisions` calls, in order.
    #[serde(default)]
    pub decisions: Vec<ScriptedAnswer>,
    /// How the models answer the call's `ctx.models` calls, in order.
    #[serde(default)]
    pub models: Vec<ScriptedAnswer>,
    /// How the endpoint answers the call's `ctx.embeddings` calls, in order.
    #[serde(default)]
    pub embeddings: Vec<ScriptedAnswer>,
    /// The call's `ctx.mcp` calls, in order, with their answers.
    #[serde(default)]
    pub mcp: Vec<ScriptedMcp>,
    #[serde(default)]
    pub expect: Expectation,
}

/// One MCP call the test expects, and its answer or a failure of `error`'s kind.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptedMcp {
    pub role: String,
    pub tool: String,
    /// What the call must send, when given.
    pub arguments: Option<Map<String, Value>>,
    #[serde(default)]
    pub text: String,
    pub structured: Option<Value>,
    #[serde(default)]
    pub is_error: bool,
    pub error: Option<FailureKind>,
}

/// One decision, model or embedding call's answer, or a failure of `error`'s kind.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptedAnswer {
    #[serde(default, deserialize_with = "present")]
    pub answer: Option<Value>,
    pub error: Option<FailureKind>,
}

/// One commission's answer: a session, or a failure of `error`'s kind.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptedCommission {
    pub error: Option<FailureKind>,
}

/// One message's answer: how the hub took it, or a failure of `error`'s kind.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptedMessage {
    pub status: Option<String>,
    pub error: Option<FailureKind>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectionExchange {
    pub role: String,
    pub request: ExpectedConnectionCall,
    pub response: ScriptedResponse,
}

/// One of a REST request by `method` and `path`, an `issue` key, or a `search` query.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExpectedConnectionCall {
    #[serde(default = "default_method")]
    pub method: Method,
    /// Without its query, which `query` checks when given.
    pub path: Option<String>,
    pub query: Option<BTreeMap<String, String>>,
    pub issue: Option<String>,
    pub search: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Exchange {
    pub request: ExpectedRequest,
    pub response: ScriptedResponse,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExpectedRequest {
    #[serde(default = "default_method")]
    pub method: Method,
    /// With its query, as sent.
    pub url: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptedResponse {
    #[serde(default = "default_status")]
    pub status: u16,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    pub json: Option<Value>,
    pub text: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Expectation {
    /// The result, `null` included, when given.
    #[serde(default, deserialize_with = "present")]
    pub result: Option<Value>,
    /// A substring of the error the call must fail with.
    pub error: Option<String>,
    /// Every effect, in order.
    pub effects: Option<Vec<Value>>,
    /// The listed keys after the call; `null` for absent.
    pub state: Option<Map<String, Value>>,
    /// Every notification the call pushed, in order, as `{ text, title? }`.
    pub notifications: Option<Vec<Value>>,
    /// Every commission the call asked for, in order, as `{ prompt, cwd, model?, attach? }`.
    pub commissions: Option<Vec<Value>>,
    /// Every message the call sent, in order, as `{ session, text }`.
    pub messages: Option<Vec<Value>>,
}

/// How one test went. It passed when `failures` is empty.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TestResult {
    /// The test's file name without `.json`.
    pub name: String,
    pub failures: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum TestError {
    #[error(transparent)]
    Bundle(#[from] BundleError),
    #[error(transparent)]
    Program(#[from] EngineError),
}

/// Answers each request from the test's script, in order.
struct ScriptedHost {
    exchanges: Mutex<VecDeque<Exchange>>,
    connections: Mutex<VecDeque<ConnectionExchange>>,
    problems: Mutex<Vec<String>>,
    commissions: Mutex<VecDeque<ScriptedCommission>>,
    messages: Mutex<VecDeque<ScriptedMessage>>,
    decisions: Mutex<VecDeque<ScriptedAnswer>>,
    models: Mutex<VecDeque<ScriptedAnswer>>,
    embeddings: Mutex<VecDeque<ScriptedAnswer>>,
    mcp: Mutex<VecDeque<ScriptedMcp>>,
    notifications: Mutex<Vec<Value>>,
    commissioned: Mutex<Vec<Value>>,
    sent: Mutex<Vec<Value>>,
    opened: AtomicU32,
}

impl TestCase {
    /// What the test runs in the app `meta` describes, with the handler's event when it runs a
    /// trigger, or why it names nothing it can.
    pub(crate) fn target(&self, meta: &AppMeta) -> Result<(ToolSpec, Option<Value>), String> {
        match (&self.tool, &self.trigger) {
            (Some(tool), None) => meta
                .tool(tool)
                .map(|tool| (tool.clone(), None))
                .ok_or_else(|| format!("{UNKNOWN_TOOL} {tool}")),
            (None, Some(name)) if name == COMMISSION_FINISHED && meta.commission_finished => {
                Ok((commission_tool(), Some(self.commission_event()?)))
            }
            (None, Some(name)) => {
                let trigger = meta
                    .trigger(name)
                    .ok_or_else(|| format!("{UNKNOWN_TRIGGER} {name}"))?;
                let event = match &trigger.kind {
                    TriggerKind::Schedule { .. } => {
                        let mut event = schedule_event(name, TEST_NOW_MS);
                        event["fired_at"] = TEST_NOW_MS.into();
                        event
                    }
                    TriggerKind::Webhook { .. } => webhook_event(
                        name,
                        self.event[EVENT_HEADERS]
                            .as_object()
                            .cloned()
                            .unwrap_or_default(),
                        self.event.get(EVENT_BODY).cloned().unwrap_or(Value::Null),
                        TEST_NOW_MS,
                    ),
                };
                Ok((trigger.tool(), Some(event)))
            }
            _ => Err(NO_TARGET.to_owned()),
        }
    }

    /// The `on_commission_finished` event of the test's `event.trigger`, `event.session`,
    /// `event.outcome`, `completed` when absent, and `event.reply`.
    fn commission_event(&self) -> Result<Value, String> {
        let field = |name| self.event[name].as_str().unwrap_or_default();
        let session = match field(EVENT_SESSION) {
            "" => format!("{TEST_SESSION_PREFIX}1"),
            session => session.to_owned(),
        };
        let outcome = match self.event.get(EVENT_OUTCOME) {
            None => CommissionOutcome::Completed,
            Some(given) => [
                CommissionOutcome::Completed,
                CommissionOutcome::Failed,
                CommissionOutcome::Cancelled,
            ]
            .into_iter()
            .find(|outcome| given.as_str() == Some(outcome.as_str()))
            .ok_or_else(|| format!("{UNKNOWN_OUTCOME} {given}"))?,
        };
        let mut reply = Reply::default();
        reply.push(field(EVENT_REPLY));
        Ok(commission_event(
            field(EVENT_TRIGGER),
            &session,
            outcome,
            Some(&reply),
        ))
    }
}

impl TestResult {
    pub fn passed(&self) -> bool {
        self.failures.is_empty()
    }
}

fn empty_object() -> Value {
    Value::Object(Map::new())
}

const fn default_method() -> Method {
    Method::Get
}

const fn default_status() -> u16 {
    DEFAULT_STATUS
}

fn present<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

pub(crate) fn parse_test(content: &[u8]) -> Result<TestCase, serde_json::Error> {
    serde_json::from_slice(content)
}

/// Runs every test of `bundle`, in file name order. Blocks.
pub fn run_tests(bundle: &Bundle) -> Result<Vec<TestResult>, TestError> {
    let program = Program::compile(bundle.source()?)?;
    let limits = AppLimits::default();
    Ok(bundle
        .tests()
        .map(|(name, content)| TestResult {
            name: name.to_owned(),
            failures: match parse_test(content) {
                Ok(case) => run_case(&program, case, &limits),
                Err(error) => vec![format!("{UNREADABLE_TEST} {error}")],
            },
        })
        .collect())
}

fn run_case(program: &Program, case: TestCase, limits: &AppLimits) -> Vec<String> {
    let (tool, event) = match case.target(program.meta()) {
        Ok(target) => target,
        Err(problem) => return vec![problem],
    };
    let handler = event.is_some();
    let input = event.unwrap_or(case.input);
    let host = ScriptedHost {
        exchanges: Mutex::new(case.http.into()),
        connections: Mutex::new(case.connections.into()),
        problems: Mutex::default(),
        commissions: Mutex::new(case.commissions.into()),
        messages: Mutex::new(case.messages.into()),
        decisions: Mutex::new(case.decisions.into()),
        models: Mutex::new(case.models.into()),
        embeddings: Mutex::new(case.embeddings.into()),
        mcp: Mutex::new(case.mcp.into()),
        notifications: Mutex::default(),
        commissioned: Mutex::default(),
        sent: Mutex::default(),
        opened: AtomicU32::default(),
    };
    let bindings = stand_ins(&program.meta().uses);
    let mut state = Memory::new(case.state);
    let schema_errors = match handler {
        true => Vec::new(),
        false => program.input_errors(&tool.name, &input, MAX_SCHEMA_ERRORS),
    };
    let execution = if schema_errors.is_empty() {
        execute(Call {
            program,
            tool: &tool,
            input,
            committed: Box::new(state.clone()),
            host: &host,
            limits,
            bindings: &bindings,
            handler,
        })
    } else {
        Execution {
            end: Err(ToolError::new(
                ErrorKind::Script,
                format!("{INVALID_INPUT} {}", schema_errors.join("; ")),
            )),
            effects: Vec::new(),
            logs: Vec::new(),
            writes: Vec::new(),
        }
    };
    let mut failures = host
        .problems
        .into_inner()
        .unwrap_or_else(PoisonError::into_inner);
    failures.extend(
        host.exchanges
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner)
            .into_iter()
            .map(|exchange| {
                format!(
                    "{UNSENT_REQUEST} {} {}",
                    exchange.request.method.as_str(),
                    exchange.request.url
                )
            }),
    );
    failures.extend(
        host.connections
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner)
            .into_iter()
            .map(|exchange| {
                format!(
                    "{UNSENT_CONNECTION} {} {}",
                    exchange.role,
                    exchange.request.describe()
                )
            }),
    );
    for (script, problem) in [
        (host.decisions, UNASKED_DECISIONS),
        (host.models, UNASKED_MODELS),
        (host.embeddings, UNASKED_EMBEDDINGS),
    ] {
        let unasked = script
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner)
            .len();
        if unasked > 0 {
            failures.push(format!("{problem} {unasked}"));
        }
    }
    failures.extend(
        host.mcp
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner)
            .into_iter()
            .map(|scripted| format!("{UNMADE_MCP} {} {}", scripted.role, scripted.tool)),
    );
    let expect = case.expect;
    match (&execution.end, &expect.error) {
        (Ok(result), Some(_)) => failures.push(format!("{UNEXPECTED_RESULT} {result}")),
        (Err(error), Some(wanted)) if !error.to_string().contains(wanted.as_str()) => {
            failures.push(format!("{MISSING_ERROR} {wanted:?}: {error}"));
        }
        (Err(error), None) => failures.push(format!("{UNEXPECTED_ERROR} {error}")),
        _ => {}
    }
    if let (Some(wanted), Ok(result)) = (&expect.result, &execution.end)
        && wanted != result
    {
        failures.push(mismatch("result", wanted, result));
    }
    if let Some(wanted) = &expect.effects {
        let found: Vec<Value> = execution
            .effects
            .iter()
            .filter_map(|effect| serde_json::to_value(effect).ok())
            .collect();
        if *wanted != found {
            failures.push(mismatch(
                "effects",
                &Value::Array(wanted.clone()),
                &Value::Array(found),
            ));
        }
    }
    for (what, wanted, found) in [
        ("notifications", expect.notifications, host.notifications),
        ("commissions", expect.commissions, host.commissioned),
        ("messages", expect.messages, host.sent),
    ] {
        let found = found.into_inner().unwrap_or_else(PoisonError::into_inner);
        if let Some(wanted) = wanted
            && wanted != found
        {
            failures.push(mismatch(what, &Value::Array(wanted), &Value::Array(found)));
        }
    }
    if let Some(wanted) = &expect.state {
        state.apply(execution.writes);
        for (key, value) in wanted {
            let found = state.value(key).unwrap_or(Value::Null);
            if *value != found {
                failures.push(mismatch(&format!("state {key:?}"), value, &found));
            }
        }
    }
    failures
}

impl ExpectedConnectionCall {
    fn matches(&self, operation: &Operation) -> bool {
        match operation {
            Operation::Request(request) => {
                self.issue.is_none()
                    && self.search.is_none()
                    && self.method.as_str() == request.method.as_str()
                    && self
                        .path
                        .as_deref()
                        .map(|path| path.trim_start_matches('/'))
                        == Some(request.path.as_str())
                    && self.query.as_ref().is_none_or(|query| {
                        query
                            .iter()
                            .map(|(name, value)| (name.as_str(), value.as_str()))
                            .eq(request
                                .query
                                .iter()
                                .map(|(name, value)| (name.as_str(), value.as_str())))
                    })
            }
            Operation::Issue { key, .. } => self.issue.as_ref() == Some(key),
            Operation::Search { query, .. } => self.search.as_ref() == Some(query),
        }
    }

    fn describe(&self) -> String {
        match (&self.issue, &self.search, &self.path) {
            (Some(key), _, _) => format!("issue {key}"),
            (None, Some(query), _) => format!("search {query}"),
            (None, None, path) => format!(
                "{} {}",
                self.method.as_str(),
                path.as_deref().unwrap_or_default()
            ),
        }
    }
}

fn describe(operation: &Operation) -> String {
    match operation {
        Operation::Request(request) => format!("{} {}", request.method.as_str(), request.path),
        Operation::Issue { key, .. } => format!("issue {key}"),
        Operation::Search { query, .. } => format!("search {query}"),
    }
}

fn scripted_answer(response: ScriptedResponse) -> HttpAnswer {
    let body = match (response.json, response.text) {
        (Some(json), _) => json.to_string(),
        (None, Some(text)) => text,
        (None, None) => String::new(),
    };
    HttpAnswer {
        status: response.status,
        headers: response.headers.into_iter().collect(),
        body: body.into_bytes(),
        truncated: false,
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn mismatch(what: &str, expected: &Value, found: &Value) -> String {
    format!("{what} differs\n  expected: {expected}\n  found:    {found}")
}

impl ScriptedHost {
    /// The next of `answers`, or `unscripted` as a problem when none is left.
    fn scripted(
        &self,
        answers: &Mutex<VecDeque<ScriptedAnswer>>,
        unscripted: String,
        failure: &str,
    ) -> Result<Value, EndpointFailure> {
        let Some(scripted) = lock(answers).pop_front() else {
            lock(&self.problems).push(unscripted.clone());
            return Err(HostFailure::new(FailureKind::Refused, unscripted).into());
        };
        match scripted.error {
            Some(kind) => Err(HostFailure::new(kind, failure).into()),
            None => Ok(scripted.answer.unwrap_or(Value::Null)),
        }
    }
}

impl AppHost for ScriptedHost {
    fn now_ms(&self) -> u64 {
        TEST_NOW_MS
    }

    fn secret(&self, name: &str) -> Result<Secret, HostFailure> {
        Ok(Secret::new(format!("{TEST_SECRET_PREFIX}{name}")))
    }

    fn send(&self, request: OutboundRequest) -> Result<HttpAnswer, HostFailure> {
        let described = format!("{} {}", request.method.as_str(), request.url);
        let mut exchanges = self
            .exchanges
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let scripted = exchanges.front().is_some_and(|exchange| {
            exchange.request.method == request.method
                && Url::parse(&exchange.request.url).is_ok_and(|url| url == request.url)
        });
        let Some(Exchange { response, .. }) = scripted.then(|| exchanges.pop_front()).flatten()
        else {
            let problem = format!("{UNSCRIPTED_REQUEST} {described}");
            self.problems
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(problem.clone());
            return Err(HostFailure::new(FailureKind::Refused, problem));
        };
        Ok(scripted_answer(response))
    }

    fn connection(&self, call: ConnectionCall) -> ConnectionAnswer {
        let mut exchanges = self
            .connections
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let scripted = exchanges.front().is_some_and(|exchange| {
            exchange.role == call.connection && exchange.request.matches(&call.operation)
        });
        let Some(ConnectionExchange { response, .. }) =
            scripted.then(|| exchanges.pop_front()).flatten()
        else {
            let problem = format!(
                "{UNSCRIPTED_CONNECTION} {} {}",
                call.connection,
                describe(&call.operation)
            );
            self.problems
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(problem.clone());
            return ConnectionAnswer::failed(HostFailure::new(FailureKind::Refused, problem));
        };
        let reply = match call.operation {
            Operation::Request(_) => ConnectionReply::Http(scripted_answer(response)),
            Operation::Issue { .. } | Operation::Search { .. } => {
                ConnectionReply::Data(response.json.unwrap_or(Value::Null))
            }
        };
        ConnectionAnswer {
            reply: Ok(reply),
            hidden: Vec::new(),
        }
    }

    fn commission(&self, request: CommissionRequest) -> Result<String, CommissionFailure> {
        let mut commissioned = json!({
            COMMISSION_PROMPT: request.prompt,
            COMMISSION_CWD: request.cwd,
        });
        if let Some(model) = request.model {
            commissioned[COMMISSION_MODEL] = model.into();
        }
        if !request.attach.is_empty() {
            commissioned[COMMISSION_ATTACH] = request.attach.into();
        }
        lock(&self.commissioned).push(commissioned);
        let scripted = self
            .commissions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front();
        if let Some(kind) = scripted.and_then(|answer| answer.error) {
            return Err(HostFailure::new(kind, SCRIPTED_FAILURE).into());
        }
        let opened = self.opened.fetch_add(1, Ordering::Relaxed) + 1;
        Ok(format!("{TEST_SESSION_PREFIX}{opened}"))
    }

    fn message(&self, request: MessageRequest) -> Result<String, HostFailure> {
        lock(&self.sent).push(json!({
            MESSAGE_SESSION: request.session,
            MESSAGE_TEXT: request.text,
        }));
        let scripted = self
            .messages
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
            .unwrap_or_default();
        match (scripted.error, scripted.status) {
            (Some(kind), _) => Err(HostFailure::new(kind, SCRIPTED_MESSAGE_FAILURE)),
            (None, status) => Ok(status.unwrap_or_else(|| TEST_MESSAGE_STATUS.to_owned())),
        }
    }

    fn notify(&self, request: NotifyRequest) -> Result<String, HostFailure> {
        let mut pushed = json!({ NOTIFICATION_TEXT: request.text });
        if let Some(title) = request.title {
            pushed[NOTIFICATION_TITLE] = title.into();
        }
        self.notifications
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(pushed);
        Ok(TEST_NOTIFY_STATUS.to_owned())
    }

    fn decide(&self, call: DecisionCall) -> Result<Value, EndpointFailure> {
        self.scripted(
            &self.decisions,
            format!("{UNSCRIPTED_DECISION} {}", call.kind.as_str()),
            SCRIPTED_DECISION_FAILURE,
        )
    }

    fn embed(&self, call: EmbeddingCall) -> Result<Value, EndpointFailure> {
        self.scripted(
            &self.embeddings,
            format!("{UNSCRIPTED_EMBEDDING} {}", call.kind.as_str()),
            SCRIPTED_EMBEDDING_FAILURE,
        )
    }

    fn structured(&self, call: ModelCall) -> Result<Value, HostFailure> {
        self.scripted(
            &self.models,
            format!("{UNSCRIPTED_MODEL_CALL} {}", call.model),
            SCRIPTED_MODEL_FAILURE,
        )
        .map_err(|failure| failure.failure)
    }

    fn mcp(&self, call: McpCall) -> Result<McpAnswer, McpFailure> {
        let mut scripts = lock(&self.mcp);
        let scripted = scripts.front().is_some_and(|scripted| {
            scripted.role == call.server
                && scripted.tool == call.tool
                && scripted
                    .arguments
                    .as_ref()
                    .is_none_or(|arguments| *arguments == call.arguments)
        });
        let Some(scripted) = scripted.then(|| scripts.pop_front()).flatten() else {
            let problem = format!(
                "{UNSCRIPTED_MCP} {} {} {}",
                call.server,
                call.tool,
                Value::Object(call.arguments)
            );
            lock(&self.problems).push(problem.clone());
            return Err(HostFailure::new(FailureKind::Refused, problem).into());
        };
        match scripted.error {
            Some(kind) => Err(HostFailure::new(kind, SCRIPTED_MCP_FAILURE).into()),
            None => Ok(McpAnswer {
                text: scripted.text,
                structured: scripted.structured,
                is_error: scripted.is_error,
            }),
        }
    }
}
