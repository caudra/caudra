//! What an embedder provides to run an app's tools: the clock, secret values, HTTP and the
//! user's connections. The engine checks every request against the app's `meta.uses` and
//! its grants before asking the host, injects secrets into headers itself, and hides every secret
//! and credential value in all the tool sees, so the guest, its result, its logs, its effects and
//! the run ledger never hold one.

use std::cmp::Reverse;
use std::fmt;
use std::time::Duration;

use caudra_integrations::api::ApiRequest;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use url::Url;
pub use workcell_js_runtime::StopHandle;

use crate::decisions::DecisionCall;
use crate::embeddings::EmbeddingCall;
use crate::endpoints::EndpointFailure;
use crate::mcp::{McpAnswer, McpCall, McpFailure};
use crate::models::ModelCall;

/// The longest a request may take, and the default.
pub const MAX_HTTP_TIMEOUT: Duration = Duration::from_secs(30);
/// The host reads at most this many body bytes; past them the body is cut.
pub const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
pub const MAX_REQUEST_BODY_BYTES: usize = 1024 * 1024;
const REDACTED_OPEN: &str = "[secret:";
const REDACTED_CLOSE: &str = "]";

/// Serves the tool calls of apps. Calls arrive one at a time on the thread running the call.
pub trait AppHost: Send + Sync {
    /// Unix milliseconds.
    fn now_ms(&self) -> u64;

    /// The value of the secret `name`, which the app declared in `meta.uses.secrets`.
    fn secret(&self, name: &str) -> Result<Secret, HostFailure>;

    /// Sends `request` once, without retries, within its timeout. The host applies its own
    /// network policy, such as refusing private addresses, as [`FailureKind::Refused`].
    fn send(&self, request: OutboundRequest) -> Result<HttpAnswer, HostFailure>;

    /// Sends `call` through one of the user's connections, the credential added on the host's
    /// side, and names every credential value it carried so the engine hides them. Nothing is
    /// sent once the call's timeout passes or the call is cancelled. A method other than GET and
    /// HEAD that may have gone out before either fails as [`FailureKind::UnknownOutcome`].
    fn connection(&self, _call: ConnectionCall) -> ConnectionAnswer {
        ConnectionAnswer::failed(HostFailure::new(FailureKind::Unavailable, NO_CONNECTIONS))
    }

    /// Opens a session that works on `request`, and answers its id without waiting for it.
    /// Only `caudra serve` opens one, for a trigger's handler. Nothing is asked of the host
    /// once the request's timeout passes or the call is cancelled; one that gave up after the
    /// session may have opened fails as [`FailureKind::UnknownOutcome`].
    fn commission(&self, _request: CommissionRequest) -> Result<String, CommissionFailure> {
        Err(HostFailure::new(FailureKind::Unavailable, NO_SESSIONS).into())
    }

    /// Delivers `request.text` into the session `request.target` names, as mail from the app that
    /// the session's inbound policy holds or admits, and answers how the hub took it, such as
    /// `queued` or `held`. Only `caudra serve` delivers one, for a trigger's handler. One that
    /// gave up after the mail may have gone out fails as [`FailureKind::UnknownOutcome`].
    fn message(&self, _request: MessageRequest) -> Result<String, HostFailure> {
        Err(HostFailure::new(FailureKind::Unavailable, NO_MESSAGES))
    }

    /// Hands `request` to the server's pushes for the user's devices and answers `queued`, or
    /// `off` when the server pushes nothing. Only `caudra serve` pushes one, for a trigger's
    /// handler.
    fn notify(&self, _request: NotifyRequest) -> Result<String, HostFailure> {
        Err(HostFailure::new(FailureKind::Unavailable, NO_NOTIFICATIONS))
    }

    /// Asks the user's decision engine `call`, whose arguments the host reads, within its
    /// timeout, and answers what the engine judged in the `code` tool's `decisions` shape.
    fn decide(&self, _call: DecisionCall) -> Result<Value, EndpointFailure> {
        Err(HostFailure::new(FailureKind::Unavailable, NO_DECISIONS).into())
    }
    /// Asks the user's embedding endpoint `call`, whose arguments the host reads, within its
    /// timeout, and answers in the `code` tool's `embeddings` shape.
    fn embed(&self, _call: EmbeddingCall) -> Result<Value, EndpointFailure> {
        Err(HostFailure::new(FailureKind::Unavailable, NO_EMBEDDINGS).into())
    }

