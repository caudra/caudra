use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::Mutex as SyncMutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use async_lock::Mutex;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use caudra_config::ProxyRoute;
use caudra_config::client::{self, Body, HttpClient, Response as HttpResponse, TransportError};
use caudra_providers::provider_accounts::hub::{LentMcpAuth, LentMcpCredential, LentMcpRefusal};
use caudra_storage::auth::{McpServerName, load_mcp_auth};
use futures_lite::io::BufReader;
use futures_lite::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, future};
use http::header::{
    ACCEPT, AUTHORIZATION, AsHeaderName, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue,
};
use http::{Method, Request, StatusCode};
use serde::Serialize;
use serde_json::Value;
use smol::Timer;
use tracing::{debug, info, warn};
use url::Url;

use super::auth_source::AuthSource;
use super::call::{CallScope, CancelOnDrop, lock, with_progress_token};
use super::config::{HTTP_TRANSPORT, McpServerStatus};
use super::error::McpError;
use super::inbound::{Inbound, Route};
use super::listen::{self, backoff};
use super::message::{self, Message, Request as ServerRequest, Response, ResponseBody};
use super::oauth;
use super::protocol::{
    HEADER_MISMATCH, INITIALIZE_METHOD, INITIALIZED_NOTIFICATION, INTERNAL_ERROR, INVALID_PARAMS,
    INVALID_REQUEST, JsonRpcNotification, JsonRpcRequest, LEGACY_RESOURCE_NOT_FOUND, LISTEN_METHOD,
    METHOD_NOT_FOUND, MISSING_REQUIRED_CLIENT_CAPABILITY, PARSE_ERROR, PROMPTS_GET_METHOD,
    RESOURCES_READ_METHOD, ServerCapabilities, TOOLS_CALL_METHOD, TOOLS_LIST_METHOD,
    UNSUPPORTED_PROTOCOL_VERSION, URL_ELICITATION_REQUIRED, initialize_params, is_modern_error,
};
use super::revocation::Revocation;
use super::transport::{BoxFuture, McpTransport};

const SESSION_HEADER: &str = "mcp-session-id";
const PROTOCOL_HEADER: &str = "mcp-protocol-version";
const METHOD_HEADER: &str = "mcp-method";
const NAME_HEADER: &str = "mcp-name";
const PARAM_HEADER_PREFIX: &str = "mcp-param-";
const SENTINEL_PREFIX: &str = "=?base64?";
const SENTINEL_SUFFIX: &str = "?=";
const X_MCP_HEADER: &str = "x-mcp-header";
const PROPERTIES_KEY: &str = "properties";
const TYPE_KEY: &str = "type";
const NULL_TYPE: &str = "null";
const HEADER_TYPES: &[&str] = &["integer", "string", "boolean"];
const TOKEN_SYMBOLS: &[u8] = b"!#$%&'*+-.^_`|~";
const TOOLS_KEY: &str = "tools";
const NAME_KEY: &str = "name";
const URI_KEY: &str = "uri";
const ARGUMENTS_KEY: &str = "arguments";
const INPUT_SCHEMA_KEY: &str = "inputSchema";
const INVALID_HEADER_NAME: &str = "x-mcp-header is not a header name token:";
const NOT_PRIMITIVE: &str =
    "x-mcp-header marks a property that is not an integer, string or boolean:";
const DUPLICATE_HEADER: &str = "x-mcp-header names one header twice:";
const UNREACHABLE_HEADER: &str = "x-mcp-header sits outside a chain of properties";
const LAST_EVENT_ID_HEADER: &str = "last-event-id";
const WWW_AUTHENTICATE_HEADER: &str = "www-authenticate";
const PROTOCOL_VERSION_KEY: &str = "protocolVersion";
pub(super) const CT_JSON: &str = "application/json";
const CT_SSE: &str = "text/event-stream";
pub(super) const ACCEPT_VALUE: &str = "application/json, text/event-stream";
const SSE_DATA: &str = "data";
const SSE_ID: &str = "id";
const SSE_RETRY: &str = "retry";
const SSE_COMMENT: char = ':';
const NOTIFICATION_REJECTED: &str = "notification rejected";
const LISTEN_REFUSED: &str = "server refused the GET stream";
const LENT_WITH_AUTHORIZATION: &str =
    "a server that uses a lent token cannot also set an Authorization header";
const LENT_HEADER_INVALID: &str = "a header the hub lent is not one HTTP takes";
/// What a server that signs in with what the hub lends is shown to have
/// said in an error, as its words could echo what it was sent.
const LENT_ERROR_HIDDEN: &str =
    "the server's own words are not shown, as it signs in with what the hub lends";
/// What a server whose URL the hub hides is shown to have said, or the
/// transport to have met, as either could name the URL.
const HIDDEN_URL_ERROR: &str = "the hub hides this server's address, so Caudra shows no details";
/// The JSON-RPC codes a lent server's error keeps: those of JSON-RPC and
/// MCP. Any other reads as an internal error.
const SHOWN_RPC_CODES: [i64; 10] = [
    PARSE_ERROR,
    INVALID_REQUEST,
    METHOD_NOT_FOUND,
    INVALID_PARAMS,
    INTERNAL_ERROR,
    LEGACY_RESOURCE_NOT_FOUND,
    HEADER_MISMATCH,
    MISSING_REQUIRED_CLIENT_CAPABILITY,
    UNSUPPORTED_PROTOCOL_VERSION,
    URL_ELICITATION_REQUIRED,
];

pub struct HttpTransport {
    shared: Arc<Shared>,
    /// The subscription, or a legacy server's GET stream, open once the
    /// server declared a list that can change. Dropping the task closes it.
    listener: SyncMutex<Option<smol::Task<()>>>,
}

struct Shared {
    name: Arc<str>,
    url: String,
    client: HttpClient,
    headers: HashMap<String, String>,
    resolved: Vec<IpAddr>,
    /// The `Authorization` header this process holds; a lent credential is
    /// asked of its lender before each request instead.
    auth: Mutex<Option<Credential>>,
    source: Option<AuthSource>,
    negotiated: Mutex<Negotiated>,
    /// Held while a lost session is replaced, so concurrent calls that all
    /// saw it go make one new session between them.
    reinitializing: Mutex<()>,
    next_id: AtomicU64,
    timeout: Duration,
    inbound: Inbound,
    /// What each listed tool of a modern server wants mirrored into headers.
    param_headers: SyncMutex<HashMap<String, Vec<ParamHeader>>>,
}

/// An argument a tool wants mirrored into an `Mcp-Param-{Name}` header,
/// found by its chain of `properties` keys.
#[derive(Debug, Clone, PartialEq)]
struct ParamHeader {
    name: HeaderName,
    path: Vec<String>,
}

impl ParamHeader {
    /// Nothing for an argument that is absent or null.
    fn mirror(&self, arguments: &Value) -> Option<(HeaderName, HeaderValue)> {
        let value = self
            .path
            .iter()
            .try_fold(arguments, |value, key| value.get(key))?;
        let value = match value {
            Value::String(text) => header_value(text),
            Value::Number(number) => header_value(&number.to_string()),
            Value::Bool(flag) => header_value(&flag.to_string()),
            _ => None,
        }?;
        Some((self.name.clone(), value))
    }
}

/// What a request signs in with: an `Authorization` header this process
/// holds, or what a lender lent.
#[derive(Clone, PartialEq, Eq)]
enum Credential {
    Own(String),
    Lent(LentMcpCredential),
}

impl Credential {
    /// The headers it sends, marked sensitive, or `None` when a lent one
    /// is not a header HTTP takes.
    fn headers(&self) -> Option<Vec<(HeaderName, HeaderValue)>> {
        let sensitive = |value: &str| {
            let mut value = HeaderValue::from_str(value).ok()?;
            value.set_sensitive(true);
            Some(value)
        };
        match self {
            Self::Own(header) => Some(vec![(AUTHORIZATION, sensitive(header)?)]),
            Self::Lent(LentMcpCredential::Bearer(token)) => {
                Some(vec![(AUTHORIZATION, sensitive(&bearer(token))?)])
            }
            Self::Lent(LentMcpCredential::Headers(headers)) => headers
                .iter()
                .map(|(name, value)| Some((HeaderName::try_from(name).ok()?, sensitive(value)?)))
                .collect(),
        }
    }
}

/// What renewing the credential after a 401 came to.
enum Renewal {
    Renewed(Credential),
    /// Nothing new to try, so the 401 stands.
    Unchanged,
    /// The lender would not renew it: the server stays refused.
    Refused(LentMcpRefusal),
}

fn bearer(access: &str) -> String {
    format!("{}{access}", oauth::BEARER_PREFIX)
}

/// The access token of `used`, an `Authorization` header this process holds.
fn own_token(used: Option<&Credential>) -> Option<&str> {
    match used? {
        Credential::Own(header) => {
            Some(header.strip_prefix(oauth::BEARER_PREFIX).unwrap_or(header))
        }
        Credential::Lent(_) => None,
    }
}

/// The server picks both during initialize and the spec wants them echoed as
/// headers on every later request, so one lock keeps them in sync.
#[derive(Clone, Default)]
struct Negotiated {
    session_id: Option<String>,
    protocol_version: Option<String>,
}

impl HttpTransport {
    pub fn new(
        name: &str,
        url: &str,
        headers: &HashMap<String, String>,
        resolved: &[IpAddr],
        timeout: Duration,
        source: Option<AuthSource>,
    ) -> Result<Self, McpError> {
        let hides_url = matches!(&source, Some(AuthSource::Lent(_, lend)) if lend.hides_url());
        let start_failed = |reason: String| {
            let error = McpError::StartFailed {
                server: name.into(),
                reason,
            };
            if hides_url {
                error.without_url(url)
            } else {
                error
            }
        };
        let mut headers = headers.clone();
        let configured = headers
            .keys()
            .find(|k| k.eq_ignore_ascii_case(AUTHORIZATION.as_str()))
            .cloned()
            .and_then(|k| headers.remove(&k));
        let auth = match &source {
            Some(AuthSource::Lent(..)) if configured.is_some() => {
                return Err(start_failed(LENT_WITH_AUTHORIZATION.into()));
            }
            Some(AuthSource::Lent(..)) => None,
            Some(AuthSource::Stored(storage)) => configured.or_else(|| {
                let name = McpServerName::new(name).ok()?;
                let tokens = load_mcp_auth(storage, &name, url)?.tokens?;
                Some(bearer(&tokens.access))
            }),
            None => configured,
        }
        .map(Credential::Own);

        let parsed = Url::parse(url);
        let route = parsed
            .as_ref()
            .map_or_else(|_| ProxyRoute::direct(), caudra_config::proxy_route);
        // The client follows no redirect: a trusted public endpoint must not
        // redirect MCP traffic or credentials into a private network target
        // that was never reviewed.
        let builder = client::builder(&route)
            .map_err(|error| start_failed(error.to_string()))?
            // Its streaming responses are tuned for HTTP/1.1.
            .http1_only()
            // Only connecting is bounded here: a call's idle timeout, which
            // progress extends, and the GET stream outlive any fixed total.
            .connect_timeout(timeout);
        let builder = match parsed {
            Ok(url) if !resolved.is_empty() => client::pin(builder, &url, resolved)
                .map_err(|error| start_failed(error.to_string()))?,
            _ => builder,
        };
        let client = HttpClient::build(builder).map_err(|error| start_failed(error.to_string()))?;

        let name: Arc<str> = Arc::from(name);
        Ok(Self {
            shared: Arc::new(Shared {
                inbound: Inbound::new(Arc::clone(&name)),
                name,
                url: url.to_string(),
                client,
                headers,
                resolved: resolved.to_vec(),
                auth: Mutex::new(auth),
                source,
                negotiated: Mutex::new(Negotiated::default()),
                reinitializing: Mutex::new(()),
                next_id: AtomicU64::new(1),
                timeout,
                param_headers: SyncMutex::default(),
            }),
            listener: SyncMutex::new(None),
        })
    }
}

impl Shared {
    fn server(&self) -> String {
        (*self.name).into()
    }

    fn invalid(&self, reason: impl ToString) -> McpError {
        McpError::InvalidResponse {
            server: self.server(),
            reason: reason.to_string(),
        }
    }

    /// Refuses the server for good, which its status reports.
    fn refused(&self) -> McpError {
        self.inbound.refuse(McpServerStatus::Refused);
        McpError::Refused {
            server: self.server(),
        }
    }

    /// Refuses the server for good as the hub that lends it is signed out.
    fn signed_out(&self) -> McpError {
        let error = McpError::HubSignedOut {
            server: self.server(),
        };
        self.inbound
            .refuse(McpServerStatus::Failed(error.to_string()));
        error
    }

    /// Why the lender lent nothing, refusing the server for good once the
    /// hub is signed out of it.
    fn unlent(&self, refusal: LentMcpRefusal) -> McpError {
        match refusal {
            LentMcpRefusal::SignedOut => self.signed_out(),
            LentMcpRefusal::Refused(reason) => McpError::HubUnlent {
                server: self.server(),
                reason,
            },
        }
    }

    /// The lend of a server the hub lends, which every send checks.
    fn revocation(&self) -> Option<&Revocation> {
        match &self.source {
            Some(AuthSource::Lent(_, revocation)) => Some(revocation),
            _ => None,
        }
    }

    /// Sends `request`, unless the lend of the server was taken back, and
    /// drops it in flight once it is.
    async fn send(&self, request: Request<Vec<u8>>) -> Result<HttpResponse, McpError> {
        self.guarded(async {
            self.client
                .send(request)
                .await
                .map_err(|e| self.write_failed(e))
        })
        .await
    }

