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
//! `expect.error` matches a substring of the call's error; `expect.state` checks the listed
//! keys, `null` meaning absent. A secret resolves to `test-secret-<NAME>`. Each role is bound to
//! a connection named after it, with every write method it declares granted. A typed call is
//! scripted as `{ "issue": "KEY-1" }` or `{ "search": "query" }`, its `json` the data it returns.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};
use url::Url;

use crate::bindings::stand_ins;
use crate::bundle::{Bundle, BundleError};
use crate::engine::{
    AppLimits, Call, EngineError, ErrorKind, Execution, Program, ToolError, execute,
};
use crate::host::{
    AppHost, ConnectionAnswer, ConnectionCall, ConnectionReply, FailureKind, HostFailure,
    HttpAnswer, Method, Operation, OutboundRequest, Secret,
};
use crate::state::Memory;

/// The clock every test runs at: 2026-01-01T00:00:00Z.
pub const TEST_NOW_MS: u64 = 1_767_225_600_000;
pub const TEST_SECRET_PREFIX: &str = "test-secret-";
const DEFAULT_STATUS: u16 = 200;
const MAX_SCHEMA_ERRORS: usize = 8;

pub const UNSCRIPTED_REQUEST: &str = "the call sent a request the test does not script:";
pub const UNSENT_REQUEST: &str = "the test scripts a request the call never sent:";
pub const UNSCRIPTED_CONNECTION: &str =
    "the call used a connection in a way the test does not script:";
pub const UNSENT_CONNECTION: &str = "the test scripts a connection call the call never made:";
pub const UNEXPECTED_ERROR: &str = "the call failed:";
pub const UNEXPECTED_RESULT: &str = "the call returned instead of failing:";
pub const MISSING_ERROR: &str = "the call's error does not mention";
pub const INVALID_INPUT: &str = "the input does not match the tool's input schema:";
pub const UNKNOWN_TOOL: &str = "meta.tools has no tool";
pub const UNREADABLE_TEST: &str = "the test does not parse:";

/// One fixture test.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TestCase {
    pub tool: String,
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
    #[serde(default)]
    pub expect: Expectation,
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
    let Some(tool) = program.meta().tool(&case.tool) else {
        return vec![format!("{UNKNOWN_TOOL} {}", case.tool)];
    };
    let host = ScriptedHost {
        exchanges: Mutex::new(case.http.into()),
        connections: Mutex::new(case.connections.into()),
        problems: Mutex::default(),
    };
    let bindings = stand_ins(&program.meta().uses.connections);
    let mut state = Memory::new(case.state);
    let schema_errors = program.input_errors(&tool.name, &case.input, MAX_SCHEMA_ERRORS);
    let execution = if schema_errors.is_empty() {
        execute(Call {
            program,
            tool,
            input: case.input,
            committed: Box::new(state.clone()),
            host: &host,
            limits,
            bindings: &bindings,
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

fn mismatch(what: &str, expected: &Value, found: &Value) -> String {
    format!("{what} differs\n  expected: {expected}\n  found:    {found}")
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
}