    /// Asks `call.model` of the user's accounts within `call.timeout`, and answers what the `code`
    /// tool's `models.structured` does.
    fn structured(&self, _call: ModelCall) -> Result<Value, HostFailure> {
        Err(HostFailure::new(FailureKind::Unavailable, NO_MODELS))
    }

    /// Calls `call.tool` on the user's MCP server `call.server` within `call.timeout`, once the
    /// server's definition still has the digest `call.authority` and still lists the tool as
    /// the grant allows. A write that may have reached the server before the call gave up fails
    /// as [`FailureKind::UnknownOutcome`].
    fn mcp(&self, _call: McpCall) -> Result<McpAnswer, McpFailure> {
        Err(HostFailure::new(FailureKind::Unavailable, NO_MCP).into())
    }

    /// Receives the running call's stop handle; stopping it ends the call as cancelled.
    fn watch(&self, _stop: StopHandle) {}
}

/// A session a trigger's handler asks for: its first message, the directory it works in, and
/// the model when not the default. The prompt is the app's text and goes in as the user's
/// message only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommissionRequest {
    /// The user's instructions to the session.
    pub prompt: String,
    /// Text from outside the app, which the session gets after the prompt marked as data.
    pub attach: Vec<String>,
    /// Absolute, and under one of `roots` as written.
    pub cwd: String,
    pub model: Option<String>,
    /// The directories `meta.uses.sessions.cwd` approved. The host holds `cwd` to them again
    /// once it resolved its links.
    pub roots: Vec<String>,
    /// What the call's wall time has left.
    pub timeout: Duration,
}

/// A message a trigger's handler sends into a session the app's header names. The text is the
/// app's, which the session reads as mail from outside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageRequest {
    /// A messaging name with its `@`, which `meta.uses.sessions.message` names.
    pub target: String,
    /// The id of the session a publish or `apps.bind` bound `target` to, the only session the
    /// host may deliver to.
    pub session: String,
    pub text: String,
    /// What the call's wall time has left.
    pub timeout: Duration,
}

/// A notification a trigger's handler pushes to the user's devices. The text is the app's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotifyRequest {
    /// One line the device shows after the app's name.
    pub title: Option<String>,
    pub text: String,
}

/// A commission that opened no session the handler may use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommissionFailure {
    pub failure: HostFailure,
    /// The session the host opened before it failed, when it knows one.
    pub session: Option<String>,
}

impl From<HostFailure> for CommissionFailure {
    fn from(failure: HostFailure) -> Self {
        Self {
            failure,
            session: None,
        }
    }
}

/// What a host that opens no sessions answers a commission.
pub const NO_SESSIONS: &str = "only caudra serve opens sessions, for trigger handlers";

/// What a host that delivers no messages answers a message.
pub const NO_MESSAGES: &str = "only caudra serve delivers messages, for trigger handlers";

/// What a host that pushes no notifications answers one.
pub const NO_NOTIFICATIONS: &str = "only caudra serve pushes notifications, for trigger handlers";

/// A checked call through the connection a role is bound to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionCall {
    /// The connection's id.
    pub connection: String,
    /// The user the binding expects the connection to sign in as.
    pub identity: String,
    pub operation: Operation,
    /// The tool's timeout, cut to what the call's wall time has left.
    pub timeout: Duration,
    /// Whether the answer may come from where the service redirects to, which may be another
    /// repository than the one the call names.
    pub follows_redirects: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Operation {
    /// A request on the service's REST API, its path already checked.
    Request(ApiRequest),
    /// One issue of an issue tracker, in `repo` on a service whose issues live in repositories.
    Issue { key: String, repo: Option<String> },
    /// A page of an issue tracker's search, in `repo` on a service whose issues live in
    /// repositories.
    Search {
        query: String,
        cursor: Option<String>,
        repo: Option<String>,
    },
}

/// What a connection call came to, with every credential value it carried.
pub struct ConnectionAnswer {
    pub reply: Result<ConnectionReply, HostFailure>,
    pub hidden: Vec<Secret>,
}

pub enum ConnectionReply {
    Http(HttpAnswer),
    /// What a typed operation answered.
    Data(Value),
}

impl ConnectionAnswer {
    pub fn failed(failure: HostFailure) -> Self {
        Self {
            reply: Err(failure),
            hidden: Vec::new(),
        }
    }
}

/// A secret value. It never prints and never serializes.
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Secret(..)")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Method {
    Get,
    Head,
    Post,
    Put,
    Patch,
    Delete,
}