    /// Runs `work` until it ends or the lend of the server is taken back.
    async fn guarded<T>(
        &self,
        work: impl Future<Output = Result<T, McpError>>,
    ) -> Result<T, McpError> {
        match self.revocation() {
            Some(revocation) => revocation.guard(&self.name, work).await,
            None => work.await,
        }
    }

    /// What `error` may show of what the server said. For a URL the hub
    /// hides, and for a server that signs in with what the hub lends, that
    /// is its status and a known JSON-RPC code, and only the data a client
    /// acts on, never its words, which could echo the URL or what it was
    /// sent. A hidden URL also keeps the transport's words out.
    fn shown(&self, error: McpError) -> McpError {
        let Some(revocation) = self.revocation() else {
            return error;
        };
        if revocation.hides_url() {
            return match Self::opaque(error, HIDDEN_URL_ERROR, &[UNSUPPORTED_PROTOCOL_VERSION]) {
                McpError::WriteFailed { server, .. } => McpError::WriteFailed {
                    server,
                    reason: HIDDEN_URL_ERROR.into(),
                },
                error => error.without_url(&self.url),
            };
        }
        if revocation.auth() == LentMcpAuth::None {
            return error;
        }
        Self::opaque(
            error,
            LENT_ERROR_HIDDEN,
            &[UNSUPPORTED_PROTOCOL_VERSION, URL_ELICITATION_REQUIRED],
        )
    }

    /// `error` with the server's words replaced by `words`, keeping the
    /// data only of an error whose code is in `kept_data`.
    fn opaque(error: McpError, words: &str, kept_data: &[i64]) -> McpError {
        match error {
            McpError::RpcError {
                server, code, data, ..
            } => McpError::RpcError {
                server,
                code: if SHOWN_RPC_CODES.contains(&code) {
                    code
                } else {
                    INTERNAL_ERROR
                },
                message: words.into(),
                data: data.filter(|_| kept_data.contains(&code)),
            },
            McpError::MissingCapability { server, .. } => McpError::RpcError {
                server,
                code: MISSING_REQUIRED_CLIENT_CAPABILITY,
                message: words.into(),
                data: None,
            },
            McpError::HttpError { server, status, .. } => McpError::HttpError {
                server,
                status,
                reason: StatusCode::from_u16(status)
                    .ok()
                    .and_then(|status| status.canonical_reason())
                    .unwrap_or(words)
                    .into(),
            },
            McpError::InvalidResponse { server, .. } => McpError::InvalidResponse {
                server,
                reason: words.into(),
            },
            McpError::Elicitation { server, .. } => McpError::Elicitation {
                server,
                reason: words.into(),
            },
            error => error,
        }
    }

    fn write_failed(&self, error: TransportError) -> McpError {
        McpError::WriteFailed {
            server: self.server(),
            reason: error.to_string(),
        }
    }

    fn encode(&self, message: &impl Serialize) -> Result<Vec<u8>, McpError> {
        serde_json::to_vec(message).map_err(|e| self.invalid(e))
    }

    fn build_request(
        &self,
        method: Method,
        body: Vec<u8>,
        negotiated: &Negotiated,
        auth: Option<&Credential>,
        mirrored: &[(HeaderName, HeaderValue)],
    ) -> Result<Request<Vec<u8>>, McpError> {
        let mut builder = Request::builder()
            .method(method)
            .uri(&self.url)
            .header(CONTENT_TYPE, CT_JSON)
            .header(ACCEPT, ACCEPT_VALUE);

        if let Some(sid) = &negotiated.session_id {
            builder = builder.header(SESSION_HEADER, sid);
        }

        if let Some(version) = &negotiated.protocol_version {
            builder = builder.header(PROTOCOL_HEADER, version);
        }

        for (name, value) in mirrored {
            builder = builder.header(name, value);
        }

        if let Some(auth) = auth {
            let headers = auth
                .headers()
                .ok_or_else(|| self.invalid(LENT_HEADER_INVALID))?;
            for (name, value) in headers {
                builder = builder.header(name, value);
            }
        }

        for (k, v) in &self.headers {
            builder = builder.header(k.as_str(), v.as_str());
        }

        builder.body(body).map_err(|e| self.invalid(e))
    }

    fn request<'a>(
        self: &'a Arc<Self>,
        method: &'a str,
        params: Option<Value>,
        scope: &'a CallScope,
    ) -> BoxFuture<'a, Result<Value, McpError>> {
        Box::pin(async move {
            let start = Instant::now();
            let id = self.next_id.fetch_add(1, Ordering::Relaxed);
            let era = self.inbound.era();
            let params = era.with_meta(params, scope);
            let mirrored = era.modern().map_or_else(Vec::new, |version| {
                self.mirrored(version, method, params.as_ref())
            });
            let body = self.encode(&JsonRpcRequest::new(
                id,
                method,
                with_progress_token(method, params, id),
            ))?;
            let tracked = self.inbound.track(id, scope);
            // A modern server takes the dropped stream as the cancellation.
            let mut cancel = era.modern().is_none().then(|| {
                CancelOnDrop::new(method, id, |notification: Value| {
                    self.post_detached(notification);
                })
            });
            let mut result = scope
                .wait(
                    &self.name,
                    self.timeout,
                    self.exchange(method, id, body, &mirrored, tracked.route()),
                )
                .await
                .map_err(|error| self.shown(error));
            if let Some(cancel) = &mut cancel {
                cancel.settle(&result);
            }
            if method == TOOLS_LIST_METHOD
                && era.modern().is_some()
                && let Ok(page) = &mut result
            {
                self.screen_tools(page);
            }
            info!(server = %self.name, method, ok = result.is_ok(), duration_ms = start.elapsed().as_millis() as u64, "MCP HTTP request");
            result
        })
    }

    /// The modern headers that repeat the body for intermediaries: version
    /// and method always, the name a call targets, and the arguments its
    /// tool marked with `x-mcp-header`.
    fn mirrored(
        &self,
        version: &str,
        method: &str,
        params: Option<&Value>,
    ) -> Vec<(HeaderName, HeaderValue)> {
        let params = params.unwrap_or(&Value::Null);
        let target = match method {
            TOOLS_CALL_METHOD | PROMPTS_GET_METHOD => params[NAME_KEY].as_str(),
            RESOURCES_READ_METHOD => params[URI_KEY].as_str(),
            _ => None,
        };
        let mut headers: Vec<(HeaderName, HeaderValue)> = [
            (PROTOCOL_HEADER, Some(version)),
            (METHOD_HEADER, Some(method)),
            (NAME_HEADER, target),
        ]
        .into_iter()
        .filter_map(|(name, text)| Some((HeaderName::from_static(name), header_value(text?)?)))
        .collect();
        if method == TOOLS_CALL_METHOD
            && let Some(marked) =
                target.and_then(|tool| lock(&self.param_headers).get(tool).cloned())
        {
            headers.extend(
                marked
                    .iter()
                    .filter_map(|param| param.mirror(&params[ARGUMENTS_KEY])),
            );
        }
        headers
    }

    /// Drops each listed tool whose `x-mcp-header` marks break the rules,
    /// and keeps what the rest want mirrored.
    fn screen_tools(&self, page: &mut Value) {
        let Some(tools) = page.get_mut(TOOLS_KEY).and_then(Value::as_array_mut) else {
            return;
        };
        let mut marked = lock(&self.param_headers);
        tools.retain(|tool| {
            let name = tool[NAME_KEY].as_str().unwrap_or_default();
            match param_headers(&tool[INPUT_SCHEMA_KEY]) {
                Ok(headers) if headers.is_empty() => {
                    marked.remove(name);
                    true
                }
                Ok(headers) => {
                    marked.insert(name.to_owned(), headers);
                    true
                }
                Err(reason) => {
                    warn!(server = %self.name, tool = name, reason, "excluding an MCP tool whose x-mcp-header breaks the rules");
                    marked.remove(name);
                    false
                }
            }
        });
    }

    /// One POST and the response it opens, retried after a token refresh on
    /// 401 and, when a legacy session was lost, once more on a new session.
    async fn exchange(
        self: &Arc<Self>,
        method: &str,
        id: u64,
        body: Vec<u8>,
        mirrored: &[(HeaderName, HeaderValue)],
        route: &Route,
    ) -> Result<Value, McpError> {
        let mut renewed = false;
        let mut reinitialized = false;

        loop {
            let negotiated = self.negotiated.lock().await.clone();
            let response = self
                .send_authorized(&mut renewed, |auth| {
                    self.build_request(Method::POST, body.clone(), &negotiated, auth, mirrored)
                })
                .await?;
            let status = response.status();

            if status == StatusCode::NOT_FOUND
                && method != INITIALIZE_METHOD
                && !reinitialized
                && let Some(lost) = negotiated.session_id.as_deref()
            {
                self.reinitialize(lost).await?;
                reinitialized = true;
                continue;
            }

            if !status.is_success() {
                return Err(self.http_error(response).await);
            }

            if self.inbound.era().modern().is_none()
                && let Some(session) = header(response.headers(), SESSION_HEADER)
            {
                self.negotiated.lock().await.session_id = Some(session.to_owned());
            }
            let sse =
                header(response.headers(), CONTENT_TYPE).is_some_and(|ct| ct.contains(CT_SSE));
            let result = self
                .receive(BufReader::new(response.into_body()), sse, id, route)
                .await;

            if method == INITIALIZE_METHOD
                && let Ok(result) = &result
                && let Some(version) = result.get(PROTOCOL_VERSION_KEY).and_then(Value::as_str)
            {
                self.negotiated.lock().await.protocol_version = Some(version.to_string());
            }
            return result;
        }
    }

    /// A modern server explains a refusal with a JSON-RPC error of its own,
    /// which then stands for the status it came with.
    async fn http_error(&self, mut response: HttpResponse) -> McpError {
        let status = response.status();
        let challenge = header(response.headers(), WWW_AUTHENTICATE_HEADER).map(str::to_owned);
        let mut body = String::new();
        let _ = response.body_mut().read_to_string(&mut body).await;
        if status != StatusCode::UNAUTHORIZED
            && let Some(Message::Response(Response {
                body: ResponseBody::Error(error),
                ..
            })) = serde_json::from_str(&body).ok().and_then(message::classify)
            && is_modern_error(error.code)
        {
            return McpError::rpc(&self.name, error);
        }
        McpError::HttpError {
            server: self.server(),
            status: status.as_u16(),
            reason: match challenge {
                Some(challenge) if status == StatusCode::UNAUTHORIZED => challenge,
                _ => body,
            },
        }
    }

    /// Reads a POST's response as it arrives. Requests and notifications on
    /// it belong to the call that opened it; a stream that ends before the
    /// call's response leaves the outcome unknown.
    async fn receive(
        self: &Arc<Self>,
        mut body: impl AsyncBufRead + Unpin,
        sse: bool,
        id: u64,
        route: &Route,
    ) -> Result<Value, McpError> {
        if !sse {
            let mut text = String::new();
            body.read_to_string(&mut text)
                .await
                .map_err(|e| self.invalid(e))?;
            let messages = match serde_json::from_str(&text).map_err(|e| self.invalid(e))? {
                Value::Array(items) => items,
                single => vec![single],
            };
            return messages
                .into_iter()
                .find_map(|message| self.settles(self.dispatch(message, Some(route))?, id))
                .unwrap_or_else(|| {
                    Err(self.invalid(format!("no response matching request id {id}")))
                });
        }

        let mut events = SseParser::default();
        let mut line = String::new();
        loop {
            line.clear();
            let ended = !matches!(body.read_line(&mut line).await, Ok(read) if read > 0);
            let event = if ended {
                events.finish()
            } else {
                events.line(&line)
            };
            if let Some(data) = event
                && let Ok(message) = serde_json::from_str(&data)
                && let Some(response) = self.dispatch(message, Some(route))
                && let Some(result) = self.settles(response, id)
            {
                return result;
            }
            if ended {
                return Err(McpError::ConnectionLost {
                    server: self.server(),
                });
            }
        }
    }

    /// A response without an id is an error the server could not attribute,
    /// which on a call's own stream can only be the call's.
    fn settles(&self, response: Response, id: u64) -> Option<Result<Value, McpError>> {
        response
            .id
            .as_ref()
            .is_none_or(|got| got.as_u64() == Some(id))
            .then(|| response.into_result(&self.name))
    }

    /// A response is handed back to whoever is reading for one. A request is
    /// served against `route`, or like stdio's when no call owns the stream.
    fn dispatch(self: &Arc<Self>, message: Value, route: Option<&Route>) -> Option<Response> {
        match message::classify(message)? {
            Message::Response(response) => Some(response),
            Message::Request(request) if self.inbound.era().modern().is_some() => {
                debug!(server = %self.name, method = %request.method, "ignoring a request from a modern MCP server, which asks through input_required");
                None
            }
            Message::Request(request) => {
                let route = route.cloned().or_else(|| self.inbound.routed());
                self.answer(request, route);
                None
            }
            Message::Notification(notification) => {
                self.inbound.notify(notification);
                None
            }
        }
    }

    fn answer(self: &Arc<Self>, request: ServerRequest, route: Option<Route>) {
        let shared = Arc::clone(self);
        smol::spawn(async move {
            let answered = shared.guarded(async {
                match shared.inbound.answer(request, route).await {
                    Some(reply) => shared.post(reply.to_string().into_bytes()).await,
                    None => Ok(()),
                }
            });
            if let Err(error) = answered.await {
                let error = shared.shown(error);
                warn!(server = %shared.name, %error, "MCP reply to a server request failed");
            }
        })
        .detach();
    }

    fn post_detached(self: &Arc<Self>, message: Value) {
        let shared = Arc::clone(self);
        smol::spawn(async move {
            if let Err(error) = shared.post(message.to_string().into_bytes()).await {
                let error = shared.shown(error);
                debug!(server = %shared.name, %error, "MCP message the server did not take");
            }
        })
        .detach();
    }

    /// Sends a message that has no response: a notification, or a reply to
    /// the server's own request, which the server acknowledges with 202.
    async fn post(&self, body: Vec<u8>) -> Result<(), McpError> {
        let negotiated = self.negotiated.lock().await.clone();
        let sent = async {
            self.send_authorized(&mut false, |auth| {
                self.build_request(Method::POST, body.clone(), &negotiated, auth, &[])
            })
            .await
            .map(|response| response.status())
        };
        let status = future::or(sent, async {
            Timer::after(self.timeout).await;
            Err(McpError::Timeout {
                server: self.server(),
                timeout_ms: self.timeout.as_millis() as u64,
            })
        })
        .await?;

        if !status.is_success() {
            return Err(McpError::HttpError {
                server: self.server(),
                status: status.as_u16(),
                reason: format!("{NOTIFICATION_REJECTED}: {status}"),
            });
        }
        Ok(())
    }

    /// Replaces a session the server forgot. Whoever finds the session still
    /// current makes the new one; anyone after reuses it.
    async fn reinitialize(self: &Arc<Self>, lost: &str) -> Result<(), McpError> {
        let _single = self.reinitializing.lock().await;
        {
            let mut negotiated = self.negotiated.lock().await;
            if negotiated.session_id.as_deref() != Some(lost) {
                return Ok(());
            }
            *negotiated = Negotiated::default();
        }
        info!(server = %self.name, "MCP session expired; initializing a new one");
        self.request(
            INITIALIZE_METHOD,
            Some(initialize_params()),
            &CallScope::none(),
        )
        .await?;
        self.post(self.encode(&JsonRpcNotification::new(INITIALIZED_NOTIFICATION, None))?)
            .await
    }

    /// What to sign in with: the `Authorization` header this process
    /// holds, or what the lender lends now, asked off the async runtime
    /// before every request. A lender that lends nothing sends nothing.
    async fn credential(&self) -> Result<Option<Credential>, McpError> {
        let Some(AuthSource::Lent(lender, _)) = &self.source else {
            return Ok(self.auth.lock().await.clone());
        };
        let lender = Arc::clone(lender);
        smol::unblock(move || lender.lend(None))
            .await
            .map(|lent| lent.map(Credential::Lent))
            .map_err(|refusal| self.unlent(refusal))
    }

    /// Sends what `build` makes with the credential. A 401 renews it once
    /// for all the sends that share `renewed`: a second 401, or a renewal
    /// the source refuses, refuses the server for good. A 401 with nothing
    /// to renew is the answer.
    async fn send_authorized(
        &self,
        renewed: &mut bool,
        build: impl Fn(Option<&Credential>) -> Result<Request<Vec<u8>>, McpError>,
    ) -> Result<HttpResponse, McpError> {
        let mut auth = self.credential().await?;
        loop {
            let response = self.send(build(auth.as_ref())?).await?;
            if response.status() != StatusCode::UNAUTHORIZED {
                return Ok(response);
            }
            if *renewed {
                return Err(self.refused());
            }
            match self.renewed_auth(auth.as_ref()).await {
                Renewal::Renewed(renewal) => {
                    auth = Some(renewal);
                    *renewed = true;
                }
                Renewal::Refused(LentMcpRefusal::SignedOut) => return Err(self.signed_out()),
                Renewal::Refused(LentMcpRefusal::Refused(_)) => return Err(self.refused()),
                Renewal::Unchanged => return Ok(response),
            }
        }
    }

    /// Renewal after a 401. A lender renews what it lent in place of
    /// `used`. A stored token renews single-flight: the `auth` lock is held
    /// across the renewal so concurrent callers park instead of racing the
    /// (rotating) refresh token, and one that finds the held value no
    /// longer the one its request used reuses the renewal another made.
    async fn renewed_auth(&self, used: Option<&Credential>) -> Renewal {
        let storage = match &self.source {
            None => return Renewal::Unchanged,
            Some(AuthSource::Lent(lender, _)) => {
                let lender = Arc::clone(lender);
                let rejected = match used {
                    Some(Credential::Lent(lent)) => Some(lent.clone()),
                    _ => None,
                };
                return match smol::unblock(move || lender.lend(rejected.as_ref())).await {
                    Ok(Some(lent)) => {
                        info!(server = %self.name, "lent MCP credential renewed after 401");
                        Renewal::Renewed(Credential::Lent(lent))
                    }
                    Ok(None) => Renewal::Unchanged,
                    Err(refusal) => {
                        warn!(server = %self.name, %refusal, "lent MCP credential was not renewed");
                        Renewal::Refused(refusal)
                    }
                };
            }
            Some(AuthSource::Stored(storage)) => storage,
        };
        let mut guard = self.auth.lock().await;

        if guard.as_ref() != used {
            return guard.clone().map_or(Renewal::Unchanged, Renewal::Renewed);
        }

        let renewed = match oauth::silent_refresh(
            storage,
            &self.name,
            &self.url,
            Some(&self.resolved),
            own_token(used),
        )
        .await
        {
            Ok(data) => data
                .and_then(|data| data.tokens)
                .map(|tokens| Credential::Own(bearer(&tokens.access))),
            Err(e) => {
                warn!(server = %self.name, error = %e, "MCP OAuth token refresh failed");
                None
            }
        };
        let Some(renewed) = renewed else {
            return Renewal::Unchanged;
        };
        *guard = Some(renewed.clone());
        info!(server = %self.name, "MCP credential renewed after 401");
        Renewal::Renewed(renewed)
    }

    /// Keeps the GET stream open for as long as the transport lives,
    /// reconnecting after an end or a failure. A 405 means the server has
    /// none; repeated failures give up.
    async fn listen(self: Arc<Self>) {
        let mut events = SseParser::default();
        let mut failures = 0;
        loop {
            match self.open_stream(events.last_event_id.as_deref()).await {
                Ok(Some(body)) => match self.read_stream(body, &mut events).await {
                    true => failures = 0,
                    false => failures += 1,
                },
                Ok(None) => {
                    debug!(server = %self.name, "MCP server offers no GET stream");
                    return;
                }
                Err(
                    McpError::Refused { .. }
                    | McpError::HubSignedOut { .. }
                    | McpError::HubUnlent { .. }
                    | McpError::Withdrawn { .. },
                ) => {
                    debug!(server = %self.name, "MCP GET stream refused");
                    return;
                }
                Err(error) => {
                    failures += 1;
                    let error = self.shown(error);
                    debug!(server = %self.name, %error, failures, "MCP GET stream failed");
                }
            }
            if failures >= listen::MAX_LISTEN_FAILURES {
                warn!(server = %self.name, failures, "MCP GET stream gave up");
                return;
            }
            Timer::after(events.retry.unwrap_or_else(|| backoff(failures))).await;
        }
    }

    async fn open_stream(&self, last_event_id: Option<&str>) -> Result<Option<Body>, McpError> {
        let negotiated = self.negotiated.lock().await.clone();
        let response = self
            .send_authorized(&mut false, |auth| {
                let mut request =
                    self.build_request(Method::GET, Vec::new(), &negotiated, auth, &[])?;
                let headers = request.headers_mut();
                headers.remove(CONTENT_TYPE);
                headers.insert(ACCEPT, HeaderValue::from_static(CT_SSE));
                if let Some(id) = last_event_id.and_then(|id| HeaderValue::from_str(id).ok()) {
                    headers.insert(LAST_EVENT_ID_HEADER, id);
                }
                Ok(request)
            })
            .await?;
        match response.status() {
            StatusCode::METHOD_NOT_ALLOWED => Ok(None),
            status if status.is_success() => Ok(Some(response.into_body())),
            status => Err(McpError::HttpError {
                server: self.server(),
                status: status.as_u16(),
                reason: LISTEN_REFUSED.into(),
            }),
        }
    }

    /// Whether the stream carried any message before it ended.
    async fn read_stream(self: &Arc<Self>, body: Body, events: &mut SseParser) -> bool {
        events.data.clear();
        let mut reader = BufReader::new(body);
        let mut line = String::new();
        let mut heard = false;
        loop {
            line.clear();
            if !matches!(reader.read_line(&mut line).await, Ok(read) if read > 0) {
                return heard;
            }
            if let Some(data) = events.line(&line)
                && let Ok(message) = serde_json::from_str(&data)
            {
                heard = true;
                self.dispatch(message, None);
            }
        }
    }
}

