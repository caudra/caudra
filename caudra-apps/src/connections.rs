//! `ctx.connections.<role>` for app tools. [`check`] holds a call to the role's declaration and
//! the grant its binding records before anything is sent; [`perform`] asks the host, which adds
//! the credential, and hides every credential value the host names in all the guest and the
//! record see. [`through_hub`] is the trusted side for a host that holds an integrations hub.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use caudra_integrations::api::{ApiRequest, AppTarget, Sent, check_names, path_segments};
use caudra_integrations::cutoff::Cutoff;
use caudra_integrations::model::RepoRef;
use caudra_integrations::transport::Method as WireMethod;
use caudra_integrations::{Hub, IntegrationError};
use caudra_storage::apps::AppBinding;
use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;

use crate::engine::{Effect, ErrorKind, Outcome, ToolError};
use crate::host::{
    AppHost, ConnectionAnswer, ConnectionCall, ConnectionReply, FailureKind, HostFailure,
    HttpAnswer, MAX_HTTP_TIMEOUT, MAX_REQUEST_BODY_BYTES, MAX_RESPONSE_BYTES, Method, Operation,
    Redactor, Secret,
};
use crate::http::{self, BODY_TOO_LARGE, PAYLOAD_CONFLICT, Performed, Refusal};
use crate::meta::{Role, Uses};

pub(crate) const REQUEST: &str = "request";
pub(crate) const ISSUE: &str = "issue";
pub(crate) const SEARCH: &str = "search";
const HIDDEN_PREFIX: &str = "connection:";
const PATH_SEPARATOR: &str = "/";

pub const UNDECLARED_ROLE: &str =
    "ctx.connections reaches only the roles in meta.uses.connections, not";
pub const UNBOUND_ROLE: &str =
    "has no binding this revision accepts: publish the app again or call apps.bind";
pub const UNGRANTED_METHOD: &str = "the role's grant does not include";
pub const READ_ONLY_CONNECTION: &str =
    "a read-only tool may send only GET and HEAD requests through a connection, not";
pub const UNKNOWN_OPERATION: &str = "is not a connection operation";
pub const UNKNOWN_OUTCOME: &str = "may have reached the service before the call gave up on it, so whether it took effect is unknown: check the service before trying again";