impl Method {
    /// GET and HEAD, the methods a read-only tool may send.
    pub const fn is_safe(self) -> bool {
        matches!(self, Self::Get | Self::Head)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Head => "HEAD",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Patch => "PATCH",
            Self::Delete => "DELETE",
        }
    }
}

/// A checked request with its secrets in place. Nothing may log or store it.
pub struct OutboundRequest {
    pub method: Method,
    /// With the tool's query appended.
    pub url: Url,
    /// In sending order, secret values included.
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    /// The tool's timeout, cut to what the call's wall time has left.
    pub timeout: Duration,
    /// Past this many body bytes, the host cuts the body and sets [`HttpAnswer::truncated`].
    pub max_response_bytes: usize,
}

/// What the server answered, whatever the status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpAnswer {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub truncated: bool,
}

/// A host call that failed. The tool may catch it as an error with this kind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, thiserror::Error)]
#[error("{message}")]
pub struct HostFailure {
    pub kind: FailureKind,
    pub message: String,
}

impl HostFailure {
    pub fn new(kind: FailureKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

/// The kinds of error a tool may catch, as its `error.kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    InvalidArgument,
    /// A state write's expectation does not hold.
    Conflict,
    Timeout,
    /// Connecting, sending or reading failed.
    Transport,
    /// Policy refused the request, or a secret is unset.
    Refused,
    Unavailable,
    /// The service has no such thing, such as an issue key.
    NotFound,
    /// A write may have reached the service before its timeout or cancellation, so whether it
    /// took effect is unknown. It ends the call and is never retried.
    UnknownOutcome,
}

/// What a draft's host answers for any secret: a trial runs code no one approved to send one.
pub const TRIAL_SECRET: &str =
    "secrets are not available to apps.try; test with fixtures in tests/*.json or publish the app";

/// What a host without a decision engine answers a decision call.
pub const NO_DECISIONS: &str = "decisions are unavailable in this process";
/// What a host without an embedding endpoint answers an embedding call.
pub const NO_EMBEDDINGS: &str = "embeddings are unavailable in this process";
/// What a draft's host answers for any embedding call, for the reason decisions have.
pub const TRIAL_EMBEDDINGS: &str = "embeddings are not available to apps.try; test with scripted embeddings in tests/*.json or publish the app";
/// What a draft's host answers for any decision call: a trial spends nothing on the user's engine.
pub const TRIAL_DECISIONS: &str = "decisions are not available to apps.try; test with scripted decisions in tests/*.json or publish the app";

/// What a host without the user's accounts answers a model call.
pub const NO_MODELS: &str = "models are unavailable in this process";
/// What a draft's host answers for any model call: a trial spends nothing on the user's accounts.
pub const TRIAL_MODELS: &str = "models are not available to apps.try; test with scripted models in tests/*.json or publish the app";

/// What a host without MCP servers answers an MCP call.
pub const NO_MCP: &str = "MCP servers are unavailable in this process";
/// What a draft's host answers for any MCP call: no one granted unpublished code a server.
pub const TRIAL_MCP: &str = "MCP servers are not available to apps.try; test with scripted mcp answers in tests/*.json or publish the app";

/// What a host without connections answers a connection call.
pub const NO_CONNECTIONS: &str = "connections are unavailable in this process";
/// What a draft's host answers for any connection call: no one granted unpublished code one.
pub const TRIAL_CONNECTION: &str = "connections are not available to apps.try; test with fixtures in tests/*.json or publish the app";

/// The host of a draft's trial: the clock and HTTP of the host it wraps, and no secrets or
/// connections.
pub(crate) struct WithoutSecrets<'a>(pub(crate) &'a dyn AppHost);

impl AppHost for WithoutSecrets<'_> {
    fn now_ms(&self) -> u64 {
        self.0.now_ms()
    }

    fn secret(&self, _name: &str) -> Result<Secret, HostFailure> {
        Err(HostFailure::new(FailureKind::Refused, TRIAL_SECRET))
    }

    fn send(&self, request: OutboundRequest) -> Result<HttpAnswer, HostFailure> {
        self.0.send(request)
    }

    fn connection(&self, _call: ConnectionCall) -> ConnectionAnswer {
        ConnectionAnswer::failed(HostFailure::new(FailureKind::Refused, TRIAL_CONNECTION))
    }

    fn decide(&self, _call: DecisionCall) -> Result<Value, EndpointFailure> {
        Err(HostFailure::new(FailureKind::Refused, TRIAL_DECISIONS).into())
    }

    fn structured(&self, _call: ModelCall) -> Result<Value, HostFailure> {
        Err(HostFailure::new(FailureKind::Refused, TRIAL_MODELS))
    }

    fn embed(&self, _call: EmbeddingCall) -> Result<Value, EndpointFailure> {
        Err(HostFailure::new(FailureKind::Refused, TRIAL_EMBEDDINGS).into())
    }

    fn mcp(&self, _call: McpCall) -> Result<McpAnswer, McpFailure> {
        Err(HostFailure::new(FailureKind::Refused, TRIAL_MCP).into())
    }

    fn watch(&self, stop: StopHandle) {
        self.0.watch(stop);
    }
}