impl McpTransport for HttpTransport {
    fn send_request<'a>(
        &'a self,
        method: &'a str,
        params: Option<Value>,
        scope: &'a CallScope,
    ) -> BoxFuture<'a, Result<Value, McpError>> {
        self.shared.request(method, params, scope)
    }

    fn send_notification<'a>(
        &'a self,
        method: &'a str,
        params: Option<Value>,
    ) -> BoxFuture<'a, Result<(), McpError>> {
        Box::pin(async move {
            let body = self
                .shared
                .encode(&JsonRpcNotification::new(method, params))?;
            self.shared
                .post(body)
                .await
                .map_err(|error| self.shared.shown(error))
        })
    }

    fn shutdown<'a>(&'a self) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            lock(&self.listener).take();
            let shared = &self.shared;
            let negotiated = shared.negotiated.lock().await.clone();
            if negotiated.session_id.is_none()
                || shared.revocation().is_some_and(Revocation::is_revoked)
            {
                return;
            }

            future::or(
                async {
                    if let Ok(auth) = shared.credential().await
                        && let Ok(request) = shared.build_request(
                            Method::DELETE,
                            Vec::new(),
                            &negotiated,
                            auth.as_ref(),
                            &[],
                        )
                    {
                        let _ = shared.send(request).await;
                    }
                },
                async {
                    Timer::after(shared.timeout).await;
                },
            )
            .await;
        })
    }

    fn server_name(&self) -> &Arc<str> {
        &self.shared.name
    }

    fn transport_kind(&self) -> &'static str {
        HTTP_TRANSPORT
    }

    fn inbound(&self) -> Option<&Inbound> {
        Some(&self.shared.inbound)
    }

    fn listen(&self, capabilities: &ServerCapabilities) {
        let mut listener = lock(&self.listener);
        if listener.is_some() {
            return;
        }
        let shared = Arc::clone(&self.shared);
        if shared.inbound.era().modern().is_none() {
            *listener = Some(smol::spawn(async move {
                let listened = Arc::clone(&shared).listen();
                let _ = shared
                    .guarded(async {
                        listened.await;
                        Ok(())
                    })
                    .await;
            }));
            return;
        }
        let server = Arc::clone(&shared.name);
        *listener = Some(smol::spawn(listen::subscribe(
            server,
            capabilities.listen_filter(),
            move |params| {
                let shared = Arc::clone(&shared);
                Box::pin(async move {
                    let scope = CallScope::standing();
                    shared
                        .guarded(shared.request(LISTEN_METHOD, Some(params), &scope))
                        .await
                })
            },
        )));
    }
}

fn header(headers: &HeaderMap, name: impl AsHeaderName) -> Option<&str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

/// `raw` as it goes in a header: unchanged when plain visible ASCII carries
/// it exactly, else base64 between the sentinel markers. Leading or trailing
/// whitespace, and anything that already looks like the sentinel, is
/// encoded too.
fn header_value(raw: &str) -> Option<HeaderValue> {
    let blank = |c: char| c == ' ' || c == '\t';
    let plain = raw
        .bytes()
        .all(|byte| byte.is_ascii_graphic() || byte == b' ' || byte == b'\t')
        && !raw.starts_with(blank)
        && !raw.ends_with(blank)
        && !(raw.starts_with(SENTINEL_PREFIX) && raw.ends_with(SENTINEL_SUFFIX));
    let text = match plain {
        true => raw.to_owned(),
        false => format!("{SENTINEL_PREFIX}{}{SENTINEL_SUFFIX}", BASE64.encode(raw)),
    };
    HeaderValue::try_from(text).ok()
}

/// The arguments a tool's `inputSchema` marks for mirroring, or why the
/// marks disqualify the tool: each must name a header token no other mark
/// names, sit on an integer, string or boolean property, and be reached
/// through `properties` alone.
fn param_headers(schema: &Value) -> Result<Vec<ParamHeader>, String> {
    let mut headers = Vec::new();
    collect_param_headers(schema, &mut Vec::new(), &mut headers)?;
    if marks(schema) != headers.len() {
        return Err(UNREACHABLE_HEADER.into());
    }
    let mut names = HashSet::new();
    if let Some(duplicate) = headers.iter().find(|header| !names.insert(&header.name)) {
        return Err(format!("{DUPLICATE_HEADER} {}", duplicate.name));
    }
    Ok(headers)
}

fn collect_param_headers(
    schema: &Value,
    path: &mut Vec<String>,
    headers: &mut Vec<ParamHeader>,
) -> Result<(), String> {
    let Some(properties) = schema.get(PROPERTIES_KEY).and_then(Value::as_object) else {
        return Ok(());
    };
    for (key, property) in properties {
        path.push(key.clone());
        if let Some(mark) = property.get(X_MCP_HEADER) {
            headers.push(param_header(mark, property, path)?);
        }
        collect_param_headers(property, path, headers)?;
        path.pop();
    }
    Ok(())
}

