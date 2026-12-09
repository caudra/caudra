//! `ctx.mcp.<role>.call(tool, args?, { timeout? })` for app tools. [`check`] holds a call to the
//! role's declaration and the tools its binding grants before anything is sent; [`perform`] asks
//! the host, which calls the tool on the user's MCP server the role is bound to, and answers the
//! guest `{ text, structured?, is_error }` with every secret the run resolved hidden. Neither the
//! effect nor the run ledger keeps the arguments or the result.

use std::time::Duration;

use caudra_storage::apps::AppBinding;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::bindings::{MCP_SERVICE, granted_tool};
use crate::engine::{Effect, ErrorKind, Outcome, ToolError};
use crate::host::{
    AppHost, FailureKind, HostFailure, MAX_REQUEST_BODY_BYTES, MAX_RESPONSE_BYTES, Redactor,
};
use crate::http::{self, Performed, Refusal, failed};
use crate::meta::Uses;

/// The most MCP tool calls one run may make.
pub const MAX_MCP_CALLS: u32 = 32;
pub const UNDECLARED_MCP_ROLE: &str = "ctx.mcp reaches only the roles in meta.uses.mcp, not";
pub const UNBOUND_MCP_ROLE: &str =
    "has no MCP binding this revision accepts: publish the app again or call apps.bind";
pub const UNGRANTED_TOOL: &str = "the role's grant does not include the tool";
pub const READ_ONLY_MCP: &str =
    "a read-only tool may call only MCP tools its server says only read, not";
pub const TOO_MANY_MCP_CALLS: &str = "a run makes at most";
pub const ARGUMENTS_NOT_OBJECT: &str = "ctx.mcp arguments must be an object";
pub const ARGUMENTS_TOO_LARGE: &str = "ctx.mcp arguments are over their limit of";
pub const UNKNOWN_OUTCOME: &str = "may have reached the MCP server before the call gave up on it, so whether it took effect is unknown: check the server before trying again";
const ANSWER_TEXT: &str = "text";
const ANSWER_STRUCTURED: &str = "structured";
const ANSWER_IS_ERROR: &str = "is_error";
const ANSWER_TRUNCATED: &str = "truncated";

/// A call as the guest wrote it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GuestCall {
    tool: String,
    #[serde(default)]
    arguments: Value,
    /// Seconds.
    timeout: Option<f64>,
}

/// A checked call through the MCP server a role is bound to.
#[derive(Debug, Clone, PartialEq)]
pub struct McpCall {
    /// The server's name in the user's MCP config.
    pub server: String,
    /// The authority digest the binding granted the tools under.
    pub authority: String,
    pub tool: String,
    pub arguments: Map<String, Value>,
    /// The tool's timeout, cut to what the call's wall time has left.
    pub timeout: Duration,
    /// The tool was granted as a write. A tool granted as a read that the server now lists as a
    /// write is refused.
    pub write: bool,
}

/// What the tool answered: its text blocks joined, and its `structuredContent`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct McpAnswer {
    pub text: String,
    pub structured: Option<Value>,
    /// The server flagged the result as a failure of the tool.
    pub is_error: bool,
}

/// Why the host gave no answer, when it knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpCause {
    /// The server's definition is not the one the binding granted.
    ServerChanged,
    /// The user's MCP config no longer defines the server.
    ServerRemoved,
    ServerDisabled,
    /// The tool was granted as a read, and the server now lists it as a write.
    GrantChanged,
    /// The server no longer lists the tool.
    ToolGone,
    /// The server needs a sign-in on the MCP page.
    SignIn,
    StartFailed,
    /// The user's config keeps the tool from every agent: `disabled_tools`, `allowed_tools` or
    /// a deny rule.
    Refused,
    /// The user's MCP config did not read, so whether it still defines the server is unknown.
    ConfigUnreadable,
}