/// One secret as the redactor looks for it.
struct Hidden {
    placeholder: String,
    /// The value and its JSON-escaped spelling when that differs, longest first.
    forms: Vec<String>,
    /// The value read as a JSON number, when it is one.
    number: Option<f64>,
}

/// Replaces the values of every secret a call resolved, wherever its tool or its record could
/// see them. One redactor serves the whole call, so a response hides a secret an earlier
/// request sent too.
#[derive(Default)]
pub struct Redactor {
    hidden: Vec<Hidden>,
}

impl Redactor {
    /// Hides `secret` as `[secret:<name>]`.
    pub fn add(&mut self, name: &str, secret: &Secret) {
        let value = secret.expose();
        if value.is_empty()
            || self
                .hidden
                .iter()
                .any(|hidden| hidden.forms.iter().any(|form| form == value))
        {
            return;
        }
        let escaped = serde_json::to_string(value).unwrap_or_default();
        let escaped = escaped
            .strip_prefix('"')
            .and_then(|escaped| escaped.strip_suffix('"'))
            .unwrap_or(value);
        let mut forms = vec![value.to_owned()];
        if escaped != value {
            forms.push(escaped.to_owned());
        }
        forms.sort_by_key(|form| Reverse(form.len()));
        self.hidden.push(Hidden {
            placeholder: format!("{REDACTED_OPEN}{name}{REDACTED_CLOSE}"),
            forms,
            number: serde_json::from_str::<serde_json::Number>(value)
                .ok()
                .and_then(|number| number.as_f64()),
        });
        self.hidden
            .sort_by_key(|hidden| Reverse(hidden.forms[0].len()));
    }

    /// The longest spelling of any secret, in bytes.
    pub(crate) fn longest(&self) -> usize {
        self.hidden
            .iter()
            .flat_map(|hidden| hidden.forms.iter().map(String::len))
            .max()
            .unwrap_or_default()
    }

    pub fn text(&self, text: &str) -> String {
        self.hidden.iter().fold(text.to_owned(), |text, hidden| {
            hidden.forms.iter().fold(text, |text, form| {
                text.replace(form.as_str(), &hidden.placeholder)
            })
        })
    }

    /// `text`, already lower-cased, with every lower-cased spelling of a secret replaced.
    pub(crate) fn lowered(&self, text: &str) -> String {
        self.hidden.iter().fold(text.to_owned(), |text, hidden| {
            hidden.forms.iter().fold(text, |text, form| {
                text.replace(&form.to_ascii_lowercase(), &hidden.placeholder)
            })
        })
    }