fn param_header(mark: &Value, property: &Value, path: &[String]) -> Result<ParamHeader, String> {
    let name = mark
        .as_str()
        .filter(|name| !name.is_empty() && name.bytes().all(is_token_byte))
        .ok_or_else(|| format!("{INVALID_HEADER_NAME} {mark}"))?;
    if !header_type(&property[TYPE_KEY]) {
        return Err(format!("{NOT_PRIMITIVE} {}", path.join(".")));
    }
    let name = HeaderName::try_from(format!("{PARAM_HEADER_PREFIX}{name}"))
        .map_err(|error| error.to_string())?;
    Ok(ParamHeader {
        name,
        path: path.to_vec(),
    })
}

fn is_token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || TOKEN_SYMBOLS.contains(&byte)
}

/// An integer, string or boolean, optionally nullable.
fn header_type(kind: &Value) -> bool {
    let mut kinds = match kind {
        Value::Array(kinds) => kinds.iter().filter(|kind| *kind != NULL_TYPE).collect(),
        kind => vec![kind],
    }
    .into_iter();
    matches!(
        (kinds.next().and_then(Value::as_str), kinds.next()),
        (Some(kind), None) if HEADER_TYPES.contains(&kind)
    )
}

/// Every `x-mcp-header` in `schema`, wherever it sits. The keys of a
/// `properties` map name properties, so one called `x-mcp-header` is no mark.
fn marks(schema: &Value) -> usize {
    match schema {
        Value::Object(fields) => fields
            .iter()
            .map(|(key, value)| match (key.as_str(), value) {
                (X_MCP_HEADER, _) => 1,
                (PROPERTIES_KEY, Value::Object(properties)) => properties.values().map(marks).sum(),
                _ => marks(value),
            })
            .sum(),
        Value::Array(items) => items.iter().map(marks).sum(),
        _ => 0,
    }
}

/// Server-sent events, one line at a time, so a message is handled the
/// moment its event ends rather than when the stream does. The event id and
/// `retry:` outlive one stream, since a reconnect resumes from them.
#[derive(Default)]
struct SseParser {
    data: String,
    last_event_id: Option<String>,
    retry: Option<Duration>,
}