/// An MCP call that has no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpFailure {
    pub failure: HostFailure,
    pub cause: Option<McpCause>,
}

impl McpFailure {
    pub fn new(failure: HostFailure, cause: McpCause) -> Self {
        Self {
            failure,
            cause: Some(cause),
        }
    }
}

impl From<HostFailure> for McpFailure {
    fn from(failure: HostFailure) -> Self {
        Self {
            failure,
            cause: None,
        }
    }
}

/// A checked call waiting for its turn.
pub(crate) struct Pending {
    role: String,
    binding: AppBinding,
    tool: String,
    arguments: Map<String, Value>,
    timeout: Duration,
    write: bool,
}

/// Reads and checks a call through `role`: every stop before any failure the tool could catch,
/// so no `catch` hides a call the app may not make.
pub(crate) fn check(
    role: &str,
    payload: Value,
    uses: &Uses,
    bindings: &[AppBinding],
    read_only: bool,
    made: u32,
) -> Result<Pending, Refusal> {
    let declared = uses.mcp_role(role).ok_or_else(|| {
        Refusal::Stop(
            ErrorKind::Capability,
            format!("{UNDECLARED_MCP_ROLE} {role}"),
        )
    })?;
    if made >= MAX_MCP_CALLS {
        return Err(Refusal::Stop(
            ErrorKind::Limit,
            format!("{TOO_MANY_MCP_CALLS} {MAX_MCP_CALLS} MCP calls"),
        ));
    }
    let call: GuestCall =
        serde_json::from_value(payload).map_err(|error| Refusal::Invalid(error.to_string()))?;
    let binding = bindings
        .iter()
        .find(|binding| binding.role == role && binding.service == MCP_SERVICE)
        .ok_or_else(|| Refusal::Stop(ErrorKind::Capability, format!("{role} {UNBOUND_MCP_ROLE}")))?
        .clone();
    let write = binding
        .methods
        .iter()
        .map(|granted| granted_tool(granted))
        .find(|(granted, _)| *granted == call.tool)
        .filter(|_| declared.tools.contains(&call.tool))
        .map(|(_, write)| write)
        .ok_or_else(|| {
            Refusal::Stop(
                ErrorKind::Capability,
                format!("{UNGRANTED_TOOL} {}: {role}", call.tool),
            )
        })?;
    if read_only && write {
        return Err(Refusal::Stop(
            ErrorKind::ReadOnly,
            format!("{READ_ONLY_MCP} {}", call.tool),
        ));
    }
    let arguments = match call.arguments {
        Value::Null => Map::new(),
        Value::Object(arguments) => arguments,
        _ => return Err(Refusal::Invalid(ARGUMENTS_NOT_OBJECT.to_owned())),
    };
    if Value::Object(arguments.clone()).to_string().len() > MAX_REQUEST_BODY_BYTES {
        return Err(Refusal::Invalid(format!(
            "{ARGUMENTS_TOO_LARGE} {MAX_REQUEST_BODY_BYTES} bytes"
        )));
    }
    Ok(Pending {
        role: role.to_owned(),
        binding,
        tool: call.tool,
        arguments,
        timeout: http::timeout(call.timeout)?,
        write,
    })
}

/// Calls the tool within `time_left` and answers the guest with every secret the run resolved
/// hidden. A write that may have reached the server before the call gave up ends the run.
pub(crate) fn perform(
    pending: Pending,
    host: &dyn AppHost,
    time_left: Duration,
    redactor: &Redactor,
) -> Performed {
    let Pending {
        role,
        binding,
        tool,
        arguments,
        timeout,
        write,
    } = pending;
    let answer = host.mcp(McpCall {
        server: binding.connection,
        authority: binding.identity,
        tool: tool.clone(),
        arguments,
        timeout: timeout.min(time_left),
        write,
    });
    let (error, cause) = match &answer {
        Ok(_) => (None, None),
        Err(failure) => (Some(failure.failure.kind), failure.cause),
    };
    let unknown = error == Some(FailureKind::UnknownOutcome);
    Performed {
        effect: Effect::Mcp {
            role: role.clone(),
            server: binding.label,
            tool: tool.clone(),
            error,
            outcome: unknown.then_some(Outcome::Unknown),
            cause,
        },
        settlement: match answer {
            Ok(answer) => Ok(answered(answer, redactor).to_string()),
            Err(failure) => Err(failed(&failure.failure, redactor)),
        },
        halt: unknown.then(|| {
            ToolError::new(
                ErrorKind::UnknownOutcome,
                format!("{tool} through {role} {UNKNOWN_OUTCOME}"),
            )
        }),
    }
}