    /// `text` without a last part that starts a secret, for a body cut in the middle of one.
    pub(crate) fn without_partial_tail<'a>(&self, text: &'a str) -> &'a str {
        let cut = self
            .hidden
            .iter()
            .flat_map(|hidden| &hidden.forms)
            .flat_map(|form| {
                (1..form.len())
                    .filter(|length| form.is_char_boundary(*length))
                    .filter(|length| text.ends_with(&form[..*length]))
                    .max()
            })
            .max()
            .unwrap_or_default();
        &text[..text.len() - cut]
    }

    /// Strings, object keys and numbers of `value`.
    pub fn value(&self, value: Value) -> Value {
        match value {
            Value::String(text) => Value::String(self.text(&text)),
            Value::Number(number) => match self
                .hidden
                .iter()
                .find(|hidden| hidden.number.is_some() && hidden.number == number.as_f64())
            {
                Some(hidden) => Value::String(hidden.placeholder.clone()),
                None => Value::Number(number),
            },
            Value::Array(items) => items.into_iter().map(|item| self.value(item)).collect(),
            Value::Object(entries) => entries
                .into_iter()
                .map(|(key, item)| (self.text(&key), self.value(item)))
                .collect::<Map<_, _>>()
                .into(),
            other => other,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::decisions::DecisionKind;
    use crate::embeddings::EmbeddingKind;
    use crate::endpoints::Origin;

    const NAME: &str = "API_TOKEN";
    const VALUE: &str = "s3cr3t";
    const QUOTED: &str = "s3\"cr\\3t";
    const NUMERIC: &str = "4815162342";
    const PLACEHOLDER: &str = "[secret:API_TOKEN]";

    struct NoHost;

    impl AppHost for NoHost {
        fn now_ms(&self) -> u64 {
            0
        }

        fn secret(&self, _name: &str) -> Result<Secret, HostFailure> {
            Ok(Secret::new(VALUE))
        }

        fn send(&self, _request: OutboundRequest) -> Result<HttpAnswer, HostFailure> {
            Err(HostFailure::new(FailureKind::Unavailable, NAME))
        }
    }

    fn redactor(value: &str) -> Redactor {
        let mut redactor = Redactor::default();
        redactor.add(NAME, &Secret::new(value));
        redactor
    }

    #[test]
    fn redaction_replaces_values_in_text_strings_and_keys() {
        let redactor = redactor(VALUE);
        assert_eq!(redactor.text("Bearer s3cr3t"), "Bearer [secret:API_TOKEN]");
        assert_eq!(
            redactor.value(json!({ "s3cr3t": ["x s3cr3t", 1] })),
            json!({ "[secret:API_TOKEN]": ["x [secret:API_TOKEN]", 1] })
        );
    }

    #[test]
    fn a_secret_is_hidden_in_its_json_escaped_spelling() {
        let redactor = redactor(QUOTED);
        let echoed = serde_json::to_string(&json!({ "token": QUOTED })).unwrap();
        assert_eq!(
            redactor.text(&echoed),
            json!({ "token": PLACEHOLDER }).to_string()
        );
    }

    #[test]
    fn a_numeric_secret_is_hidden_as_a_json_number() {
        let redactor = redactor(NUMERIC);
        assert_eq!(
            redactor.value(json!({ "pin": 4_815_162_342_u64, "other": 7 })),
            json!({ "pin": PLACEHOLDER, "other": 7 })
        );
    }

    #[test]
    fn the_start_of_a_secret_at_the_end_of_a_cut_body_is_dropped() {
        let redactor = redactor(VALUE);
        assert_eq!(redactor.without_partial_tail("body s3c"), "body ");
        assert_eq!(redactor.without_partial_tail("body"), "body");
    }

    #[test]
    fn a_trial_host_refuses_every_secret() {
        let failure = WithoutSecrets(&NoHost).secret(NAME).unwrap_err();
        assert_eq!(
            (failure.kind, failure.message.as_str()),
            (FailureKind::Refused, TRIAL_SECRET)
        );
    }

    #[test]
    fn a_trial_host_refuses_every_embedding() {
        let call = EmbeddingCall {
            kind: EmbeddingKind::Embed,
            arguments: Map::new(),
            timeout: MAX_HTTP_TIMEOUT,
        };

        let refused = WithoutSecrets(&NoHost).embed(call).unwrap_err();

        assert_eq!(
            (refused.failure.kind, refused.failure.message.as_str()),
            (FailureKind::Refused, TRIAL_EMBEDDINGS)
        );
    }

    #[test]
    fn a_trial_host_refuses_every_decision() {
        let call = DecisionCall {
            kind: DecisionKind::Decide,
            arguments: Map::new(),
            timeout: MAX_HTTP_TIMEOUT,
            origin: Origin {
                app: NAME.to_owned(),
                runner: NAME.to_owned(),
                handler: false,
            },
        };
        let failure = WithoutSecrets(&NoHost).decide(call).unwrap_err().failure;
        assert_eq!(
            (failure.kind, failure.message.as_str()),
            (FailureKind::Refused, TRIAL_DECISIONS)
        );
    }

    #[test]
    fn a_trial_host_refuses_every_model_call() {
        let call = ModelCall {
            model: NAME.to_owned(),
            arguments: Map::new(),
            timeout: MAX_HTTP_TIMEOUT,
        };
        let failure = WithoutSecrets(&NoHost).structured(call).unwrap_err();
        assert_eq!(
            (failure.kind, failure.message.as_str()),
            (FailureKind::Refused, TRIAL_MODELS)
        );
    }

    #[test]
    fn a_secret_never_prints() {
        assert!(!format!("{:?}", Secret::new(VALUE)).contains(VALUE));
    }
}