impl SseParser {
    /// The data of the event `line` ends, if it ends one.
    fn line(&mut self, line: &str) -> Option<String> {
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            return self.finish();
        }
        if line.starts_with(SSE_COMMENT) {
            return None;
        }
        let (field, value) = line
            .split_once(SSE_COMMENT)
            .map_or((line, ""), |(field, value)| {
                (field, value.strip_prefix(' ').unwrap_or(value))
            });
        match field {
            SSE_DATA => {
                self.data.push_str(value);
                self.data.push('\n');
            }
            SSE_ID => self.last_event_id = Some(value.to_owned()),
            SSE_RETRY => {
                if let Ok(millis) = value.parse() {
                    self.retry = Some(Duration::from_millis(millis));
                }
            }
            _ => {}
        }
        None
    }

    /// The pending event, for a stream that ended without the blank line.
    fn finish(&mut self) -> Option<String> {
        let mut data = std::mem::take(&mut self.data);
        data.pop()?;
        Some(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use test_case::test_case;

    use caudra_storage::StateDir;
    use caudra_storage::auth::{McpAuthData, McpServerName, OAuthTokens, save_mcp_auth};
    use std::collections::BTreeMap;
    use std::io::{BufRead, BufReader as StdBufReader, Read, Write};
    use std::net::{Ipv4Addr, TcpListener, TcpStream};
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc;
    use std::thread;

    use crate::mcp::McpToolMeta;
    use crate::mcp::auth_source::TokenLender;
    use crate::mcp::era::{self, ProtocolEra};
    use crate::mcp::inbound::{ListKind, NOTIFICATIONS_KEY};
    use crate::mcp::protocol::{
        DISCOVER_METHOD, LATEST_PROTOCOL_VERSION, LEGACY_PROTOCOL_VERSION, ListCapability,
        META_KEY, PROTOCOL_VERSION_META, SUBSCRIPTION_ID_META, TOOLS_LIST_CHANGED_FILTER,
    };
    use crate::mcp::transport::{call_tool, list_tools};

    const UNREACHABLE: &str = "http://127.0.0.1:1/mcp";
    const NOTIFICATION: &str =
        "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"params\":{}}\n\n";
    const REQUEST_ID: u64 = 7;
    const RESPONSE_EVENT: &str =
        "data: {\"jsonrpc\":\"2.0\",\"id\":7,\"result\":{\"ok\":true}}\n\n";
    const STALE_RESPONSE_EVENT: &str =
        "data: {\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{\"stale\":true}}\n\n";
    const NULL_ID_ERROR_EVENT: &str = "data: {\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32700,\"message\":\"parse error\"}}\n\n";
    const SSE_NO_RESULT_NO_ERROR: &str = "data: {\"jsonrpc\":\"2.0\",\"id\":7}\n\n";
    const SSE_SAME_ID_REQUEST: &str =
        "data: {\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"vendor/x\"}\n\n";
    const JSON_NULL_ID_ERROR: &str =
        r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"parse error"}}"#;
    const JSON_ERROR_RESPONSE: &str =
        r#"{"jsonrpc":"2.0","id":7,"error":{"code":-32601,"message":"method not found"}}"#;
    const JSON_FOREIGN_ERROR: &str =
        r#"{"jsonrpc":"2.0","id":3,"error":{"code":-32601,"message":"method not found"}}"#;
    const JSON_NOTIFICATION: &str =
        r#"{"jsonrpc":"2.0","method":"notifications/progress","params":{}}"#;
    const JSON_PING_REQUEST: &str = r#"{"jsonrpc":"2.0","id":99,"method":"ping"}"#;
    const JSON_NO_RESULT_NO_ERROR: &str = r#"{"jsonrpc":"2.0","id":7}"#;
    const JSON_NULL_ERROR_WITH_RESULT: &str =
        r#"{"jsonrpc":"2.0","id":7,"result":{"ok":true},"error":null}"#;
    const JSON_NULL_ERROR_NO_RESULT: &str = r#"{"jsonrpc":"2.0","id":7,"error":null}"#;
    const NEGOTIATED_VERSION: &str = "2025-03-26";
    const OLD_BEARER: &str = "Bearer old-token";
    const NEW_BEARER: &str = "Bearer new-token";
    const ROTATED_TOKENS: &str =
        r#"{"access_token":"new-token","refresh_token":"r2","expires_in":3600}"#;
    const INVALID_GRANT: &str = r#"{"error":"invalid_grant"}"#;
    const LENT_TOKEN: &str = "lent-token";
    const RENEWED_TOKEN: &str = "renewed-token";
    const LENDER_REFUSED: &str = "the hub ended the lease";
    const LENT_HEADER: &str = "x-lent-key";
    const LENT_BINDING: &str = "srv/lent-definition";
    const SENT_UNLENT: &str = "a request went out for a lend that does not stand";
    const SHOWN_LENT_SECRET: &str = "a lent server's error showed what it was sent";
    const ECHO: &str = "{echo}";
    const ECHO_ID: &str = "{id}";
    const LENT_ECHO_RPC_ERROR: &str = r#"{"jsonrpc":"2.0","id":{id},"error":{"code":-31999,"message":"{echo}","data":{"sent":"{echo}"}}}"#;
    const LENT_ECHO_BODY: &str = "the server was sent {echo}";
    const HIDDEN_HOST: &str = "hidden-host-canary.invalid";
    const HIDDEN_PATH: &str = "/hidden-path-canary";
    const URL_MARK: &str = "hub-mark";
    /// A port nothing listens on.
    const UNREACHABLE_PORT: &str = "1";
    const SHOWN_HIDDEN_URL: &str = "an error showed the URL the hub hides";
    const SESSION: &str = "s1";
    const RENEWED_SESSION: &str = "s2";
    const EVENT_ID: &str = "42";
    const RETRY_MS: u64 = 10;
    const LIST_CHANGED: &str = r#"{"jsonrpc":"2.0","method":"notifications/tools/list_changed"}"#;
    const GET: &str = "GET";
    const POST: &str = "POST";
    const DELETE: &str = "DELETE";
    /// A name no resolver answers, so only a pin can connect it.
    const UNRESOLVABLE_HOST: &str = "mcp.pinned.invalid";
    /// How long the fake server waits for the client to do its part, so a
    /// broken client fails the test instead of hanging it.
    const CLIENT_WAIT: Duration = Duration::from_secs(5);
    /// What a long-lived stream sends while idle. A client learns its peer
    /// dropped the stream only when the next bytes arrive.
    const KEEPALIVE: &[u8] = b": keepalive\n\n";
    const KEEPALIVE_INTERVAL: Duration = Duration::from_millis(20);

    fn rpc_ok(id: u64) -> String {
        format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{{"ok":true}}}}"#)
    }

    struct Req {
        method: String,
        path: String,
        auth: Option<String>,
        protocol: Option<String>,
        session: Option<String>,
        last_event_id: Option<String>,
        headers: HashMap<String, String>,
        body: Value,
    }

    impl Req {
        fn id(&self) -> u64 {
            self.body["id"].as_u64().unwrap_or_default()
        }

        fn header(&self, name: &str) -> Option<&str> {
            self.headers.get(name).map(String::as_str)
        }
    }

    fn read_request(stream: &TcpStream) -> Option<Req> {
        let mut reader = StdBufReader::new(stream.try_clone().ok()?);
        let mut line = String::new();
        reader.read_line(&mut line).ok()?;
        let mut parts = line.split_whitespace();
        let mut req = Req {
            method: parts.next()?.to_owned(),
            path: parts.next()?.to_owned(),
            auth: None,
            protocol: None,
            session: None,
            last_event_id: None,
            headers: HashMap::new(),
            body: Value::Null,
        };
        let mut content_length = 0;
        loop {
            let mut header = String::new();
            if reader.read_line(&mut header).is_err() || header.trim().is_empty() {
                break;
            }
            let Some((name, value)) = header.split_once(':') else {
                continue;
            };
            let value = value.trim().to_owned();
            let name = name.to_ascii_lowercase();
            match name.as_str() {
                "authorization" => req.auth = Some(value.clone()),
                "content-length" => content_length = value.parse().unwrap_or(0),
                PROTOCOL_HEADER => req.protocol = Some(value.clone()),
                SESSION_HEADER => req.session = Some(value.clone()),
                LAST_EVENT_ID_HEADER => req.last_event_id = Some(value.clone()),
                _ => {}
            }
            req.headers.insert(name, value);
        }
        let mut body = vec![0; content_length];
        reader.read_exact(&mut body).ok()?;
        req.body = serde_json::from_slice(&body).unwrap_or_default();
        Some(req)
    }

    fn respond(mut stream: TcpStream, status: u16, headers: &[(&str, &str)], body: &str) {
        let content_type = if body.starts_with(SSE_DATA) || body.starts_with(SSE_ID) {
            CT_SSE
        } else {
            CT_JSON
        };
        let extra: String = headers
            .iter()
            .map(|(name, value)| format!("{name}: {value}\r\n"))
            .collect();
        let response = format!(
            "HTTP/1.1 {status} X\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n{body}",
            body.len(),
        );
        let _ = stream.write_all(response.as_bytes());
    }

    /// Opens an SSE response that stays open until the handler returns.
    fn open_events(stream: &mut TcpStream) {
        let head =
            format!("HTTP/1.1 200 OK\r\nContent-Type: {CT_SSE}\r\nConnection: close\r\n\r\n");
        let _ = stream.write_all(head.as_bytes());
    }

    fn send_event(stream: &mut TcpStream, message: &Value) {
        let _ = stream.write_all(format!("{SSE_DATA}: {message}\n\n").as_bytes());
    }

    /// One thread per connection, so a response held open does not stall
    /// the request that completes it.
    fn spawn_raw<F>(make_handler: impl FnOnce(String) -> F) -> String
    where
        F: Fn(Req, TcpStream) + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let handler = Arc::new(make_handler(base.clone()));
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                let handler = Arc::clone(&handler);
                thread::spawn(move || {
                    if let Some(req) = read_request(&stream) {
                        handler(req, stream);
                    }
                });
            }
        });
        base
    }

    fn spawn_server<F>(make_handler: impl FnOnce(String) -> F) -> String
    where
        F: Fn(&Req) -> (u16, String) + Send + Sync + 'static,
    {
        spawn_raw(|base| {
            let handler = make_handler(base);
            move |req: Req, stream: TcpStream| {
                let (status, body) = handler(&req);
                respond(stream, status, &[], &body);
            }
        })
    }

    fn srv() -> McpServerName {
        McpServerName::new("srv").unwrap()
    }

    fn stored_auth(server_url: &str, access: &str, refresh: &str) -> McpAuthData {
        McpAuthData {
            server_url: server_url.to_string(),
            tokens: Some(OAuthTokens {
                access: access.to_string(),
                refresh: refresh.to_string(),
                expires: 0,
                refresh_expires: None,
                account_id: None,
            }),
            client_id: "cid".to_string(),
            client_secret: None,
            client_secret_expires_at: None,
            redirect_uri: None,
            token_endpoint: None,
            issuer: None,
            sign_in: None,
        }
    }

    fn transport_with(
        url: &str,
        headers: HashMap<String, String>,
        storage: Option<StateDir>,
    ) -> HttpTransport {
        HttpTransport::new(
            "srv",
            url,
            &headers,
            &[],
            CLIENT_WAIT,
            storage.map(AuthSource::Stored),
        )
        .unwrap()
    }

    fn send(transport: &HttpTransport, method: &str) -> Result<Value, McpError> {
        smol::block_on(transport.send_request(method, None, &CallScope::none()))
    }

    fn oauth_routes(base: &str, req: &Req) -> Option<(u16, String)> {
        if req.path.contains("oauth-protected-resource") {
            return Some((
                200,
                format!(r#"{{"authorization_servers":["{base}"],"resource":"{base}/mcp"}}"#),
            ));
        }

        if req.path.contains("oauth-authorization-server")
            || req.path.contains("openid-configuration")
        {
            return Some((
                200,
                format!(
                    r#"{{"authorization_endpoint":"{base}/authorize","token_endpoint":"{base}/token","code_challenge_methods_supported":["S256"]}}"#
                ),
            ));
        }

        if req.path == "/token" {
            return Some((
                200,
                r#"{"access_token":"new-token","expires_in":3600}"#.into(),
            ));
        }

        None
    }

    fn sse_messages(input: &str) -> Vec<Value> {
        let mut parser = SseParser::default();
        let mut events: Vec<String> = input
            .split_inclusive('\n')
            .filter_map(|line| parser.line(line))
            .collect();
        events.extend(parser.finish());
        events
            .iter()
            .filter_map(|data| serde_json::from_str(data).ok())
            .collect()
    }

    #[test_case("data: {\"id\":1}\n\n",                                      &[json!({"id":1})]                  ; "single_event")]
    #[test_case("data: {\"id\":1}\n\ndata: {\"id\":2}\n\n",                  &[json!({"id":1}), json!({"id":2})] ; "multiple_events")]
    #[test_case("data: {\"id\":1,\ndata:  \"result\":{}}\n\n",               &[json!({"id":1, "result":{}})]     ; "multiline_data")]
    #[test_case(": comment\ndata: {\"id\":1}\n\n",                           &[json!({"id":1})]                  ; "ignores_comments")]
    #[test_case("event: message\nid: 42\nretry: 5000\ndata: {\"id\":1}\n\n", &[json!({"id":1})]                  ; "ignores_non_data_fields")]
    #[test_case("",                                                          &[]                                 ; "empty_body")]
    #[test_case("event: ping\n\n",                                           &[]                                 ; "no_data_field")]
    #[test_case("data: not json\n\ndata: {\"id\":1}\n\n",                    &[json!({"id":1})]                  ; "malformed_json_skipped")]
    #[test_case("data: {\"id\":1}",                                          &[json!({"id":1})]                  ; "no_trailing_newline")]
    #[test_case("data:{\"id\":1}\n\n",                                       &[json!({"id":1})]                  ; "no_space_after_colon")]
    #[test_case("data: {\"id\":1}\r\n\r\n",                                  &[json!({"id":1})]                  ; "crlf_lines")]
    fn parse_sse(input: &str, expected: &[Value]) {
        assert_eq!(sse_messages(input), expected);
    }

    #[test]
    fn sse_keeps_the_event_id_and_retry_for_a_reconnect() {
        let mut parser = SseParser::default();
        for line in [
            "id: 42\n",
            "retry: 5000\n",
            "retry: soon\n",
            "data: {}\n",
            "\n",
        ] {
            parser.line(line);
        }
        assert_eq!(parser.last_event_id.as_deref(), Some(EVENT_ID));
        assert_eq!(parser.retry, Some(Duration::from_millis(5000)));
    }

    enum Expected {
        Ok(Value),
        Invalid,
        Rpc(i64),
        Lost,
    }

    fn receive(body: &str, sse: bool) -> Result<Value, McpError> {
        let transport = transport_with(UNREACHABLE, HashMap::new(), None);
        let scope = CallScope::none();
        let tracked = transport.shared.inbound.track(REQUEST_ID, &scope);
        smol::block_on(
            transport
                .shared
                .receive(body.as_bytes(), sse, REQUEST_ID, tracked.route()),
        )
    }

    fn assert_received(result: Result<Value, McpError>, expected: Expected) {
        match expected {
            Expected::Ok(value) => assert_eq!(result.unwrap(), value),
            Expected::Invalid => assert!(
                matches!(result, Err(McpError::InvalidResponse { .. })),
                "{result:?}"
            ),
            Expected::Rpc(code) => assert!(
                matches!(result, Err(McpError::RpcError { code: got, .. }) if got == code),
                "{result:?}"
            ),
            Expected::Lost => assert!(
                matches!(result, Err(McpError::ConnectionLost { .. })),
                "{result:?}"
            ),
        }
    }

    #[test_case(&format!("{NOTIFICATION}{RESPONSE_EVENT}"),         Expected::Ok(json!({"ok": true})) ; "skips_interleaved_notifications")]
    #[test_case(&format!("{STALE_RESPONSE_EVENT}{RESPONSE_EVENT}"), Expected::Ok(json!({"ok": true})) ; "skips_stale_response_ids")]
    #[test_case(&format!("{SSE_SAME_ID_REQUEST}{RESPONSE_EVENT}"),  Expected::Ok(json!({"ok": true})) ; "a_request_reusing_the_id_is_no_response")]
    #[test_case(NULL_ID_ERROR_EVENT,                                Expected::Rpc(-32700)             ; "unattributed_error_is_the_calls")]
    #[test_case(NOTIFICATION,                                       Expected::Lost                    ; "stream_ending_early_is_lost")]
    #[test_case(SSE_NO_RESULT_NO_ERROR,                             Expected::Invalid                 ; "no_result_no_error_rejected")]
    fn sse_response_matching(body: &str, expected: Expected) {
        assert_received(receive(body, true), expected);
    }

    #[test_case(&rpc_ok(7),                                          Expected::Ok(json!({"ok": true})) ; "matching_id_result")]
    #[test_case(&rpc_ok(3),                                          Expected::Invalid                 ; "wrong_id_rejected")]
    #[test_case(JSON_NULL_ID_ERROR,                                  Expected::Rpc(-32700)             ; "null_id_error_accepted")]
    #[test_case(JSON_ERROR_RESPONSE,                                 Expected::Rpc(-32601)             ; "matching_id_error")]
    #[test_case(JSON_FOREIGN_ERROR,                                  Expected::Invalid                 ; "foreign_id_error_rejected")]
    #[test_case(JSON_NOTIFICATION,                                   Expected::Invalid                 ; "notification_rejected")]
    #[test_case("not json",                                          Expected::Invalid                 ; "malformed_rejected")]
    #[test_case(JSON_NO_RESULT_NO_ERROR,                             Expected::Invalid                 ; "matching_id_no_result_no_error")]
    #[test_case(JSON_NULL_ERROR_WITH_RESULT,                         Expected::Ok(json!({"ok": true})) ; "null_error_next_to_result_accepted")]
    #[test_case(JSON_NULL_ERROR_NO_RESULT,                           Expected::Invalid                 ; "null_error_without_result_rejected")]
    #[test_case(&format!("[{JSON_NOTIFICATION},{}]", rpc_ok(7)),     Expected::Ok(json!({"ok": true})) ; "batch_skips_leading_notification")]
    #[test_case(&format!("[{JSON_PING_REQUEST},{}]", rpc_ok(7)),     Expected::Ok(json!({"ok": true})) ; "batch_skips_ping_request")]
    #[test_case(&format!("[{},{}]", rpc_ok(3), rpc_ok(7)),           Expected::Ok(json!({"ok": true})) ; "batch_skips_stale_ids")]
    #[test_case(&format!("[{JSON_NOTIFICATION}]"),                   Expected::Invalid                 ; "batch_notification_only_rejected")]
    #[test_case(&format!("[{JSON_FOREIGN_ERROR},{}]", rpc_ok(7)),    Expected::Ok(json!({"ok": true})) ; "batch_foreign_error_skipped")]
    #[test_case(&format!("[{JSON_NULL_ID_ERROR},{}]", rpc_ok(7)),    Expected::Rpc(-32700)             ; "batch_null_id_error_wins")]
    #[test_case("[]",                                                Expected::Invalid                 ; "batch_empty_rejected")]
    fn json_response_matching(body: &str, expected: Expected) {
        assert_received(receive(body, false), expected);
    }

    #[test]
    fn build_request_applies_all_headers() {
        let headers = HashMap::from([("x-custom".to_string(), "yes".to_string())]);
        let transport = transport_with(UNREACHABLE, headers, None);
        let negotiated = Negotiated {
            session_id: Some(SESSION.to_string()),
            protocol_version: Some(NEGOTIATED_VERSION.to_string()),
        };

        let req = transport
            .shared
            .build_request(
                Method::POST,
                Vec::new(),
                &negotiated,
                Some(&Credential::Own(OLD_BEARER.into())),
                &[],
            )
            .unwrap();

        let headers = req.headers();
        assert_eq!(headers.get(SESSION_HEADER).unwrap(), SESSION);
        assert_eq!(headers.get(PROTOCOL_HEADER).unwrap(), NEGOTIATED_VERSION);
        assert_eq!(headers.get(AUTHORIZATION).unwrap(), OLD_BEARER);
        assert_eq!(headers.get("x-custom").unwrap(), "yes");
    }

    #[test]
    fn server_negotiated_protocol_version_echoed_after_initialize() {
        let base = spawn_server(|_| {
            move |req: &Req| match req.protocol.as_deref() {
                None => (
                    200,
                    format!(
                        r#"{{"jsonrpc":"2.0","id":1,"result":{{"protocolVersion":"{NEGOTIATED_VERSION}"}}}}"#
                    ),
                ),
                Some(NEGOTIATED_VERSION) => (200, rpc_ok(2)),
                Some(_) => (400, String::new()),
            }
        });

        let transport = transport_with(&format!("{base}/mcp"), HashMap::new(), None);
        send(&transport, INITIALIZE_METHOD).unwrap();

        let result = send(&transport, TOOLS_LIST_METHOD).unwrap();
        assert_eq!(result, json!({"ok": true}));
    }

    #[test]
    fn refreshes_token_and_retries_on_401() {
        let tmp = tempfile::tempdir().unwrap();
        let storage = StateDir::from_path(tmp.path().to_path_buf());

        let base = spawn_server(|base| {
            move |req: &Req| {
                if let Some(resp) = oauth_routes(&base, req) {
                    return resp;
                }
                if req.auth.as_deref() == Some(NEW_BEARER) {
                    (200, rpc_ok(1))
                } else {
                    (401, String::new())
                }
            }
        });

        let url = format!("{base}/mcp");
        save_mcp_auth(&storage, &srv(), &stored_auth(&url, "old-token", "r1")).unwrap();

        let transport = transport_with(&url, HashMap::new(), Some(storage.clone()));
        let result = send(&transport, TOOLS_LIST_METHOD).unwrap();
        assert_eq!(result, json!({"ok": true}));

        let saved = load_mcp_auth(&storage, &srv(), &url).unwrap();
        let tokens = saved.tokens.unwrap();
        assert_eq!(tokens.access, "new-token");
        assert_eq!(tokens.refresh, "r1");
    }

    /// Home Assistant's `/api/mcp` answers 401 to a user who is not an
    /// administrator, whatever the token. A fresh token that is still turned
    /// away is a refusal, not a reason to sign in again.
    #[test]
    fn a_fresh_token_still_turned_away_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let storage = StateDir::from_path(tmp.path().to_path_buf());
        let base = spawn_server(|base| {
            move |req: &Req| oauth_routes(&base, req).unwrap_or((401, String::new()))
        });
        let url = format!("{base}/mcp");
        save_mcp_auth(&storage, &srv(), &stored_auth(&url, "old-token", "r1")).unwrap();

        let transport = transport_with(&url, HashMap::new(), Some(storage));
        let err = send(&transport, TOOLS_LIST_METHOD).unwrap_err();

        assert!(matches!(err, McpError::Refused { .. }), "{err:?}");
    }

    #[test]
    fn unauthorized_without_storage_fails_without_retry() {
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);
        let base = spawn_server(move |_| {
            move |_req: &Req| {
                hits_srv.fetch_add(1, Ordering::SeqCst);
                (401, String::new())
            }
        });

        let transport = transport_with(&format!("{base}/mcp"), HashMap::new(), None);
        let err = send(&transport, TOOLS_LIST_METHOD).unwrap_err();
        assert!(matches!(err, McpError::HttpError { status: 401, .. }));
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_pinned_name_connects_to_the_vetted_address() {
        let base = spawn_server(|_| move |req: &Req| (200, rpc_ok(req.id())));
        let port = base.rsplit(':').next().unwrap();
        let url = format!("http://{UNRESOLVABLE_HOST}:{port}/mcp");
        let vetted = [IpAddr::from(Ipv4Addr::LOCALHOST)];
        let transport =
            HttpTransport::new("srv", &url, &HashMap::new(), &vetted, CLIENT_WAIT, None).unwrap();
        let result = send(&transport, TOOLS_LIST_METHOD).unwrap();
        assert_eq!(result, json!({"ok": true}));
    }

    #[test]
    fn config_authorization_header_is_sent() {
        let base = spawn_server(|_| {
            move |req: &Req| {
                if req.auth.as_deref() == Some(OLD_BEARER) {
                    (200, rpc_ok(1))
                } else {
                    (401, String::new())
                }
            }
        });

        let headers = HashMap::from([("Authorization".to_string(), OLD_BEARER.to_string())]);
        let transport = transport_with(&format!("{base}/mcp"), headers, None);
        let result = send(&transport, TOOLS_LIST_METHOD).unwrap();
        assert_eq!(result, json!({"ok": true}));
    }

    #[test]
    fn stored_token_injected_at_startup() {
        let tmp = tempfile::tempdir().unwrap();
        let storage = StateDir::from_path(tmp.path().to_path_buf());

        let base = spawn_server(|_| {
            move |req: &Req| {
                if req.auth.as_deref() == Some(OLD_BEARER) {
                    (200, rpc_ok(1))
                } else {
                    (401, String::new())
                }
            }
        });
        let url = format!("{base}/mcp");
        save_mcp_auth(&storage, &srv(), &stored_auth(&url, "old-token", "r1")).unwrap();

        let transport = transport_with(&url, HashMap::new(), Some(storage));
        let result = send(&transport, TOOLS_LIST_METHOD).unwrap();
        assert_eq!(result, json!({"ok": true}));
    }

    /// Two transports on one state directory, as a TUI and a server would
    /// be, both turned away with the old token: the token lock lets one spend
    /// the rotating refresh token, and the other takes what it stored. Both
    /// old-token requests are held until each arrived, so neither holder
    /// starts out with the rotated token.
    #[test]
    fn two_holders_spend_a_rotating_refresh_token_once() {
        let tmp = tempfile::tempdir().unwrap();
        let storage = StateDir::from_path(tmp.path().to_path_buf());
        let refreshes = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&refreshes);
        let (arrived_tx, arrived) = flume::unbounded();
        let (release, released) = flume::unbounded();
        let base = spawn_server(move |base| {
            move |req: &Req| {
                if req.path == "/token" {
                    return match counted.fetch_add(1, Ordering::SeqCst) {
                        0 => (200, ROTATED_TOKENS.into()),
                        _ => (400, INVALID_GRANT.into()),
                    };
                }
                if let Some(resp) = oauth_routes(&base, req) {
                    return resp;
                }
                match req.auth.as_deref() {
                    Some(NEW_BEARER) => (200, rpc_ok(req.id())),
                    Some(OLD_BEARER) => {
                        arrived_tx.send(()).unwrap();
                        released.recv_timeout(CLIENT_WAIT).unwrap();
                        (401, String::new())
                    }
                    _ => (401, String::new()),
                }
            }
        });
        let url = format!("{base}/mcp");
        save_mcp_auth(&storage, &srv(), &stored_auth(&url, "old-token", "r1")).unwrap();

        let holders: Vec<_> = (0..2)
            .map(|_| {
                let transport = transport_with(&url, HashMap::new(), Some(storage.clone()));
                thread::spawn(move || send(&transport, TOOLS_LIST_METHOD))
            })
            .collect();
        for _ in 0..holders.len() {
            arrived.recv_timeout(CLIENT_WAIT).unwrap();
        }
        for _ in 0..holders.len() {
            release.send(()).unwrap();
        }
        for holder in holders {
            assert_eq!(holder.join().unwrap().unwrap(), json!({"ok": true}));
        }

        assert_eq!(refreshes.load(Ordering::SeqCst), 1);
        let saved = load_mcp_auth(&storage, &srv(), &url).unwrap();
        assert_eq!(saved.tokens.unwrap().refresh, "r2");
    }

    struct FakeLender {
        current: SyncMutex<Result<LentMcpCredential, LentMcpRefusal>>,
        renewed: Result<LentMcpCredential, LentMcpRefusal>,
        rejected: SyncMutex<Vec<LentMcpCredential>>,
        revocation: Revocation,
    }

    impl TokenLender for FakeLender {
        fn lend(
            &self,
            rejected: Option<&LentMcpCredential>,
        ) -> Result<Option<LentMcpCredential>, LentMcpRefusal> {
            let Some(rejected) = rejected else {
                return lock(&self.current).clone().map(Some);
            };
            lock(&self.rejected).push(rejected.clone());
            self.renewed.clone().map(Some)
        }
    }

    fn lent_bearer(token: &str) -> LentMcpCredential {
        LentMcpCredential::Bearer(token.into())
    }

    fn lent_headers(value: &str) -> LentMcpCredential {
        LentMcpCredential::Headers(BTreeMap::from([(LENT_HEADER.into(), value.into())]))
    }

    fn lent_transport(
        url: &str,
        headers: HashMap<String, String>,
        renewed: Option<&'static str>,
    ) -> (Result<HttpTransport, McpError>, Arc<FakeLender>) {
        lending(
            url,
            headers,
            Ok(lent_bearer(LENT_TOKEN)),
            renewed
                .map(lent_bearer)
                .ok_or_else(|| LentMcpRefusal::Refused(LENDER_REFUSED.into())),
        )
    }

    fn lending(
        url: &str,
        headers: HashMap<String, String>,
        current: Result<LentMcpCredential, LentMcpRefusal>,
        renewed: Result<LentMcpCredential, LentMcpRefusal>,
    ) -> (Result<HttpTransport, McpError>, Arc<FakeLender>) {
        let lender = Arc::new(FakeLender {
            current: SyncMutex::new(current),
            renewed,
            rejected: SyncMutex::default(),
            revocation: Revocation::new(LENT_BINDING, LentMcpAuth::OAuth, None),
        });
        let source = AuthSource::Lent(
            Arc::clone(&lender) as Arc<dyn TokenLender>,
            lender.revocation.clone(),
        );
        let transport = HttpTransport::new("srv", url, &headers, &[], CLIENT_WAIT, Some(source));
        (transport, lender)
    }

    /// A lent token is renewed once per request: a renewed token the server
    /// still turns away, or a lender that will not renew, leaves the server
    /// refused rather than asked again.
    #[test_case(Some(RENEWED_TOKEN), true,  true,  2 ; "renewed_token_accepted")]
    #[test_case(Some(RENEWED_TOKEN), false, false, 2 ; "renewed_token_turned_away")]
    #[test_case(None,                true,  false, 1 ; "lender_refuses")]
    fn a_lent_token_is_renewed_once_on_401(
        renewed: Option<&'static str>,
        server_takes_renewed: bool,
        succeeds: bool,
        requests: usize,
    ) {
        let hits = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&hits);
        let base = spawn_server(move |_| {
            move |req: &Req| {
                counted.fetch_add(1, Ordering::SeqCst);
                let renewed = format!("Bearer {RENEWED_TOKEN}");
                match req.auth.as_deref() {
                    Some(auth) if server_takes_renewed && auth == renewed => {
                        (200, rpc_ok(req.id()))
                    }
                    _ => (401, String::new()),
                }
            }
        });
        let (transport, lender) = lent_transport(&format!("{base}/mcp"), HashMap::new(), renewed);

        let result = send(&transport.unwrap(), TOOLS_LIST_METHOD);

        match result {
            Ok(value) => assert!(succeeds, "{value}"),
            Err(error) => {
                assert!(!succeeds);
                assert!(matches!(error, McpError::Refused { .. }), "{error:?}");
            }
        }
        assert_eq!(hits.load(Ordering::SeqCst), requests);
        assert_eq!(*lock(&lender.rejected), [lent_bearer(LENT_TOKEN)]);
    }

    /// Lent header values go out as the server's own headers, marked
    /// sensitive, and a 401 renews them once, naming the values turned away.
    #[test_case(true,  true  ; "renewed_values_accepted")]
    #[test_case(false, false ; "renewed_values_turned_away")]
    fn lent_headers_are_sent_and_renewed_once_on_401(server_takes_renewed: bool, succeeds: bool) {
        let seen = Arc::new(SyncMutex::new(Vec::new()));
        let saw = Arc::clone(&seen);
        let base = spawn_server(move |_| {
            move |req: &Req| {
                let value = req.headers.get(LENT_HEADER).cloned();
                lock(&saw).push(value.clone());
                match value.as_deref() {
                    Some(RENEWED_TOKEN) if server_takes_renewed => (200, rpc_ok(req.id())),
                    _ => (401, String::new()),
                }
            }
        });
        let (transport, lender) = lending(
            &format!("{base}/mcp"),
            HashMap::new(),
            Ok(lent_headers(LENT_TOKEN)),
            Ok(lent_headers(RENEWED_TOKEN)),
        );
        let transport = transport.unwrap();
        let negotiated = Negotiated::default();
        let built = transport
            .shared
            .build_request(
                Method::POST,
                Vec::new(),
                &negotiated,
                Some(&Credential::Lent(lent_headers(LENT_TOKEN))),
                &[],
            )
            .unwrap();

        let result = send(&transport, TOOLS_LIST_METHOD);

        assert_eq!(result.is_ok(), succeeds, "{result:?}");
        assert!(built.headers()[LENT_HEADER].is_sensitive());
        assert_eq!(
            *lock(&seen),
            [Some(LENT_TOKEN.to_owned()), Some(RENEWED_TOKEN.to_owned())]
        );
        assert_eq!(*lock(&lender.rejected), [lent_headers(LENT_TOKEN)]);
    }

    /// A lender whose hub is signed out of the server refuses it for good
    /// with a status that says so, rather than as a sign-in the server
    /// turned away.
    #[test]
    fn a_hub_signed_out_of_a_lent_server_refuses_it_as_signed_out() {
        let base = spawn_server(|_| |_req: &Req| (401, String::new()));
        let (transport, _) = lending(
            &format!("{base}/mcp"),
            HashMap::new(),
            Ok(lent_bearer(LENT_TOKEN)),
            Err(LentMcpRefusal::SignedOut),
        );
        let transport = transport.unwrap();
        let refusals = transport.shared.inbound.refusals();

        let result = send(&transport, TOOLS_LIST_METHOD);

        let Err(error @ McpError::HubSignedOut { .. }) = result else {
            panic!("expected the hub signed out, got {result:?}");
        };
        assert_eq!(
            refusals.try_recv(),
            Ok(McpServerStatus::Failed(error.to_string()))
        );
    }

    #[test]
    fn a_lent_server_takes_no_configured_authorization() {
        let headers = HashMap::from([("authorization".to_string(), OLD_BEARER.to_string())]);
        let (transport, _) = lent_transport(UNREACHABLE, headers, None);

        let Err(McpError::StartFailed { reason, .. }) = transport else {
            panic!("a lent server with its own Authorization header started");
        };
        assert_eq!(reason, LENT_WITH_AUTHORIZATION);
    }

    enum Lend {
        Refused,
        SignedOut,
        Withdrawn,
    }

    /// Nothing goes out for a lend the hub refuses or took back, even to a
    /// server that answers anyone.
    #[test_case(Lend::Refused ; "refused")]
    #[test_case(Lend::SignedOut ; "signed_out")]
    #[test_case(Lend::Withdrawn ; "withdrawn")]
    fn a_lend_that_does_not_stand_sends_nothing(lend: Lend) {
        let hits = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&hits);
        let base = spawn_server(move |_| {
            move |req: &Req| {
                counted.fetch_add(1, Ordering::SeqCst);
                (200, rpc_ok(req.id()))
            }
        });
        let current = match lend {
            Lend::Refused => Err(LentMcpRefusal::Refused(LENDER_REFUSED.into())),
            Lend::SignedOut => Err(LentMcpRefusal::SignedOut),
            Lend::Withdrawn => Ok(lent_bearer(LENT_TOKEN)),
        };
        let (transport, lender) = lending(
            &format!("{base}/mcp"),
            HashMap::new(),
            current,
            Ok(lent_bearer(RENEWED_TOKEN)),
        );
        if let Lend::Withdrawn = lend {
            lender.revocation.revoke();
        }

        let result = send(&transport.unwrap(), TOOLS_LIST_METHOD);

        let refused = match lend {
            Lend::Refused => matches!(result, Err(McpError::HubUnlent { .. })),
            Lend::SignedOut => matches!(result, Err(McpError::HubSignedOut { .. })),
            Lend::Withdrawn => matches!(result, Err(McpError::Withdrawn { .. })),
        };
        assert!(refused, "{result:?}");
        assert_eq!(hits.load(Ordering::SeqCst), 0, "{SENT_UNLENT}");
    }

    /// The lender is asked before every request, so a request carries what
    /// the hub lends now rather than what it lent when the transport began.
    #[test]
    fn a_lent_credential_is_asked_for_before_every_request() {
        let seen = Arc::new(SyncMutex::new(Vec::new()));
        let saw = Arc::clone(&seen);
        let base = spawn_server(move |_| {
            move |req: &Req| {
                lock(&saw).push(req.auth.clone());
                (200, rpc_ok(req.id()))
            }
        });
        let (transport, lender) = lending(
            &format!("{base}/mcp"),
            HashMap::new(),
            Ok(lent_bearer(LENT_TOKEN)),
            Err(LentMcpRefusal::Refused(LENDER_REFUSED.into())),
        );
        let transport = transport.unwrap();

        send(&transport, TOOLS_LIST_METHOD).unwrap();
        *lock(&lender.current) = Ok(lent_bearer(RENEWED_TOKEN));
        send(&transport, TOOLS_LIST_METHOD).unwrap();

        assert_eq!(
            *lock(&seen),
            [
                Some(format!("Bearer {LENT_TOKEN}")),
                Some(format!("Bearer {RENEWED_TOKEN}"))
            ]
        );
    }

    /// Ending a lent server's session sends a DELETE with what the hub
    /// lends, unless the lend was taken back: then the session ends here
    /// alone.
    #[test_case(false, &[POST, DELETE] ; "standing_lend_deletes_the_session")]
    #[test_case(true,  &[POST]         ; "withdrawn_lend_sends_no_delete")]
    fn a_withdrawn_lend_ends_its_session_without_a_request(withdrawn: bool, sent: &[&str]) {
        let seen = Arc::new(SyncMutex::new(Vec::new()));
        let saw = Arc::clone(&seen);
        let base = spawn_raw(move |_| {
            move |req: Req, stream: TcpStream| {
                lock(&saw).push(req.method.clone());
                respond(stream, 200, &[(SESSION_HEADER, SESSION)], &rpc_ok(req.id()));
            }
        });
        let (transport, lender) = lending(
            &format!("{base}/mcp"),
            HashMap::new(),
            Ok(lent_bearer(LENT_TOKEN)),
            Err(LentMcpRefusal::Refused(LENDER_REFUSED.into())),
        );
        let transport = transport.unwrap();
        send(&transport, INITIALIZE_METHOD).unwrap();
        if withdrawn {
            lender.revocation.revoke();
        }

        smol::block_on(transport.shutdown());

        assert_eq!(*lock(&seen), sent, "{SENT_UNLENT}");
    }

    /// A server lent with a sign-in can echo what it was sent: its error
    /// keeps the status and a known code, never its words.
    #[test_case(200, LENT_ECHO_RPC_ERROR, Some(INTERNAL_ERROR) ; "rpc_error")]
    #[test_case(500, LENT_ECHO_BODY,      None                 ; "http_error")]
    #[test_case(200, LENT_ECHO_BODY,      None                 ; "invalid_response")]
    fn a_lent_server_error_shows_nothing_it_was_sent(
        status: u16,
        answer: &'static str,
        shown_code: Option<i64>,
    ) {
        let base = spawn_server(move |_| {
            move |req: &Req| {
                let auth = req.auth.clone().unwrap_or_default();
                let body = answer
                    .replace(ECHO_ID, &req.id().to_string())
                    .replace(ECHO, &auth);
                (status, body)
            }
        });
        let (transport, _) = lending(
            &format!("{base}/mcp"),
            HashMap::new(),
            Ok(lent_bearer(LENT_TOKEN)),
            Err(LentMcpRefusal::Refused(LENDER_REFUSED.into())),
        );

        let error = send(&transport.unwrap(), TOOLS_LIST_METHOD).unwrap_err();

        let shown = format!("{error} {error:?}");
        assert!(!shown.contains(LENT_TOKEN), "{SHOWN_LENT_SECRET}");
        let code = match error {
            McpError::RpcError { code, .. } => Some(code),
            _ => None,
        };
        assert_eq!(code, shown_code);
    }

    /// What a server at a hidden URL answers, each echoing where it was
    /// sent.
    #[derive(Clone, Copy)]
    enum HiddenAnswer {
        NotFound,
        Challenge,
        RpcError,
        Invalid,
        Unreachable,
    }

    /// A lender of a keyless server whose URL the hub hides.
    struct KeylessLender;

    impl TokenLender for KeylessLender {
        fn lend(
            &self,
            _: Option<&LentMcpCredential>,
        ) -> Result<Option<LentMcpCredential>, LentMcpRefusal> {
            Ok(None)
        }
    }

    /// A keyless server the hub lends at a URL it hides never has its
    /// answer, the challenge it signs in with, or the transport's words
    /// show its host or path, whichever the server echoes.
    #[test_case(HiddenAnswer::NotFound ; "not_found")]
    #[test_case(HiddenAnswer::Challenge ; "sign_in_challenge")]
    #[test_case(HiddenAnswer::RpcError ; "rpc_error")]
    #[test_case(HiddenAnswer::Invalid ; "invalid_response")]
    #[test_case(HiddenAnswer::Unreachable ; "unreachable")]
    fn a_hidden_url_never_shows_in_an_error(answer: HiddenAnswer) {
        let base = spawn_raw(move |_| {
            move |req: Req, stream: TcpStream| {
                let echoed = format!("http://{HIDDEN_HOST}{}", req.path);
                match answer {
                    HiddenAnswer::NotFound => respond(stream, 404, &[], &echoed),
                    HiddenAnswer::Challenge => respond(
                        stream,
                        401,
                        &[(
                            WWW_AUTHENTICATE_HEADER,
                            &format!("Bearer resource_metadata=\"{echoed}\""),
                        )],
                        "",
                    ),
                    HiddenAnswer::RpcError => respond(
                        stream,
                        200,
                        &[],
                        &LENT_ECHO_RPC_ERROR
                            .replace(ECHO_ID, &req.id().to_string())
                            .replace(ECHO, &echoed),
                    ),
                    HiddenAnswer::Invalid | HiddenAnswer::Unreachable => {
                        respond(stream, 200, &[], &echoed)
                    }
                }
            }
        });
        let port = match answer {
            HiddenAnswer::Unreachable => UNREACHABLE_PORT.to_owned(),
            _ => Url::parse(&base).unwrap().port().unwrap().to_string(),
        };
        let url = format!("http://{HIDDEN_HOST}:{port}{HIDDEN_PATH}");
        let source = AuthSource::Lent(
            Arc::new(KeylessLender) as Arc<dyn TokenLender>,
            Revocation::new(LENT_BINDING, LentMcpAuth::None, Some(URL_MARK)),
        );
        let transport = HttpTransport::new(
            "srv",
            &url,
            &HashMap::new(),
            &[IpAddr::from(Ipv4Addr::LOCALHOST)],
            CLIENT_WAIT,
            Some(source),
        )
        .unwrap();

        let error = send(&transport, TOOLS_LIST_METHOD).unwrap_err();

        let shown = format!("{error} {error:?}");
        for canary in [HIDDEN_HOST, HIDDEN_PATH] {
            assert!(!shown.contains(canary), "{SHOWN_HIDDEN_URL}: {shown}");
        }
    }

    enum LentSend {
        Notification,
        Stream,
    }

    /// A notification and the GET stream renew a lent token once, as a
    /// request does, and a renewed token still turned away refuses the
    /// server, which the manager hears.
    #[test_case(LentSend::Notification ; "notification")]
    #[test_case(LentSend::Stream ; "get_stream")]
    fn every_send_renews_a_lent_token_once(sent: LentSend) {
        let hits = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&hits);
        let base = spawn_server(move |_| {
            move |_req: &Req| {
                counted.fetch_add(1, Ordering::SeqCst);
                (401, String::new())
            }
        });
        let (transport, lender) =
            lent_transport(&format!("{base}/mcp"), HashMap::new(), Some(RENEWED_TOKEN));
        let transport = transport.unwrap();
        let refusals = transport.shared.inbound.refusals();

        let result = smol::block_on(async {
            match sent {
                LentSend::Notification => {
                    transport
                        .send_notification(INITIALIZED_NOTIFICATION, None)
                        .await
                }
                LentSend::Stream => transport.shared.open_stream(None).await.map(drop),
            }
        });

        assert!(
            matches!(result, Err(McpError::Refused { .. })),
            "{result:?}"
        );
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        assert_eq!(*lock(&lender.rejected), [lent_bearer(LENT_TOKEN)]);
        assert!(refusals.try_recv().is_ok());
    }

    /// The call's stream carries a `ping` that reuses the call's own id, and
    /// holds the call's response back until the ping's reply was POSTed.
    #[test]
    fn a_server_request_on_a_call_stream_is_answered_by_post() {
        let (replies_tx, replies_rx) = mpsc::channel::<Value>();
        let replies_rx = SyncMutex::new(replies_rx);
        let base = spawn_raw(move |_| {
            move |req: Req, mut stream: TcpStream| {
                if req.body.get("method").is_none() {
                    let _ = replies_tx.send(req.body);
                    return respond(stream, 202, &[], "");
                }
                open_events(&mut stream);
                send_event(
                    &mut stream,
                    &json!({"jsonrpc": "2.0", "id": req.id(), "method": "ping"}),
                );
                let reply = lock(&replies_rx)
                    .recv_timeout(CLIENT_WAIT)
                    .unwrap_or_default();
                send_event(
                    &mut stream,
                    &json!({"jsonrpc": "2.0", "id": req.id(), "result": {"reply": reply}}),
                );
            }
        });

        let transport = transport_with(&format!("{base}/mcp"), HashMap::new(), None);
        let result = send(&transport, TOOLS_CALL_METHOD).unwrap();
        assert_eq!(
            result["reply"],
            json!({"jsonrpc": "2.0", "id": 1, "result": {}})
        );
    }

    #[test]
    fn a_lost_session_is_initialized_again() {
        let initializations = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&initializations);
        let base = spawn_raw(move |_| {
            move |req: Req, stream: TcpStream| match req.body["method"].as_str() {
                Some(INITIALIZE_METHOD) => {
                    let session = match counted.fetch_add(1, Ordering::SeqCst) {
                        0 => SESSION,
                        _ => RENEWED_SESSION,
                    };
                    respond(stream, 200, &[(SESSION_HEADER, session)], &rpc_ok(req.id()));
                }
                Some(INITIALIZED_NOTIFICATION) => respond(stream, 202, &[], ""),
                _ if req.session.as_deref() == Some(RENEWED_SESSION) => {
                    respond(stream, 200, &[], &rpc_ok(req.id()));
                }
                _ => respond(stream, 404, &[], ""),
            }
        });

        let transport = transport_with(&format!("{base}/mcp"), HashMap::new(), None);
        send(&transport, INITIALIZE_METHOD).unwrap();
        let result = send(&transport, TOOLS_LIST_METHOD).unwrap();

        assert_eq!(result, json!({"ok": true}));
        assert_eq!(initializations.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_404_without_a_session_is_an_error() {
        let base = spawn_server(|_| move |_req: &Req| (404, String::new()));
        let transport = transport_with(&format!("{base}/mcp"), HashMap::new(), None);
        let err = send(&transport, TOOLS_LIST_METHOD).unwrap_err();
        assert!(matches!(err, McpError::HttpError { status: 404, .. }));
    }

    #[test]
    fn the_get_stream_delivers_list_changes_and_resumes_from_the_last_event() {
        let (resumed_tx, resumed_rx) = mpsc::channel();
        let base = spawn_raw(move |_| {
            move |req: Req, stream: TcpStream| {
                if req.method != GET {
                    return respond(stream, 202, &[], "");
                }
                match req.last_event_id {
                    None => respond(
                        stream,
                        200,
                        &[],
                        &format!(
                            "{SSE_ID}: {EVENT_ID}\n{SSE_RETRY}: {RETRY_MS}\n{SSE_DATA}: {LIST_CHANGED}\n\n"
                        ),
                    ),
                    Some(id) => {
                        let _ = resumed_tx.send(id);
                        respond(stream, 405, &[], "");
                    }
                }
            }
        });

        let transport = transport_with(&format!("{base}/mcp"), HashMap::new(), None);
        let changes = transport.shared.inbound.list_changes();
        transport.listen(&ServerCapabilities::default());

        assert_eq!(changes.recv_timeout(CLIENT_WAIT), Ok(ListKind::Tools));
        assert_eq!(
            resumed_rx.recv_timeout(CLIENT_WAIT).as_deref(),
            Ok(EVENT_ID)
        );
    }

    const MODERN_DISCOVER: &str = r#""result":{"resultType":"complete","supportedVersions":["2026-07-28"],"capabilities":{"tools":{}},"_meta":{"io.modelcontextprotocol/serverInfo":{"name":"home-assistant","version":"2026.10"}}}"#;
    const LEGACY_INITIALIZE: &str = r#""result":{"protocolVersion":"2025-11-25","capabilities":{"tools":{}},"serverInfo":{"name":"executor","version":"1.29"}}"#;
    const UNSUPPORTED_WITH_OURS: &str = r#""error":{"code":-32022,"message":"Unsupported protocol version","data":{"supported":["2026-07-28"],"requested":"2026-07-28"}}"#;
    const UNSUPPORTED_WITHOUT_OURS: &str = r#""error":{"code":-32022,"message":"Unsupported protocol version","data":{"supported":["2025-11-25"],"requested":"2026-07-28"}}"#;
    const METHOD_NOT_FOUND_REPLY: &str = r#""error":{"code":-32601,"message":"Method not found"}"#;
    const HEADER_MISMATCH_REPLY: &str = r#""error":{"code":-32020,"message":"Header mismatch"}"#;
    const DONE_REPLY: &str = r#""result":{"content":[{"type":"text","text":"done"}]}"#;
    const DONE: &str = "done";
    const MARKED_TOOL: &str = "query";
    const BROKEN_TOOL: &str = "broken";
    const REGION: &str = "us-west1";
    const REGION_HEADER: &str = "mcp-param-region";
    const NON_ASCII: &str = "Hello, 世界";
    const NON_ASCII_ENCODED: &str = "=?base64?SGVsbG8sIOS4lueVjA==?=";

    fn rpc_reply(id: u64, reply: &str) -> String {
        format!(r#"{{"jsonrpc":"2.0","id":{id},{reply}}}"#)
    }

    fn modern(transport: &HttpTransport) {
        transport.shared.inbound.set_era(ProtocolEra::Modern {
            version: LATEST_PROTOCOL_VERSION,
        });
    }

    enum Era {
        Modern,
        Legacy,
        Refused,
    }

    #[test_case(200, MODERN_DISCOVER, Era::Modern, 1 ; "discover_result")]
    #[test_case(400, "", Era::Legacy, 1 ; "bad_request_with_an_empty_body")]
    #[test_case(400, UNSUPPORTED_WITH_OURS, Era::Modern, 2 ; "bad_request_with_a_modern_error")]
    #[test_case(400, UNSUPPORTED_WITHOUT_OURS, Era::Legacy, 1 ; "bad_request_without_our_version")]
    #[test_case(404, METHOD_NOT_FOUND_REPLY, Era::Legacy, 1 ; "not_found_with_method_not_found")]
    #[test_case(200, METHOD_NOT_FOUND_REPLY, Era::Legacy, 1 ; "ok_with_method_not_found")]
    #[test_case(401, "", Era::Refused, 1 ; "unauthorized")]
    fn http_selects_the_era_from_the_probe(
        status: u16,
        reply: &'static str,
        era: Era,
        discovers: usize,
    ) {
        let (probes_tx, probes) = mpsc::channel::<Req>();
        let answered = AtomicUsize::new(0);
        let base = spawn_raw(move |_| {
            move |req: Req, stream: TcpStream| match req.body["method"].as_str() {
                Some(DISCOVER_METHOD) => {
                    let (status, reply) = match answered.fetch_add(1, Ordering::SeqCst) {
                        0 => (status, reply),
                        _ => (200, MODERN_DISCOVER),
                    };
                    let body = match reply {
                        "" => String::new(),
                        reply => rpc_reply(req.id(), reply),
                    };
                    let _ = probes_tx.send(req);
                    respond(stream, status, &[], &body);
                }
                Some(INITIALIZE_METHOD) => respond(
                    stream,
                    200,
                    &[(SESSION_HEADER, SESSION)],
                    &rpc_reply(req.id(), LEGACY_INITIALIZE),
                ),
                _ => respond(stream, 202, &[], ""),
            }
        });

        let transport = transport_with(&format!("{base}/mcp"), HashMap::new(), None);
        let connected = smol::block_on(era::connect(&transport, CLIENT_WAIT));
        let probes: Vec<Req> = probes.try_iter().collect();
        assert_eq!(probes.len(), discovers);
        for probe in &probes {
            assert_eq!(probe.header(PROTOCOL_HEADER), Some(LATEST_PROTOCOL_VERSION));
            assert_eq!(probe.header(METHOD_HEADER), Some(DISCOVER_METHOD));
            assert_eq!(probe.session, None);
            assert_eq!(
                probe.body["params"][META_KEY][PROTOCOL_VERSION_META],
                LATEST_PROTOCOL_VERSION
            );
        }
        match era {
            Era::Modern => {
                assert_eq!(connected.unwrap().protocol_version, LATEST_PROTOCOL_VERSION);
                assert_eq!(transport.era().modern(), Some(LATEST_PROTOCOL_VERSION));
            }
            Era::Legacy => {
                assert_eq!(connected.unwrap().protocol_version, LEGACY_PROTOCOL_VERSION);
                assert_eq!(transport.era().modern(), None);
            }
            Era::Refused => assert!(
                matches!(connected, Err(McpError::HttpError { status: 401, .. })),
                "{connected:?}"
            ),
        }
    }

    #[test_case(TOOLS_CALL_METHOD, json!({"name": "get_weather"}), Some("get_weather") ; "tools_call")]
    #[test_case(PROMPTS_GET_METHOD, json!({"name": "café"}), Some("=?base64?Y2Fmw6k=?=") ; "prompts_get_encoded")]
    #[test_case(RESOURCES_READ_METHOD, json!({"uri": "file:///projects/a b.json"}), Some("file:///projects/a b.json") ; "resources_read")]
    #[test_case(TOOLS_LIST_METHOD, json!({"name": "get_weather"}), None ; "tools_list")]
    #[test_case(LISTEN_METHOD, Value::Null, None ; "listen")]
    fn modern_headers_mirror_the_body(method: &str, params: Value, name: Option<&str>) {
        let transport = transport_with(UNREACHABLE, HashMap::new(), None);
        let headers: HeaderMap = transport
            .shared
            .mirrored(LATEST_PROTOCOL_VERSION, method, Some(&params))
            .into_iter()
            .collect();
        assert_eq!(
            header(&headers, PROTOCOL_HEADER),
            Some(LATEST_PROTOCOL_VERSION)
        );
        assert_eq!(header(&headers, METHOD_HEADER), Some(method));
        assert_eq!(header(&headers, NAME_HEADER), name);
    }

    #[test_case("us-west1", "us-west1" ; "plain")]
    #[test_case(NON_ASCII, NON_ASCII_ENCODED ; "non_ascii")]
    #[test_case(" padded ", "=?base64?IHBhZGRlZCA=?=" ; "surrounding_spaces")]
    #[test_case("\tlead", "=?base64?CWxlYWQ=?=" ; "leading_tab")]
    #[test_case("line1\nline2", "=?base64?bGluZTEKbGluZTI=?=" ; "newline")]
    #[test_case("=?base64?literal?=", "=?base64?PT9iYXNlNjQ/bGl0ZXJhbD89?=" ; "looks_like_the_sentinel")]
    #[test_case("a\tb c", "a\tb c" ; "inner_tab_and_space")]
    #[test_case("", "" ; "empty")]
    fn header_values_take_the_sentinel_when_plain_ascii_cannot_carry_them(
        raw: &str,
        expected: &str,
    ) {
        assert_eq!(header_value(raw).unwrap(), expected);
    }

    #[test_case(json!({"properties": {"region": {"type": "string", "x-mcp-header": "Region"}}}), Some(1) ; "string")]
    #[test_case(json!({"properties": {"target": {"type": "object", "properties": {"zone": {"type": "integer", "x-mcp-header": "Zone"}, "dry": {"type": "boolean", "x-mcp-header": "Dry-Run"}}}}}), Some(2) ; "nested_through_properties")]
    #[test_case(json!({"properties": {"region": {"type": ["string", "null"], "x-mcp-header": "Region"}}}), Some(1) ; "nullable")]
    #[test_case(json!({"properties": {"x-mcp-header": {"type": "string"}}}), Some(0) ; "a_property_named_like_the_mark")]
    #[test_case(json!({"properties": {"region": {"type": "string", "x-mcp-header": ""}}}), None ; "empty_name")]
    #[test_case(json!({"properties": {"region": {"type": "string", "x-mcp-header": "Re gion"}}}), None ; "not_a_token")]
    #[test_case(json!({"properties": {"region": {"type": "string", "x-mcp-header": "Region\r\nX: 1"}}}), None ; "control_characters")]
    #[test_case(json!({"properties": {"region": {"type": "string", "x-mcp-header": 7}}}), None ; "not_a_string")]
    #[test_case(json!({"properties": {"ratio": {"type": "number", "x-mcp-header": "Ratio"}}}), None ; "number")]
    #[test_case(json!({"properties": {"tags": {"type": "object", "x-mcp-header": "Tags"}}}), None ; "object")]
    #[test_case(json!({"properties": {"either": {"type": ["string", "integer"], "x-mcp-header": "Either"}}}), None ; "two_types")]
    #[test_case(json!({"properties": {"a": {"type": "string", "x-mcp-header": "Region"}, "b": {"type": "string", "x-mcp-header": "region"}}}), None ; "duplicate_ignoring_case")]
    #[test_case(json!({"properties": {"list": {"type": "array", "items": {"type": "string", "x-mcp-header": "Item"}}}}), None ; "under_items")]
    #[test_case(json!({"properties": {"choice": {"anyOf": [{"type": "string", "x-mcp-header": "Choice"}]}}}), None ; "under_any_of")]
    #[test_case(json!({"$defs": {"r": {"type": "string", "x-mcp-header": "Region"}}, "properties": {"region": {"$ref": "#/$defs/r"}}}), None ; "behind_a_ref")]
    fn x_mcp_header_marks_are_checked(schema: Value, marks: Option<usize>) {
        assert_eq!(
            param_headers(&schema).map(|headers| headers.len()).ok(),
            marks
        );
    }

    #[test_case(json!({"target": {"region": REGION}}), Some(REGION) ; "string")]
    #[test_case(json!({"target": {"region": NON_ASCII}}), Some(NON_ASCII_ENCODED) ; "encoded_string")]
    #[test_case(json!({"target": {"region": -7}}), Some("-7") ; "integer")]
    #[test_case(json!({"target": {"region": false}}), Some("false") ; "boolean")]
    #[test_case(json!({"target": {"region": null}}), None ; "null")]
    #[test_case(json!({"target": {}}), None ; "absent")]
    fn marked_arguments_are_mirrored_at_their_path(arguments: Value, expected: Option<&str>) {
        let param = ParamHeader {
            name: HeaderName::from_static(REGION_HEADER),
            path: vec!["target".into(), "region".into()],
        };
        let mirrored = param.mirror(&arguments);
        assert_eq!(
            mirrored.as_ref().map(|(_, value)| value.to_str().unwrap()),
            expected
        );
        assert!(mirrored.is_none_or(|(name, _)| name == param.name));
    }

    fn tools_page(id: u64, marked: bool) -> String {
        let mut region = json!({"type": "string"});
        if marked {
            region[X_MCP_HEADER] = json!("Region");
        }
        let broken = json!({"type": "object", "properties": {"ratio": {"type": "number", X_MCP_HEADER: "Ratio"}}});
        json!({"jsonrpc": "2.0", "id": id, "result": {"tools": [
            {"name": MARKED_TOOL, "inputSchema": {"type": "object", "properties": {"region": region}}},
            {"name": BROKEN_TOOL, "inputSchema": broken},
        ]}})
        .to_string()
    }

    /// The first listing leaves the region unmarked, so the first call
    /// misses the header the server wants; the second listing marks it.
    #[test]
    fn a_header_mismatch_lists_again_and_the_retry_mirrors_the_marked_argument() {
        let (calls_tx, calls) = mpsc::channel::<Req>();
        let listings = AtomicUsize::new(0);
        let base = spawn_raw(move |_| {
            move |req: Req, stream: TcpStream| match req.body["method"].as_str() {
                Some(TOOLS_LIST_METHOD) => {
                    let marked = listings.fetch_add(1, Ordering::SeqCst) > 0;
                    respond(stream, 200, &[], &tools_page(req.id(), marked));
                }
                Some(TOOLS_CALL_METHOD) => {
                    let (status, reply) = match req.header(REGION_HEADER) {
                        Some(REGION) => (200, DONE_REPLY),
                        _ => (400, HEADER_MISMATCH_REPLY),
                    };
                    let body = rpc_reply(req.id(), reply);
                    let _ = calls_tx.send(req);
                    respond(stream, status, &[], &body);
                }
                _ => respond(stream, 202, &[], ""),
            }
        });

        let transport = transport_with(&format!("{base}/mcp"), HashMap::new(), None);
        modern(&transport);
        let tools = smol::block_on(list_tools(&transport)).unwrap();
        let names: Vec<&str> = tools.iter().map(|tool| tool.name.as_str()).collect();
        assert_eq!(names, [MARKED_TOOL]);
        let output = smol::block_on(call_tool(
            &transport,
            MARKED_TOOL,
            &McpToolMeta::default(),
            None,
            &json!({"region": REGION}),
            &CallScope::none(),
        ))
        .unwrap();
        assert_eq!(output.model_text(), DONE);

        let calls: Vec<Req> = calls.try_iter().collect();
        let [missed, mirrored] = calls.as_slice() else {
            panic!("two calls expected, got {}", calls.len());
        };
        assert_eq!(missed.header(REGION_HEADER), None);
        assert_eq!(mirrored.header(REGION_HEADER), Some(REGION));
        assert_ne!(missed.id(), mirrored.id());
        for call in [missed, mirrored] {
            assert_eq!(call.header(NAME_HEADER), Some(MARKED_TOOL));
            assert_eq!(call.header(METHOD_HEADER), Some(TOOLS_CALL_METHOD));
            assert_eq!(call.session, None);
        }
    }

    #[test]
    fn a_modern_subscription_is_a_post_stream_closed_on_shutdown() {
        let (listens_tx, listens) = mpsc::channel::<Req>();
        let (closed_tx, closed) = mpsc::channel::<()>();
        let base = spawn_raw(move |_| {
            move |req: Req, mut stream: TcpStream| {
                if req.body["method"] != LISTEN_METHOD {
                    return respond(stream, 202, &[], "");
                }
                let id = req.id();
                let _ = listens_tx.send(req);
                open_events(&mut stream);
                send_event(
                    &mut stream,
                    &json!({"jsonrpc": "2.0", "method": "notifications/subscriptions/acknowledged", "params": {META_KEY: {SUBSCRIPTION_ID_META: id}, NOTIFICATIONS_KEY: {TOOLS_LIST_CHANGED_FILTER: true}}}),
                );
                send_event(
                    &mut stream,
                    &json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed", "params": {META_KEY: {SUBSCRIPTION_ID_META: id}}}),
                );
                let opened = Instant::now();
                while opened.elapsed() < CLIENT_WAIT {
                    if stream.write_all(KEEPALIVE).is_err() {
                        let _ = closed_tx.send(());
                        return;
                    }
                    thread::sleep(KEEPALIVE_INTERVAL);
                }
            }
        });

        let transport = transport_with(&format!("{base}/mcp"), HashMap::new(), None);
        modern(&transport);
        let changes = transport.shared.inbound.list_changes();
        transport.listen(&ServerCapabilities {
            tools: Some(ListCapability { list_changed: true }),
            prompts: Some(ListCapability::default()),
            ..ServerCapabilities::default()
        });

        assert_eq!(changes.recv_timeout(CLIENT_WAIT), Ok(ListKind::Tools));
        assert_eq!(
            transport.shared.inbound.granted(),
            HashSet::from([ListKind::Tools])
        );
        let listen = listens.recv_timeout(CLIENT_WAIT).unwrap();
        assert_eq!(
            listen.body["params"][NOTIFICATIONS_KEY],
            json!({TOOLS_LIST_CHANGED_FILTER: true})
        );
        assert_eq!(listen.header(METHOD_HEADER), Some(LISTEN_METHOD));
        assert_eq!(listen.session, None);
        assert!(closed.try_recv().is_err(), "the stream ended early");
        smol::block_on(transport.shutdown());
        assert_eq!(closed.recv_timeout(CLIENT_WAIT), Ok(()));
    }
}