/// `{ text, structured?, is_error, truncated? }`, hidden, then cut to [`MAX_RESPONSE_BYTES`]: the
/// text first, and the structured content only while it fits beside it.
fn answered(answer: McpAnswer, redactor: &Redactor) -> Value {
    let mut text = redactor.text(&answer.text);
    let mut truncated = text.len() > MAX_RESPONSE_BYTES;
    text.truncate(text.floor_char_boundary(MAX_RESPONSE_BYTES));
    let structured = answer
        .structured
        .map(|structured| redactor.value(structured))
        .filter(|structured| {
            let fits = text.len() + structured.to_string().len() <= MAX_RESPONSE_BYTES;
            truncated |= !fits;
            fits
        });
    let mut value = json!({ ANSWER_TEXT: text, ANSWER_IS_ERROR: answer.is_error });
    if let Some(structured) = structured {
        value[ANSWER_STRUCTURED] = structured;
    }
    if truncated {
        value[ANSWER_TRUNCATED] = Value::Bool(true);
    }
    value
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use serde_json::json;
    use test_case::test_case;

    use super::{
        ANSWER_STRUCTURED, ANSWER_TEXT, ANSWER_TRUNCATED, ARGUMENTS_NOT_OBJECT, AppBinding,
        AppHost, Effect, ErrorKind, FailureKind, HostFailure, MAX_MCP_CALLS, MAX_RESPONSE_BYTES,
        MCP_SERVICE, McpAnswer, McpCall, McpCause, McpFailure, Outcome, READ_ONLY_MCP, Redactor,
        TOO_MANY_MCP_CALLS, UNBOUND_MCP_ROLE, UNGRANTED_TOOL, Value, answered, http,
    };
    use crate::engine::{AppLimits, Call, Execution, Program, execute};
    use crate::host::{HttpAnswer, OutboundRequest, Secret};
    use crate::state::Memory;

    const ROLE: &str = "tracker";
    const SERVER: &str = "linear";
    const AUTHORITY: &str = "authority-1";
    const LIST: &str = "list_issues";
    const CREATE: &str = "create_issue";
    const CREATE_WRITE: &str = "create_issue*";
    const UNDECLARED: &str = "delete_issue";
    const ANSWER: &str = "PROJ-1 Fix reconnect";

    /// Answers every call with [`ANSWER`] and the arguments it was sent, or fails with `fail`,
    /// and records each call it got.
    #[derive(Default)]
    struct FakeServer {
        calls: Mutex<Vec<McpCall>>,
        fail: Option<(FailureKind, McpCause)>,
    }

    impl AppHost for FakeServer {
        fn now_ms(&self) -> u64 {
            0
        }

        fn secret(&self, _name: &str) -> Result<Secret, HostFailure> {
            Err(HostFailure::new(FailureKind::Refused, SERVER))
        }

        fn send(&self, _request: OutboundRequest) -> Result<HttpAnswer, HostFailure> {
            Err(HostFailure::new(FailureKind::Refused, SERVER))
        }

        fn mcp(&self, call: McpCall) -> Result<McpAnswer, McpFailure> {
            let structured = Value::Object(call.arguments.clone());
            self.calls.lock().unwrap().push(call);
            match self.fail {
                Some((kind, cause)) => Err(McpFailure::new(HostFailure::new(kind, SERVER), cause)),
                None => Ok(McpAnswer {
                    text: ANSWER.to_owned(),
                    structured: Some(structured),
                    is_error: false,
                }),
            }
        }
    }

    fn app(read_only: bool, body: &str) -> String {
        format!(
            "export const meta = {{\n  name: \"probe\",\n  description: \"Probe\",\n  tools: {{ run: {{ description: \"Run\", input: {{ type: \"object\" }}, read_only: {read_only} }} }},\n  uses: {{ mcp: {{ {ROLE}: {{ server: \"{SERVER}\", tools: [\"{LIST}\", \"{CREATE}\"] }} }} }},\n}};\nexport async function run(input: any, ctx: AppContext) {{\n{body}\n}}\n"
        )
    }

    fn binding(methods: &[&str]) -> AppBinding {
        AppBinding {
            role: ROLE.to_owned(),
            service: MCP_SERVICE.to_owned(),
            connection: SERVER.to_owned(),
            label: SERVER.to_owned(),
            identity: AUTHORITY.to_owned(),
            methods: methods.iter().map(|method| (*method).to_owned()).collect(),
            revision: String::new(),
            granted_at: 0,
        }
    }

    fn run(source: &str, bindings: &[AppBinding], host: &FakeServer) -> Execution {
        let program = Program::compile(source).unwrap();
        let tool = program.meta().tool("run").unwrap().clone();
        execute(Call {
            program: &program,
            tool: &tool,
            input: json!({}),
            committed: Box::new(Memory::default()),
            host,
            limits: &AppLimits::default(),
            bindings,
            handler: false,
        })
    }

    #[test]
    fn a_granted_call_answers_and_records_neither_arguments_nor_result() {
        let host = FakeServer::default();
        let execution = run(
            &app(
                true,
                &format!("return await ctx.mcp.{ROLE}.call(\"{LIST}\", {{ team: \"core\" }});"),
            ),
            &[binding(&[LIST, CREATE_WRITE])],
            &host,
        );

        assert_eq!(
            execution.end.unwrap(),
            json!({ "text": ANSWER, "structured": { "team": "core" }, "is_error": false })
        );
        assert_eq!(
            serde_json::to_value(&execution.effects).unwrap(),
            json!([{ "kind": "mcp", "role": ROLE, "server": SERVER, "tool": LIST }])
        );
        let calls = host.calls.lock().unwrap();
        assert_eq!(
            (
                calls[0].server.as_str(),
                calls[0].authority.as_str(),
                calls[0].write
            ),
            (SERVER, AUTHORITY, false)
        );
    }

    #[test_case(true, &[LIST, CREATE_WRITE], CREATE, ErrorKind::ReadOnly, READ_ONLY_MCP ; "read_only_tool_calls_a_write")]
    #[test_case(false, &[LIST], CREATE, ErrorKind::Capability, UNGRANTED_TOOL ; "outside_the_grant")]
    #[test_case(false, &[LIST, UNDECLARED], UNDECLARED, ErrorKind::Capability, UNGRANTED_TOOL ; "granted_but_undeclared")]
    #[test_case(false, &[], LIST, ErrorKind::Capability, UNGRANTED_TOOL ; "nothing_granted")]
    fn a_call_outside_what_the_run_may_do_stops_it_before_it_is_sent(
        read_only: bool,
        granted: &[&str],
        tool: &str,
        kind: ErrorKind,
        wanted: &str,
    ) {
        let host = FakeServer::default();
        let execution = run(
            &app(
                read_only,
                &format!("try {{ await ctx.mcp.{ROLE}.call(\"{tool}\"); }} catch {{}}\nreturn 1;"),
            ),
            &[binding(granted)],
            &host,
        );

        let error = execution.end.unwrap_err();
        assert_eq!(error.kind, kind);
        assert!(error.message.starts_with(wanted), "{}", error.message);
        assert!(host.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn a_role_bound_to_nothing_is_refused() {
        let host = FakeServer::default();
        let error = run(
            &app(true, &format!("await ctx.mcp.{ROLE}.call(\"{LIST}\");")),
            &[],
            &host,
        )
        .end
        .unwrap_err();
        assert_eq!(
            (error.kind, error.message),
            (ErrorKind::Capability, format!("{ROLE} {UNBOUND_MCP_ROLE}"))
        );
    }

    #[test_case("[1]", ARGUMENTS_NOT_OBJECT ; "arguments_not_an_object")]
    #[test_case("{}, { timeout: 31 }", http::INVALID_TIMEOUT ; "timeout_past_the_limit")]
    fn a_call_that_does_not_hold_is_catchable(arguments: &str, wanted: &str) {
        let host = FakeServer::default();
        let execution = run(
            &app(
                true,
                &format!(
                    "try {{ await ctx.mcp.{ROLE}.call(\"{LIST}\", {arguments}); }} catch (error) {{ return [error.kind, error.message]; }}"
                ),
            ),
            &[binding(&[LIST])],
            &host,
        );
        let end = execution.end.unwrap();
        assert_eq!(end[0], json!("invalid_argument"));
        assert!(end[1].as_str().unwrap().starts_with(wanted), "{end}");
    }

    #[test]
    fn a_run_makes_only_so_many_calls() {
        let host = FakeServer::default();
        let error = run(
            &app(
                true,
                &format!(
                    "for (let call = 0; call <= {MAX_MCP_CALLS}; call++) {{ await ctx.mcp.{ROLE}.call(\"{LIST}\"); }}"
                ),
            ),
            &[binding(&[LIST])],
            &host,
        )
        .end
        .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Limit);
        assert!(error.message.starts_with(TOO_MANY_MCP_CALLS));
    }

    #[test_case(FailureKind::Refused, McpCause::GrantChanged, ErrorKind::Script ; "grant_changed")]
    #[test_case(FailureKind::Unavailable, McpCause::ToolGone, ErrorKind::Script ; "tool_gone")]
    #[test_case(FailureKind::UnknownOutcome, McpCause::StartFailed, ErrorKind::UnknownOutcome ; "unknown_outcome")]
    fn a_failed_call_records_its_cause(kind: FailureKind, cause: McpCause, ended: ErrorKind) {
        let host = FakeServer {
            fail: Some((kind, cause)),
            ..FakeServer::default()
        };
        let execution = run(
            &app(
                false,
                &format!("await ctx.mcp.{ROLE}.call(\"{CREATE}\", {{}});"),
            ),
            &[binding(&[CREATE_WRITE])],
            &host,
        );

        assert_eq!(execution.end.unwrap_err().kind, ended);
        assert_eq!(
            execution.effects,
            [Effect::Mcp {
                role: ROLE.to_owned(),
                server: SERVER.to_owned(),
                tool: CREATE.to_owned(),
                error: Some(kind),
                outcome: (kind == FailureKind::UnknownOutcome).then_some(Outcome::Unknown),
                cause: Some(cause),
            }]
        );
    }

    #[test]
    fn an_answer_past_its_limit_is_cut_and_says_so() {
        let answer = McpAnswer {
            text: "x".repeat(MAX_RESPONSE_BYTES + 1),
            structured: Some(json!({ "big": true })),
            is_error: false,
        };
        let value = answered(answer, &Redactor::default());
        assert_eq!(
            value[ANSWER_TEXT].as_str().unwrap().len(),
            MAX_RESPONSE_BYTES
        );
        assert_eq!(value.get(ANSWER_STRUCTURED), None);
        assert_eq!(value[ANSWER_TRUNCATED], json!(true));
    }
}