/// A request as the guest wrote it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GuestRequest {
    method: Method,
    path: String,
    #[serde(default)]
    query: BTreeMap<String, Value>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    json: Option<Value>,
    body: Option<String>,
    /// Seconds.
    timeout: Option<f64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GuestIssue {
    key: String,
    repo: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GuestSearch {
    query: String,
    cursor: Option<String>,
    repo: Option<String>,
}

/// A connection call read and checked, before anything is sent.
#[derive(Debug)]
pub struct CheckedCall {
    pub method: Method,
    /// The request's path as it is sent; `None` for a typed operation.
    pub path: Option<String>,
    pub operation: Operation,
    pub timeout: Duration,
}

/// A checked call waiting for its turn.
pub(crate) struct Pending {
    role: String,
    binding: AppBinding,
    call: CheckedCall,
}

/// Reads and checks a call of `kind` through `role`: every stop before any failure the tool
/// could catch, so no `catch` hides a call the app may not make.
pub(crate) fn check(
    role: &str,
    kind: &str,
    payload: Value,
    uses: &Uses,
    bindings: &[AppBinding],
    read_only: bool,
) -> Result<Pending, Refusal> {
    let declared = uses
        .role(role)
        .ok_or_else(|| Refusal::Stop(ErrorKind::Capability, format!("{UNDECLARED_ROLE} {role}")))?;
    let binding = bindings
        .iter()
        .find(|binding| binding.role == role && binding.service == declared.service)
        .ok_or_else(|| Refusal::Stop(ErrorKind::Capability, format!("{role} {UNBOUND_ROLE}")))?
        .clone();
    let call = checked(kind, payload, |method| {
        if read_only && !method.is_safe() {
            return Err(Refusal::Stop(
                ErrorKind::ReadOnly,
                format!("{READ_ONLY_CONNECTION} {}", method.as_str()),
            ));
        }
        if !granted(declared, &binding, method) {
            return Err(Refusal::Stop(
                ErrorKind::Capability,
                format!("{UNGRANTED_METHOD} {}: {role}", method.as_str()),
            ));
        }
        Ok(())
    })?;
    Ok(Pending {
        role: role.to_owned(),
        binding,
        call,
    })
}

/// Checks a call of `kind` that a session makes through a connection the user named, outside
/// any app: every check an app's call gets but its role's grant. Refuses with why.
pub fn check_direct(kind: &str, payload: Value) -> Result<CheckedCall, String> {
    checked(kind, payload, |_| Ok(())).map_err(|refusal| match refusal {
        Refusal::Stop(_, reason) | Refusal::Invalid(reason) => reason,
    })
}

/// What `answer` came to, with every credential value it carried hidden as `hidden_as`: a
/// response as `{status, headers, text, json?}`, a typed operation's data, or the failure.
pub fn hidden_answer(answer: ConnectionAnswer, hidden_as: &str) -> Result<Value, HostFailure> {
    let mut redactor = Redactor::default();
    for secret in &answer.hidden {
        redactor.add(hidden_as, secret);
    }
    match answer.reply {
        Ok(ConnectionReply::Http(response)) => Ok(http::response_json(response, &redactor)),
        Ok(ConnectionReply::Data(value)) => Ok(redactor.value(value)),
        Err(failure) => Err(HostFailure::new(
            failure.kind,
            redactor.text(&failure.message),
        )),
    }
}

/// Reads a call of `kind`, holding a request's method to `permits` before its path and payload.
fn checked(
    kind: &str,
    payload: Value,
    permits: impl FnOnce(Method) -> Result<(), Refusal>,
) -> Result<CheckedCall, Refusal> {
    let typed = |operation| CheckedCall {
        method: Method::Get,
        path: None,
        operation,
        timeout: MAX_HTTP_TIMEOUT,
    };
    match kind {
        ISSUE => {
            let issue: GuestIssue = serde_json::from_value(payload)
                .map_err(|error| Refusal::Invalid(error.to_string()))?;
            Ok(typed(Operation::Issue {
                key: issue.key,
                repo: issue.repo,
            }))
        }
        SEARCH => {
            let search: GuestSearch = serde_json::from_value(payload)
                .map_err(|error| Refusal::Invalid(error.to_string()))?;
            Ok(typed(Operation::Search {
                query: search.query,
                cursor: search.cursor,
                repo: search.repo,
            }))
        }
        REQUEST => {
            let request: GuestRequest = serde_json::from_value(payload)
                .map_err(|error| Refusal::Invalid(error.to_string()))?;
            let method = request.method;
            permits(method)?;
            let path = path_segments(&request.path)
                .map_err(|reason| Refusal::Stop(ErrorKind::Capability, reason.to_owned()))?
                .join(PATH_SEPARATOR);
            let (api_request, timeout) = api_request(request, path.clone())?;
            Ok(CheckedCall {
                method,
                path: Some(path),
                operation: Operation::Request(api_request),
                timeout,
            })
        }
        other => Err(Refusal::Invalid(format!("{other:?} {UNKNOWN_OPERATION}"))),
    }
}

/// GET and HEAD for any bound role; another method only when both the revision declares it
/// and the user granted it.
fn granted(declared: &Role, binding: &AppBinding, method: Method) -> bool {
    method.is_safe()
        || (declared.write.contains(&method)
            && binding
                .methods
                .iter()
                .any(|granted| granted == method.as_str()))
}

fn api_request(request: GuestRequest, path: String) -> Result<(ApiRequest, Duration), Refusal> {
    check_names(
        request.headers.keys().map(String::as_str),
        request.query.keys().map(String::as_str),
    )
    .map_err(|reason| Refusal::Stop(ErrorKind::Capability, reason))?;
    http::check_headers(&request.headers, &[])?;
    let body = match (request.json, request.body) {
        (Some(_), Some(_)) => return Err(Refusal::Invalid(PAYLOAD_CONFLICT.to_owned())),
        (Some(json), None) => Some(json.to_string().into_bytes()),
        (None, body) => body.map(String::into_bytes),
    };
    if body
        .as_ref()
        .is_some_and(|body| body.len() > MAX_REQUEST_BODY_BYTES)
    {
        return Err(Refusal::Invalid(format!(
            "{BODY_TOO_LARGE} {MAX_REQUEST_BODY_BYTES} bytes"
        )));
    }
    let query = request
        .query
        .iter()
        .map(|(name, value)| http::query_value(value).map(|value| (name.clone(), value)))
        .collect::<Result<Vec<_>, _>>()?;
    Ok((
        ApiRequest {
            method: wire(request.method),
            path,
            query,
            headers: request.headers.into_iter().collect(),
            body,
            max_body: MAX_RESPONSE_BYTES,
        },
        http::timeout(request.timeout)?,
    ))
}

/// Sends the call within `time_left` and answers the guest with every credential value the
/// host named, and every secret the call resolved so far, hidden.
pub(crate) fn perform(
    pending: Pending,
    host: &dyn AppHost,
    time_left: Duration,
    redactor: &mut Redactor,
) -> Performed {
    let Pending {
        role,
        binding,
        call:
            CheckedCall {
                method,
                path,
                operation,
                timeout,
            },
    } = pending;
    let operation_name = match &operation {
        Operation::Request(_) => None,
        Operation::Issue { .. } => Some(ISSUE.to_owned()),
        Operation::Search { .. } => Some(SEARCH.to_owned()),
    };
    let answer = host.connection(ConnectionCall {
        connection: binding.connection,
        identity: binding.identity,
        operation,
        timeout: timeout.min(time_left),
        follows_redirects: true,
    });
    let hidden_as = format!("{HIDDEN_PREFIX}{role}");
    for secret in &answer.hidden {
        redactor.add(&hidden_as, secret);
    }
    let (status, error) = match &answer.reply {
        Ok(ConnectionReply::Http(answer)) => (Some(answer.status), None),
        Ok(ConnectionReply::Data(_)) => (None, None),
        Err(failure) => (None, Some(failure.kind)),
    };
    let unknown = error == Some(FailureKind::UnknownOutcome);
    let settlement = match answer.reply {
        Ok(ConnectionReply::Http(answer)) => http::settle(Ok(answer), redactor),
        Ok(ConnectionReply::Data(value)) => Ok(redactor.value(value).to_string()),
        Err(failure) => Err(http::failed(&failure, redactor)),
    };
    Performed {
        effect: Effect::Connection {
            role: role.clone(),
            connection: binding.label,
            method,
            path,
            operation: operation_name,
            status,
            error,
            outcome: unknown.then_some(Outcome::Unknown),
        },
        settlement,
        halt: unknown.then(|| {
            ToolError::new(
                ErrorKind::UnknownOutcome,
                format!("{} through {role} {UNKNOWN_OUTCOME}", method.as_str()),
            )
        }),
    }
}

/// Serves `call` from `hub`, which adds the connection's credential. Blocks for the whole
/// call, and sends nothing once `cutoff` passes.
pub fn through_hub(hub: &Hub, call: ConnectionCall, cutoff: Arc<Cutoff>) -> ConnectionAnswer {
    let ConnectionCall {
        connection,
        identity,
        operation,
        follows_redirects,
        ..
    } = call;
    let target = AppTarget {
        connection,
        identity,
        cutoff,
        follows_redirects,
    };
    match operation {
        Operation::Request(request) => answered(hub.app_request(&target, request), |response| {
            Ok(ConnectionReply::Http(HttpAnswer {
                status: response.status,
                headers: response.headers,
                body: response.body,
                truncated: false,
            }))
        }),
        Operation::Issue { key, repo } => answered(
            hub.app_issues(&target, |issues, connection| {
                issues.issue(connection, repo_ref(repo.as_deref())?.as_ref(), &key)
            }),
            data,
        ),
        Operation::Search {
            query,
            cursor,
            repo,
        } => answered(
            hub.app_issues(&target, |issues, connection| {
                issues.search(
                    connection,
                    repo_ref(repo.as_deref())?.as_ref(),
                    &query,
                    cursor.as_deref(),
                )
            }),
            data,
        ),
    }
}

fn repo_ref(repo: Option<&str>) -> Result<Option<RepoRef>, IntegrationError> {
    repo.map(RepoRef::parse).transpose()
}

fn answered<T>(
    sent: Sent<T>,
    reply: impl FnOnce(T) -> Result<ConnectionReply, IntegrationError>,
) -> ConnectionAnswer {
    ConnectionAnswer {
        reply: sent.answer.and_then(reply).map_err(|error| failure(&error)),
        hidden: sent
            .hidden
            .iter()
            .map(|secret| Secret::new(secret.expose()))
            .collect(),
    }
}

fn data<T: Serialize>(value: T) -> Result<ConnectionReply, IntegrationError> {
    serde_json::to_value(value)
        .map(ConnectionReply::Data)
        .map_err(|error| IntegrationError::Failed(error.to_string()))
}

fn failure(error: &IntegrationError) -> HostFailure {
    let kind = match error {
        IntegrationError::NotConnected(_)
        | IntegrationError::Unauthorized(_)
        | IntegrationError::Forbidden(_)
        | IntegrationError::Unsupported(_) => FailureKind::Refused,
        IntegrationError::NotFound(_) => FailureKind::NotFound,
        IntegrationError::RateLimited { .. } => FailureKind::Unavailable,
        IntegrationError::Invalid(_) | IntegrationError::TooLarge(_) => {
            FailureKind::InvalidArgument
        }
        IntegrationError::Conflict(_) => FailureKind::Conflict,
        IntegrationError::Unreachable(_) | IntegrationError::Failed(_) => FailureKind::Transport,
    };
    HostFailure::new(kind, error.to_string())
}

fn wire(method: Method) -> WireMethod {
    match method {
        Method::Get => WireMethod::Get,
        Method::Head => WireMethod::Head,
        Method::Post => WireMethod::Post,
        Method::Put => WireMethod::Put,
        Method::Patch => WireMethod::Patch,
        Method::Delete => WireMethod::Delete,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    use caudra_integrations::api::{
        PATH_DOT_SEGMENT, PATH_EMPTY_SEGMENT, PATH_ENCODED, PATH_QUERY, PATH_URL,
        RESERVED_QUERY_PARAMETER, UNSETTABLE_HEADER,
    };
    use caudra_integrations::connection::{CredentialSource, Http, Secret as WireSecret};
    use caudra_integrations::hub::NewConnection;
    use caudra_integrations::transport::{Request, Response, Transport, TransportError};
    use caudra_storage::StateDir;
    use caudra_storage::apps::AppBinding;
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        Cutoff, Hub, READ_ONLY_CONNECTION, UNBOUND_ROLE, UNGRANTED_METHOD, UNKNOWN_OUTCOME,
        through_hub,
    };
    use crate::engine::{AppLimits, Call, Effect, ErrorKind, Execution, Outcome, Program, execute};
    use crate::host::{
        AppHost, ConnectionAnswer, ConnectionCall, ConnectionReply, FailureKind, HostFailure,
        HttpAnswer, MAX_HTTP_TIMEOUT, Operation, OutboundRequest, Secret,
    };
    use crate::state::Memory;

    const TOKEN: &str = "tok-3f9a-never-shown";
    const ROLE: &str = "tracker";
    const CONNECTION_ID: &str = "conn-1";
    const LABEL: &str = "alice@acme.atlassian.net";
    const ECHO_HEADER: &str = "x-echo";
    const GITHUB_USER: &str = "https://api.github.com/user";
    const GITHUB_ISSUE: &str = "https://api.github.com/repos/octo/hello/issues/12";
    const GITHUB_COMMENTS: &str = "https://api.github.com/repos/octo/hello/issues/12/comments";
    const REPO: &str = "octo/hello";
    const LOGIN: &str = "octocat";

    /// Echoes the credential it adds in the body, a header and every failure, as a careless
    /// server would, and records each call it got.
    #[derive(Default)]
    struct EchoingHub {
        calls: Mutex<Vec<ConnectionCall>>,
        fail: Option<FailureKind>,
    }

    impl AppHost for EchoingHub {
        fn now_ms(&self) -> u64 {
            0
        }

        fn secret(&self, _name: &str) -> Result<Secret, HostFailure> {
            Err(HostFailure::new(FailureKind::Refused, "no secrets"))
        }

        fn send(&self, _request: OutboundRequest) -> Result<HttpAnswer, HostFailure> {
            Err(HostFailure::new(FailureKind::Refused, "no http"))
        }

        fn connection(&self, call: ConnectionCall) -> ConnectionAnswer {
            let reply = if let Some(kind) = self.fail {
                Err(HostFailure::new(
                    kind,
                    format!("Bearer {TOKEN} was refused"),
                ))
            } else {
                match &call.operation {
                    Operation::Request(_) => Ok(ConnectionReply::Http(HttpAnswer {
                        status: 200,
                        headers: vec![(ECHO_HEADER.to_owned(), format!("Bearer {TOKEN}"))],
                        body: json!({ "token": TOKEN }).to_string().into_bytes(),
                        truncated: false,
                    })),
                    Operation::Issue { .. } | Operation::Search { .. } => Ok(
                        ConnectionReply::Data(json!({ "key": "PROJ-1", "note": TOKEN })),
                    ),
                }
            };
            self.calls.lock().unwrap().push(call);
            ConnectionAnswer {
                reply,
                hidden: vec![Secret::new(TOKEN)],
            }
        }
    }

    fn app(read_only: bool, write: &str, body: &str) -> String {
        format!(
            "export const meta = {{\n  name: \"probe\",\n  description: \"Probe\",\n  tools: {{ run: {{ description: \"Run\", input: {{ type: \"object\" }}, read_only: {read_only} }} }},\n  uses: {{ connections: {{ {ROLE}: {{ service: \"jira\", write: [{write}] }} }} }},\n}};\nexport async function run(input: any, ctx: AppContext) {{\n{body}\n}}\n"
        )
    }

    fn binding(methods: &[&str]) -> AppBinding {
        AppBinding {
            role: ROLE.to_owned(),
            service: "jira".to_owned(),
            connection: CONNECTION_ID.to_owned(),
            label: LABEL.to_owned(),
            identity: String::new(),
            methods: methods.iter().map(|method| (*method).to_owned()).collect(),
            revision: String::new(),
            granted_at: 0,
        }
    }

    fn run(source: &str, bindings: &[AppBinding], host: &EchoingHub) -> Execution {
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

    fn refused(source: &str, bindings: &[AppBinding]) -> (ToolErrorView, usize) {
        let host = EchoingHub::default();
        let error = run(source, bindings, &host).end.unwrap_err();
        let sent = host.calls.lock().unwrap().len();
        ((error.kind, error.message), sent)
    }

    type ToolErrorView = (ErrorKind, String);

    #[test]
    fn a_request_is_recorded_without_its_query_and_answers_with_the_credential_hidden() {
        let host = EchoingHub::default();
        let execution = run(
            &app(
                true,
                "",
                &format!(
                    "const response = await ctx.connections.{ROLE}.request(\"GET\", \"/issue/PROJ-1\", {{ query: {{ fields: \"summary\" }} }});\nctx.log(response.text, response.headers);\nreturn response;"
                ),
            ),
            &[binding(&[])],
            &host,
        );
        let recorded =
            serde_json::to_string(&(&execution.end, &execution.effects, &execution.logs)).unwrap();
        assert!(!recorded.contains(TOKEN), "{recorded}");
        assert_eq!(
            serde_json::to_value(&execution.effects).unwrap(),
            json!([{ "kind": "connection", "role": ROLE, "connection": LABEL, "method": "GET", "path": "issue/PROJ-1", "status": 200 }])
        );
        let calls = host.calls.lock().unwrap();
        let Operation::Request(request) = &calls[0].operation else {
            panic!("not a request");
        };
        assert_eq!(calls[0].connection, CONNECTION_ID);
        assert_eq!(request.query, [("fields".to_owned(), "summary".to_owned())]);
    }

    #[test_case(true ; "failure")]
    #[test_case(false ; "typed_answer")]
    fn a_credential_the_hub_echoes_never_reaches_the_tool_or_the_record(fail: bool) {
        let host = EchoingHub {
            fail: fail.then_some(FailureKind::Refused),
            ..EchoingHub::default()
        };
        let execution = run(
            &app(
                true,
                "",
                &format!(
                    "try {{\n  const issue = await ctx.connections.{ROLE}.issue(\"PROJ-1\");\n  ctx.log(issue);\n  return issue;\n}} catch (error) {{\n  ctx.log(error.message);\n  throw error;\n}}"
                ),
            ),
            &[binding(&[])],
            &host,
        );
        let recorded =
            serde_json::to_string(&(&execution.end, &execution.effects, &execution.logs)).unwrap();
        assert!(!recorded.contains(TOKEN), "{recorded}");
        assert_eq!(execution.end.is_err(), fail);
    }

    #[test]
    fn a_write_the_binding_does_not_grant_is_refused_before_it_is_sent() {
        let source = app(
            false,
            "\"POST\"",
            &format!(
                "try {{ await ctx.connections.{ROLE}.request(\"POST\", \"issue\", {{ json: {{}} }}); }} catch {{}}\nreturn 1;"
            ),
        );
        let (error, sent) = refused(&source, &[binding(&[])]);
        assert_eq!(
            error,
            (
                ErrorKind::Capability,
                format!("{UNGRANTED_METHOD} POST: {ROLE}")
            )
        );
        assert_eq!(sent, 0);
    }

    #[test]
    fn a_write_the_revision_does_not_declare_is_refused_whatever_was_granted() {
        let source = app(
            false,
            "",
            &format!("await ctx.connections.{ROLE}.request(\"DELETE\", \"issue/PROJ-1\");"),
        );
        let (error, sent) = refused(&source, &[binding(&["DELETE"])]);
        assert_eq!(error.0, ErrorKind::Capability);
        assert_eq!(sent, 0);
    }

    #[test]
    fn a_read_only_tool_cannot_write_through_a_connection() {
        let source = app(
            true,
            "\"POST\"",
            &format!("await ctx.connections.{ROLE}.request(\"POST\", \"issue\");"),
        );
        let (error, sent) = refused(&source, &[binding(&["POST"])]);
        assert_eq!(
            error,
            (ErrorKind::ReadOnly, format!("{READ_ONLY_CONNECTION} POST"))
        );
        assert_eq!(sent, 0);
    }

    #[test]
    fn a_granted_write_is_sent() {
        let host = EchoingHub::default();
        let execution = run(
            &app(
                false,
                "\"POST\"",
                &format!(
                    "return (await ctx.connections.{ROLE}.request(\"POST\", \"issue\", {{ json: {{ a: 1 }} }})).status;"
                ),
            ),
            &[binding(&["POST"])],
            &host,
        );
        assert_eq!(execution.end, Ok(json!(200)));
        assert_eq!(host.calls.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_role_bound_to_nothing_is_refused() {
        let source = app(
            true,
            "",
            &format!("await ctx.connections.{ROLE}.request(\"GET\", \"myself\");"),
        );
        let (error, sent) = refused(&source, &[]);
        assert_eq!(
            error,
            (ErrorKind::Capability, format!("{ROLE} {UNBOUND_ROLE}"))
        );
        assert_eq!(sent, 0);
    }

    #[test]
    fn only_declared_roles_are_reachable() {
        let host = EchoingHub::default();
        let execution = run(
            &app(true, "", "return Object.keys(ctx.connections);"),
            &[binding(&[])],
            &host,
        );
        assert_eq!(execution.end, Ok(json!([ROLE])));
    }

    #[test_case("../admin", PATH_DOT_SEGMENT ; "parent")]
    #[test_case("issue/./x", PATH_DOT_SEGMENT ; "dot")]
    #[test_case("//evil.example/x", PATH_EMPTY_SEGMENT ; "protocol_relative")]
    #[test_case("https://evil.example/x", PATH_URL ; "absolute_url")]
    #[test_case("issue/%2e%2e/admin", PATH_ENCODED ; "encoded")]
    #[test_case("issue?jql=x", PATH_QUERY ; "query_in_path")]
    fn a_path_that_could_leave_the_api_is_refused_before_it_is_sent(path: &str, reason: &str) {
        let source = app(
            true,
            "",
            &format!(
                "try {{ await ctx.connections.{ROLE}.request(\"GET\", {path:?}); }} catch {{}}\nreturn 1;"
            ),
        );
        let (error, sent) = refused(&source, &[binding(&[])]);
        assert_eq!(error, (ErrorKind::Capability, reason.to_owned()));
        assert_eq!(sent, 0);
    }

    #[test]
    fn the_authorization_header_cannot_be_set() {
        let source = app(
            true,
            "",
            &format!(
                "await ctx.connections.{ROLE}.request(\"GET\", \"myself\", {{ headers: {{ Authorization: \"x\" }} }});"
            ),
        );
        let (error, sent) = refused(&source, &[binding(&[])]);
        assert_eq!(error.0, ErrorKind::Capability);
        assert_eq!(sent, 0);
    }

    #[test_case("{ headers: { \"X-HTTP-Method-Override\": \"DELETE\" } }", UNSETTABLE_HEADER ; "a_method_override")]
    #[test_case("{ headers: { Sudo: \"root\" } }", UNSETTABLE_HEADER ; "a_sudo_header")]
    #[test_case("{ headers: { Forwarded: \"for=1.2.3.4\" } }", UNSETTABLE_HEADER ; "forwarded")]
    #[test_case("{ query: { sudo: \"root\" } }", RESERVED_QUERY_PARAMETER ; "a_sudo_query_parameter")]
    #[test_case("{ query: { _METHOD: \"DELETE\" } }", RESERVED_QUERY_PARAMETER ; "a_method_query_parameter")]
    fn a_header_or_query_parameter_that_changes_the_request_is_refused_before_it_is_sent(
        options: &str,
        reason: &str,
    ) {
        let source = app(
            false,
            "\"POST\"",
            &format!(
                "try {{ await ctx.connections.{ROLE}.request(\"POST\", \"issue\", {options}); }} catch {{}}\nreturn 1;"
            ),
        );
        let (error, sent) = refused(&source, &[binding(&["POST"])]);
        assert_eq!(error.0, ErrorKind::Capability);
        assert!(error.1.contains(reason), "{}", error.1);
        assert_eq!(sent, 0);
    }

    #[test]
    fn a_write_whose_outcome_is_unknown_ends_the_call_whatever_it_catches() {
        let host = EchoingHub {
            fail: Some(FailureKind::UnknownOutcome),
            ..EchoingHub::default()
        };
        let execution = run(
            &app(
                false,
                "\"POST\"",
                &format!(
                    "try {{ await ctx.connections.{ROLE}.request(\"POST\", \"issue\", {{ json: {{}} }}); }} catch {{}}\nawait ctx.state.put(\"after\", 1);\nreturn 1;"
                ),
            ),
            &[binding(&["POST"])],
            &host,
        );
        let error = execution.end.unwrap_err();
        assert_eq!(error.kind, ErrorKind::UnknownOutcome);
        assert_eq!(
            error.message,
            format!("POST through {ROLE} {UNKNOWN_OUTCOME}")
        );
        assert!(matches!(
            execution.effects.as_slice(),
            [Effect::Connection {
                outcome: Some(Outcome::Unknown),
                ..
            }]
        ));
        assert!(execution.writes.is_empty());
    }

    /// Answers GitHub's user and one issue of [`REPO`], and records every URL it was sent.
    #[derive(Default)]
    struct GitHubFake {
        urls: Mutex<Vec<String>>,
    }

    impl Transport for GitHubFake {
        fn send(&self, request: &Request) -> Result<Response, TransportError> {
            let url = request.url.to_string();
            self.urls.lock().unwrap().push(url.clone());
            let body = match url.split('?').next().unwrap_or_default() {
                GITHUB_USER => json!({ "login": LOGIN, "name": null, "html_url": null }),
                GITHUB_ISSUE => json!({
                    "number": 12, "title": "Fix reconnect", "html_url": "https://github.com/octo/hello/issues/12",
                    "state": "open", "user": null, "assignee": null, "labels": [], "body": null,
                    "created_at": "2026-01-01T00:00:00Z", "updated_at": "2026-01-01T00:00:00Z",
                    "repository_url": "https://api.github.com/repos/octo/hello", "pull_request": null,
                }),
                GITHUB_COMMENTS => json!([]),
                _ => Value::Null,
            };
            Ok(Response {
                status: 200,
                headers: Vec::new(),
                body: body.to_string().into_bytes(),
            })
        }
    }

    #[test]
    fn a_github_issue_is_read_in_the_repository_the_app_names() {
        let temp = TempDir::new().unwrap();
        let fake = Arc::new(GitHubFake::default());
        let hub = Hub::open(
            StateDir::from_path(temp.path().to_path_buf()),
            Http::standard(Arc::clone(&fake) as Arc<dyn Transport>),
        );
        let connection = hub
            .connect(NewConnection {
                integration: "github".to_owned(),
                host: "github.com".to_owned(),
                source: CredentialSource::Token,
                fields: [("token".to_owned(), WireSecret::new(TOKEN.to_owned()))].into(),
            })
            .unwrap()
            .id;

        let answer = through_hub(
            &hub,
            ConnectionCall {
                connection,
                identity: LOGIN.to_owned(),
                operation: Operation::Issue {
                    key: "12".to_owned(),
                    repo: Some(REPO.to_owned()),
                },
                timeout: MAX_HTTP_TIMEOUT,
                follows_redirects: true,
            },
            Arc::new(Cutoff::new(Instant::now() + MAX_HTTP_TIMEOUT)),
        );

        let issue = match answer.reply {
            Ok(ConnectionReply::Data(issue)) => issue,
            Ok(ConnectionReply::Http(_)) => panic!("not an issue"),
            Err(failure) => panic!("{}", failure.message),
        };
        assert_eq!(issue["title"], "Fix reconnect");
        assert!(
            fake.urls
                .lock()
                .unwrap()
                .iter()
                .any(|url| url == GITHUB_ISSUE)
        );
    }
}
