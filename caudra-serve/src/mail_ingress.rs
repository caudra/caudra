use std::sync::Arc;

use axum::body::{Body, Bytes, to_bytes};
use axum::extract::{Request, State};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Extension, Json, Router};
use caudra_agent::peers::hub::{
    ExternalSender, MailRouter, REQUEST_CONFLICT, REQUEST_IN_FLIGHT, SqliteMailStore,
};
use caudra_agent::peers::mail::SenderNode;
use caudra_agent::peers::script::{APP_LABEL_PREFIX, parse_label};
use caudra_agent::peers::topics::{parse_topic, pattern_matches};
use caudra_agent::peers::{STATUS_UNKNOWN, parse_handle_address};
use caudra_storage::StateDir;
use caudra_storage::id::MailTokenId;
use caudra_storage::mail_ingress::{
    IngressRequest, IngressToken, IngressTokens, Reservation, ScopeKind, SecretHash, TokenPolicy,
};
use caudra_storage::messages::check_request_key;
use caudra_storage::private_file::PrivateFile;
use caudra_storage::sessions::{SessionDatabase, SessionError};
use caudra_storage::spaces::{GENERAL, ItemKind};
use hmac::{Hmac, KeyInit, Mac};
use http::header::{AUTHORIZATION, CONTENT_TYPE, RETRY_AFTER};
use http::{HeaderMap, StatusCode};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;

use crate::auth::{is_token, require_ingress_origin};
use crate::inbox::SpentBudgets;
use crate::link::now_ms;
use crate::mail_stream::{self, MAX_EVENT_STREAMS};
use crate::routes::AppState;

const TEXT_LIMIT: usize = 32 * 1024;
pub(crate) const BODY_LIMIT: usize = TEXT_LIMIT + 8 * 1024;
pub(crate) const SEND_PATH: &str = "/mail/send";
pub(crate) const PUBLISH_PATH: &str = "/mail/publish";
const BEARER_PREFIX: &str = "Bearer ";
const JSON_CONTENT_TYPE: &str = "application/json";
const DIGEST_BYTES: usize = 32;
const MINUTE_SECONDS: u64 = 60;
const SIGNATURE_HEADER: &str = "x-caudra-signature";
const SIGNATURE_PREFIX: &str = "sha256=";
const KEY_DIRECTORY: &str = "serve/mail-keys";
const KEY_LIMIT: usize = 128;
const DAY_SECONDS: u64 = 24 * 60 * 60;
const UNAUTHORIZED: &str = "unauthorized";
pub(crate) const OUT_OF_SCOPE: &str = "out_of_scope";
const INVALID_REQUEST: &str = "invalid_request";
const STALE: &str = "stale_timestamp";
const MISMATCH: &str = "request_id_conflict";
const IN_FLIGHT: &str = "request_in_flight";
const RATE_LIMITED: &str = "rate_limited";
const DAILY_MESSAGES: &str = "daily_messages";
const DAILY_BYTES: &str = "daily_bytes";
pub(crate) const UNAVAILABLE: &str = "mail_unavailable";
const NOT_FOUND: &str = "token_not_found";
/// Appended only for a quiet request, so the digests of earlier requests stay the same.
const QUIET_MARK: u8 = 2;

pub(crate) struct MailIngress {
    pub(crate) state: StateDir,
    pub(crate) router: MailRouter<SqliteMailStore>,
    pub(crate) node: SenderNode,
    pub(crate) budgets: Arc<SpentBudgets>,
    /// A slot for each mail event stream open.
    pub(crate) event_streams: Arc<Semaphore>,
}

pub(crate) fn service(state: &AppState) -> Result<Arc<MailIngress>, MailError> {
    state.mail.clone().ok_or_else(MailError::unavailable)
}

impl MailIngress {
    pub(crate) fn new(
        state: StateDir,
        router: MailRouter<SqliteMailStore>,
        node: SenderNode,
        budgets: Arc<SpentBudgets>,
    ) -> Self {
        Self {
            state,
            router,
            node,
            budgets,
            event_streams: Arc::new(Semaphore::new(MAX_EVENT_STREAMS)),
        }
    }

    pub(crate) async fn database<T: Send + 'static>(
        &self,
        action: impl FnOnce(&mut IngressTokens) -> Result<T, SessionError> + Send + 'static,
    ) -> Result<T, MailError> {
        let state = self.state.clone();
        tokio::task::spawn_blocking(move || action(&mut IngressTokens::open(&state)?))
            .await
            .map_err(MailError::internal)?
            .map_err(MailError::internal)
    }

    pub(crate) fn key_file(&self, id: &MailTokenId) -> Result<PrivateFile, MailError> {
        PrivateFile::new(
            self.state
                .persistent_path()
                .join(KEY_DIRECTORY)
                .join(id.to_string()),
            KEY_LIMIT,
        )
        .map_err(MailError::internal)
    }

    async fn authenticate(
        &self,
        headers: &HeaderMap,
        body: &[u8],
    ) -> Result<IngressToken, MailError> {
        let bearer = headers
            .get(AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix(BEARER_PREFIX))
            .filter(|value| !value.is_empty())
            .ok_or_else(MailError::unauthorized)?;
        let hash = SecretHash::of(bearer);
        let token = self
            .database(move |tokens| tokens.lookup(&hash))
            .await?
            .ok_or_else(MailError::unauthorized)?;
        if token.signed {
            let file = self.key_file(&token.id)?;
            let key = tokio::task::spawn_blocking(move || file.load())
                .await
                .map_err(MailError::internal)?
                .map_err(|_| MailError::unauthorized())?
                .data
                .ok_or_else(MailError::unauthorized)?;
            if !str::from_utf8(&key).is_ok_and(is_token) {
                return Err(MailError::unauthorized());
            }
            let signature = headers
                .get(SIGNATURE_HEADER)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default();
            verify_signature(&key, body, signature)?;
        }
        Ok(token)
    }

    async fn admit(
        &self,
        token: IngressToken,
        body: Bytes,
        publish: bool,
    ) -> Result<Response, MailError> {
        if token.scopes.kind == ScopeKind::Subscribe {
            return Err(MailError::new(StatusCode::FORBIDDEN, OUT_OF_SCOPE));
        }
        let request: MailRequest =
            serde_json::from_slice(&body).map_err(|_| MailError::bad(INVALID_REQUEST))?;
        let destination = request.destination(publish)?;
        if !allowed(&token, destination, publish) {
            return Err(MailError::new(StatusCode::FORBIDDEN, OUT_OF_SCOPE));
        }
        let label = request.label.as_deref().unwrap_or(&token.label);
        parse_label(label).map_err(|_| MailError::bad(INVALID_REQUEST))?;
        let sender = ExternalSender {
            viewer: Some(token.scopes.space.unwrap_or(GENERAL)),
            label: label.to_owned(),
            token: Some(token.id),
            node: self.node.clone(),
            hold: token.policy != TokenPolicy::Accept,
            app: false,
            quiet: request.quiet,
        };
        let reservation = IngressRequest {
            token: token.id,
            request_id: request.request_id.clone(),
            digest: request.digest(publish),
            bytes: request.text.len() as u64,
        };
        let (now, timestamp) = (now_ms(), request.timestamp_ms);
        let charged = match self
            .database(move |tokens| tokens.reserve(&reservation, now, timestamp))
            .await?
        {
            Reservation::Charged => true,
            Reservation::Earlier => false,
            refused => return Err(reservation_refusal(refused, now)),
        };
        let key = Some(request.request_id.clone());
        let admitted = if publish {
            self.router
                .publish_external(&sender, destination, &request.text, key)
                .await
        } else {
            self.router
                .admit_external(&sender, destination, None, &request.text, key)
                .await
        };
        let (id, request_id) = (token.id, request.request_id);
        let (outcome, stored) = match admitted {
            Ok(receipt) => {
                let result = serde_json::to_string(&receipt.answer).map_err(MailError::internal)?;
                (Ok(json_response(result.clone())), result)
            }
            Err(reason) => (Err(hub_refusal(&reason)), reason),
        };
        // A charge stands once anything may have gone out: always for an
        // earlier attempt's, and for this one's once the hub answered.
        if charged && outcome.is_err() {
            self.database(move |tokens| tokens.release(&id, &request_id))
                .await?;
        } else {
            self.database(move |tokens| tokens.settle(&id, &request_id, &stored))
                .await?;
        }
        outcome
    }
}

impl MailIngress {
    /// Sends `text` from the app `app` to the session `session`, which the app's binding names,
    /// while it holds the messaging name `target`, as the hub admits ingress mail: never held for
    /// the sender, so the recipient's inbound policy holds it or lets it in, and read as mail from
    /// outside the session. Answers how the hub took it, such as `delivered` or `held`, or why it
    /// refused it, as when another session holds `target` now.
    pub(crate) async fn admit_from_app(
        &self,
        app: &str,
        target: &str,
        session: &str,
        text: &str,
    ) -> Result<String, String> {
        let state = self.state.clone();
        let name = app.to_owned();
        let home = tokio::task::spawn_blocking(move || {
            let database = SessionDatabase::open_state(&state).map_err(|e| e.to_string())?;
            database
                .spaces()
                .tree()
                .map(|tree| tree.home(ItemKind::App, &name))
                .map_err(|e| e.to_string())
        })
        .await
        .map_err(|e| e.to_string())??;
        let sender = ExternalSender {
            viewer: Some(home),
            label: format!("{APP_LABEL_PREFIX}{app}"),
            token: None,
            node: self.node.clone(),
            hold: false,
            app: true,
            quiet: false,
        };
        let receipt = self
            .router
            .admit_external(&sender, target, Some(session), text, None)
            .await?;
        Ok(receipt.answer.recipients.first().map_or_else(
            || STATUS_UNKNOWN.to_owned(),
            |recipient| recipient.status.clone(),
        ))
    }
}

/// The refusal the hub answered a request with, by its reason.
fn hub_refusal(reason: &str) -> MailError {
    match reason {
        REQUEST_CONFLICT => MailError::new(StatusCode::CONFLICT, MISMATCH),
        REQUEST_IN_FLIGHT => MailError::new(StatusCode::CONFLICT, IN_FLIGHT),
        crate::messaging::TOPIC_ARCHIVED => {
            MailError::new(StatusCode::CONFLICT, crate::messaging::TOPIC_ARCHIVED)
        }
        _ => MailError::unavailable(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MailRequest {
    alias: Option<String>,
    topic: Option<String>,
    text: String,
    request_id: String,
    timestamp_ms: u64,
    label: Option<String>,
    #[serde(default)]
    quiet: bool,
}

impl MailRequest {
    fn destination(&self, publish: bool) -> Result<&str, MailError> {
        if self.text.trim().is_empty()
            || self.text.len() > TEXT_LIMIT
            || check_request_key(&self.request_id).is_err()
        {
            return Err(MailError::bad(INVALID_REQUEST));
        }
        match (&self.alias, &self.topic, publish) {
            (Some(alias), None, false) if parse_handle_address(alias).is_ok() => Ok(alias),
            (None, Some(topic), true) if parse_topic(topic).is_ok() => Ok(topic),
            _ => Err(MailError::bad(INVALID_REQUEST)),
        }
    }

    /// What makes two requests under one `request_id` the same: the
    /// operation, the destination as written, the text, the label and
    /// whether it is quiet, never the timestamp or how the JSON was written.
    fn digest(&self, publish: bool) -> [u8; DIGEST_BYTES] {
        let mut hash = Sha256::new();
        hash.update([u8::from(publish)]);
        for field in [
            self.alias.as_deref(),
            self.topic.as_deref(),
            Some(self.text.as_str()),
            self.label.as_deref(),
        ] {
            match field {
                Some(value) => {
                    hash.update([1]);
                    hash.update((value.len() as u64).to_le_bytes());
                    hash.update(value);
                }
                None => hash.update([0]),
            }
        }
        if self.quiet {
            hash.update([QUIET_MARK]);
        }
        hash.finalize().into()
    }
}

fn allowed(token: &IngressToken, destination: &str, publish: bool) -> bool {
    if publish {
        token
            .scopes
            .topics
            .iter()
            .any(|pattern| pattern_matches(pattern, destination))
    } else {
        let Ok(handle) = parse_handle_address(destination) else {
            return false;
        };
        token
            .scopes
            .aliases
            .iter()
            .any(|alias| parse_handle_address(alias).is_ok_and(|alias| alias == handle))
    }
}

fn verify_signature(key: &[u8], body: &[u8], signature: &str) -> Result<(), MailError> {
    let hex = signature
        .strip_prefix(SIGNATURE_PREFIX)
        .filter(|hex| hex.len() == DIGEST_BYTES * 2)
        .ok_or_else(MailError::unauthorized)?;
    let mut digest = [0_u8; DIGEST_BYTES];
    for (output, pair) in digest.iter_mut().zip(hex.as_bytes().as_chunks::<2>().0) {
        let digit = |byte: u8| {
            char::from(byte)
                .to_digit(16)
                .ok_or_else(MailError::unauthorized)
        };
        *output = ((digit(pair[0])? << 4) | digit(pair[1])?) as u8;
    }
    let mut mac = Hmac::<Sha256>::new_from_slice(key).map_err(MailError::internal)?;
    mac.update(body);
    mac.verify_slice(&digest)
        .map_err(|_| MailError::unauthorized())
}

/// Why a request was refused before the hub saw it.
fn reservation_refusal(refused: Reservation, now: u64) -> MailError {
    match refused {
        Reservation::Revoked | Reservation::SubscribeOnly => MailError::unauthorized(),
        Reservation::Stale => MailError::bad(STALE),
        Reservation::Mismatch => MailError::new(StatusCode::CONFLICT, MISMATCH),
        Reservation::InFlight => MailError::new(StatusCode::CONFLICT, IN_FLIGHT),
        Reservation::RateLimited => MailError::limited(RATE_LIMITED, MINUTE_SECONDS),
        Reservation::Charged | Reservation::Earlier | Reservation::Full => MailError::unavailable(),
        Reservation::DailyMessages => {
            MailError::limited(DAILY_MESSAGES, DAY_SECONDS - now / 1000 % DAY_SECONDS)
        }
        Reservation::DailyBytes => {
            MailError::limited(DAILY_BYTES, DAY_SECONDS - now / 1000 % DAY_SECONDS)
        }
    }
}

fn json_response(body: String) -> Response {
    ([(CONTENT_TYPE, JSON_CONTENT_TYPE)], body).into_response()
}

#[derive(Debug)]
pub(crate) struct MailError {
    status: StatusCode,
    reason: &'static str,
    /// What the refusal said beyond its reason, such as a policy's words.
    detail: Option<String>,
    retry_after: Option<u64>,
}

impl MailError {
    pub(crate) fn new(status: StatusCode, reason: &'static str) -> Self {
        Self {
            status,
            reason,
            detail: None,
            retry_after: None,
        }
    }
    pub(crate) fn with_detail(self, detail: String) -> Self {
        Self {
            detail: Some(detail),
            ..self
        }
    }
    pub(crate) fn bad(reason: &'static str) -> Self {
        Self::new(StatusCode::BAD_REQUEST, reason)
    }
    fn unauthorized() -> Self {
        Self::new(StatusCode::FORBIDDEN, UNAUTHORIZED)
    }
    pub(crate) fn unavailable() -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, UNAVAILABLE)
    }
    pub(crate) fn not_found() -> Self {
        Self::new(StatusCode::NOT_FOUND, NOT_FOUND)
    }
    pub(crate) fn internal<E>(_: E) -> Self {
        Self::unavailable()
    }
    fn limited(reason: &'static str, retry_after: u64) -> Self {
        Self {
            retry_after: Some(retry_after),
            ..Self::new(StatusCode::TOO_MANY_REQUESTS, reason)
        }
    }
}

impl IntoResponse for MailError {
    fn into_response(self) -> Response {
        let body = match self.detail {
            Some(detail) => json!({"reason": self.reason, "detail": detail}),
            None => json!({"reason": self.reason}),
        };
        let mut response = (self.status, Json(body)).into_response();
        if let Some(retry) = self.retry_after {
            response.headers_mut().insert(RETRY_AFTER, retry.into());
        }
        response
    }
}

pub(crate) fn routes(state: Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route(SEND_PATH, post(send))
        .route(PUBLISH_PATH, post(publish))
        .merge(mail_stream::token_routes())
        .route_layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            authenticate,
        ))
        .route_layer(middleware::from_fn_with_state(
            state,
            require_ingress_origin,
        ))
}

async fn authenticate(
    State(state): State<Arc<AppState>>,
    request: Request,
    next: Next,
) -> Response {
    let (mut parts, body) = request.into_parts();
    let checked = async {
        let mail = service(&state)?;
        let body = to_bytes(body, BODY_LIMIT)
            .await
            .map_err(|_| MailError::new(StatusCode::PAYLOAD_TOO_LARGE, INVALID_REQUEST))?;
        let token = mail.authenticate(&parts.headers, &body).await?;
        parts.extensions.insert(token);
        Ok::<_, MailError>(Request::from_parts(parts, Body::from(body)))
    }
    .await;
    match checked {
        Ok(request) => next.run(request).await,
        Err(error) => error.into_response(),
    }
}

async fn send(
    State(state): State<Arc<AppState>>,
    Extension(token): Extension<IngressToken>,
    body: Bytes,
) -> Result<Response, MailError> {
    deliver(service(&state)?, token, body, false).await
}

async fn publish(
    State(state): State<Arc<AppState>>,
    Extension(token): Extension<IngressToken>,
    body: Bytes,
) -> Result<Response, MailError> {
    deliver(service(&state)?, token, body, true).await
}

async fn deliver(
    mail: Arc<MailIngress>,
    token: IngressToken,
    body: Bytes,
    publish: bool,
) -> Result<Response, MailError> {
    tokio::spawn(async move { mail.admit(token, body, publish).await })
        .await
        .map_err(MailError::internal)?
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::sync::Arc;
    #[cfg(unix)]
    use std::sync::Mutex;
    #[cfg(unix)]
    use std::time::Duration;

    use caudra_agent::AgentMode;
    #[cfg(unix)]
    use caudra_agent::peers::mail::{CommandAnswer, LogChannel, MailCommand};
    use caudra_agent::peers::{PeerDescriptor, PeerHost, STATUS_HELD, STATUS_QUEUED};
    use caudra_config::InboundPolicy;
    use caudra_storage::id::SessionId;
    #[cfg(unix)]
    use caudra_storage::mail_ingress::IngressTokens;
    use caudra_storage::mail_ingress::TIMESTAMP_WINDOW_MS;
    #[cfg(unix)]
    use caudra_storage::messages::{GroupPolicy, WorkFilter};
    use caudra_storage::sessions::{PermissionMode, StoredInboundPolicy, StoredPeerControls};
    #[cfg(unix)]
    use hmac::{Hmac, KeyInit, Mac};
    use http::header::{COOKIE, HOST, ORIGIN, RETRY_AFTER};
    use http::{Method, StatusCode};
    use serde_json::{Value, json};
    #[cfg(unix)]
    use sha2::Sha256;
    use test_case::test_case;
    #[cfg(unix)]
    use tracing::Level;
    #[cfg(unix)]
    use tracing_subscriber::fmt::MakeWriter;

    use super::{
        BODY_LIMIT, DAILY_BYTES, DAILY_MESSAGES, INVALID_REQUEST, MISMATCH, OUT_OF_SCOPE,
        PUBLISH_PATH, RATE_LIMITED, SEND_PATH, STALE, TEXT_LIMIT, UNAUTHORIZED, now_ms,
    };
    #[cfg(unix)]
    use super::{KEY_DIRECTORY, SIGNATURE_HEADER, SIGNATURE_PREFIX};
    #[cfg(unix)]
    use crate::ServeClient;
    #[cfg(unix)]
    use crate::instance::{read_record, record_path};
    use crate::mail_stream::{ACK_PATH, STREAM_PATH};
    use crate::mail_tokens::{COMMAND_PATH, CreatedToken, TOKEN_PATH, TOKENS_PATH};
    #[cfg(unix)]
    use crate::mail_tokens::{ChangeToken, CreateToken, TokenPolicy};
    use crate::sessions::SEARCH_PATH;
    use crate::test_server::{Reply, TestServer, private_dir, self_path};
    use crate::{Access, Messaging};

    const LABEL: &str = "build-bot";
    const ALIAS: &str = "peer_builder";
    const ALIAS_ADDRESS: &str = "@peer_builder";
    const BARE_ALIAS_ADDRESS: &str = "@builder";
    const TOPIC: &str = "ci.completed";
    const PATTERN: &str = "ci.*";
    const TEXT: &str = "build completed";
    const REQUEST: &str = "build-1";
    const SECOND: &str = "build-2";
    #[cfg(unix)]
    const TIMEOUT: Duration = Duration::from_secs(30);
    const FOREIGN: &str = "https://elsewhere.example";
    const API_PREFIX: &str = "/api";
    #[cfg(unix)]
    const PRIVATE_TEXT: &str = "private-ingress-body-never-logged";
    #[cfg(unix)]
    const PRIVATE_MODE: u32 = 0o600;
    #[cfg(unix)]
    const PUBLIC_MODE: u32 = 0o644;
    #[cfg(unix)]
    const MODE_MASK: u32 = 0o777;
    #[cfg(unix)]
    const MOVED_KEY: &str = "moved-key";
    #[cfg(unix)]
    const GROUP: &str = "ci-triage";
    #[cfg(unix)]
    const DEAD_RUN: &str = "a-run-that-died";
    #[cfg(unix)]
    const ROWS: u32 = 10;
    #[cfg(unix)]
    const BOTH_KEYS: &str = "the charge and the hub's key both stay unsettled";

    fn access(host: Option<PeerHost>) -> Access {
        Access {
            messaging: Messaging {
                host,
                config: Default::default(),
            },
            ..Access::default()
        }
    }

    fn specification() -> Value {
        json!({"label": LABEL, "scopes": {"aliases": [ALIAS], "topics": [PATTERN]}})
    }

    fn create(server: &TestServer, change: impl FnOnce(&mut Value)) -> CreatedToken {
        let mut spec = specification();
        change(&mut spec);
        let reply = server.send(Method::POST, TOKENS_PATH, |request| {
            request.bearer_auth(server.device_token()).json(&spec)
        });
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
        serde_json::from_str(&reply.body).unwrap()
    }

    fn payload(publish: bool, destination: &str) -> Value {
        let mut request = json!({"text": TEXT, "request_id": REQUEST, "timestamp_ms": now_ms()});
        request[if publish { "topic" } else { "alias" }] = destination.into();
        request
    }

    fn send(server: &TestServer, token: &CreatedToken, body: &Value, publish: bool) -> Reply {
        server.send(
            Method::POST,
            if publish { PUBLISH_PATH } else { SEND_PATH },
            |request| request.bearer_auth(token.secret.expose()).json(body),
        )
    }

    fn refused(reply: Reply, status: StatusCode, reason: &str) {
        assert_eq!(reply.status, status, "{}", reply.body);
        assert_eq!(
            serde_json::from_str::<Value>(&reply.body).unwrap()["reason"],
            reason
        );
    }

    #[test_case(false, ALIAS, true; "alias_allowed")]
    #[test_case(false, ALIAS_ADDRESS, true; "alias_address_allowed")]
    #[test_case(false, BARE_ALIAS_ADDRESS, true; "bare_alias_address_allowed")]
    #[test_case(false, "other", false; "alias_denied")]
    #[test_case(true, TOPIC, true; "topic_allowed")]
    #[test_case(true, "ci.completed.extra", false; "topic_denied")]
    fn scopes(publish: bool, destination: &str, permitted: bool) {
        let server = TestServer::start_with_access(access(None));
        let token = create(&server, |_| {});
        let reply = send(&server, &token, &payload(publish, destination), publish);
        if permitted {
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        } else {
            refused(reply, StatusCode::FORBIDDEN, OUT_OF_SCOPE);
        }
    }

    #[test_case(false; "bearer")]
    #[test_case(true; "cookie")]
    fn credentials_are_separate(cookie: bool) {
        let server = TestServer::start_with_access(access(None));
        let token = create(&server, |_| {});
        let device = server.device_token();
        for secret in [&device, server.server.auth.secret().expose()] {
            let reply = server.send(Method::POST, PUBLISH_PATH, |request| {
                let request = if cookie {
                    request.header(COOKIE, format!("token={secret}"))
                } else {
                    request.bearer_auth(secret)
                };
                request.json(&payload(true, TOPIC))
            });
            refused(reply, StatusCode::FORBIDDEN, UNAUTHORIZED);
        }
        for path in [
            self_path(SEARCH_PATH),
            TOKENS_PATH.to_owned(),
            COMMAND_PATH.to_owned(),
        ] {
            let method = if path == COMMAND_PATH {
                Method::POST
            } else {
                Method::GET
            };
            let reply = server.send(method, &path, |request| {
                request.bearer_auth(token.secret.expose())
            });
            assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
        }
    }

    #[test_case(Method::POST, SEND_PATH; "send")]
    #[test_case(Method::POST, PUBLISH_PATH; "publish")]
    #[test_case(Method::GET, STREAM_PATH; "stream")]
    #[test_case(Method::POST, ACK_PATH; "ack")]
    fn a_mail_token_route_is_never_under_api(method: Method, path: &str) {
        let server = TestServer::start_with_access(access(None));
        let token = create(&server, |_| {});
        let reply = server.send(method, &format!("{API_PREFIX}{path}"), |request| {
            request
                .bearer_auth(token.secret.expose())
                .json(&payload(true, TOPIC))
        });
        assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.body);
    }

    #[cfg(unix)]
    fn signature(key: &str, body: &[u8]) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes()).unwrap();
        mac.update(body);
        let hex: String = mac
            .finalize()
            .into_bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        format!("{SIGNATURE_PREFIX}{hex}")
    }

    #[test_case(false; "origin")]
    #[test_case(true; "host")]
    fn ingress_keeps_host_and_origin_checks(host: bool) {
        let server = TestServer::start_with_access(access(None));
        let token = create(&server, |_| {});
        let body = payload(true, TOPIC);
        let accepted = server.send_without_origin(Method::POST, PUBLISH_PATH, |request| {
            request.bearer_auth(token.secret.expose()).json(&body)
        });
        assert_eq!(accepted.status, StatusCode::OK);
        let refused = server.send_without_origin(Method::POST, PUBLISH_PATH, |request| {
            request
                .bearer_auth(token.secret.expose())
                .header(if host { HOST } else { ORIGIN }, FOREIGN)
                .json(&body)
        });
        assert_eq!(
            refused.status,
            if host {
                StatusCode::MISDIRECTED_REQUEST
            } else {
                StatusCode::FORBIDDEN
            }
        );
    }

    #[cfg(unix)]
    #[test_case((); "captured_tracing")]
    fn ingress_does_not_log_secrets(_: ()) {
        static LOGS: Mutex<Vec<u8>> = Mutex::new(Vec::new());
        tracing::subscriber::set_global_default(
            tracing_subscriber::fmt()
                .with_max_level(Level::TRACE)
                .with_ansi(false)
                .with_writer(|| LOGS.make_writer())
                .finish(),
        )
        .unwrap();
        let server = TestServer::start_with_access(access(None));
        let token = create(&server, |spec| spec["signed"] = true.into());
        let mut body = payload(true, TOPIC);
        body["text"] = PRIVATE_TEXT.into();
        let body = body.to_string();
        let key = token.signing_key.as_ref().unwrap().expose();
        let signature = signature(key, body.as_bytes());
        let reply = server.send_without_origin(Method::POST, PUBLISH_PATH, |request| {
            request
                .bearer_auth(token.secret.expose())
                .header(SIGNATURE_HEADER, &signature)
                .body(body)
        });
        assert_eq!(reply.status, StatusCode::OK);
        let logs = String::from_utf8(LOGS.lock().unwrap().clone()).unwrap();
        assert!(!logs.is_empty());
        for secret in [token.secret.expose(), key, &signature, PRIVATE_TEXT] {
            assert!(!logs.contains(secret));
        }
    }

    #[cfg(unix)]
    #[test_case("valid", StatusCode::OK; "valid")]
    #[test_case("missing", StatusCode::FORBIDDEN; "missing")]
    #[test_case("wrong", StatusCode::FORBIDDEN; "wrong")]
    #[test_case("malformed", StatusCode::FORBIDDEN; "malformed")]
    #[test_case("missing_key", StatusCode::FORBIDDEN; "missing_key")]
    #[test_case("invalid_json", StatusCode::FORBIDDEN; "signature_before_json")]
    fn signed_ingress(kind: &str, expected: StatusCode) {
        let server = TestServer::start_with_access(access(None));
        let token = create(&server, |spec| spec["signed"] = true.into());
        let key = token.signing_key.as_ref().unwrap().expose();
        let body = if kind == "invalid_json" {
            "{".to_owned()
        } else {
            payload(true, TOPIC).to_string()
        };
        let signature = match kind {
            "missing" | "invalid_json" => String::new(),
            "wrong" => signature(LABEL, body.as_bytes()),
            "malformed" => format!("{SIGNATURE_PREFIX}{}", "z".repeat(64)),
            _ => signature(key, body.as_bytes()),
        };
        if kind == "missing_key" {
            fs::remove_file(
                server
                    .state_dir
                    .persistent_path()
                    .join(KEY_DIRECTORY)
                    .join(token.token.id.to_string()),
            )
            .unwrap();
        }
        let reply = server.send(Method::POST, PUBLISH_PATH, |request| {
            request
                .bearer_auth(token.secret.expose())
                .header(SIGNATURE_HEADER, signature)
                .body(body)
        });
        if expected.is_success() {
            assert_eq!(reply.status, expected, "{}", reply.body);
        } else {
            refused(reply, expected, UNAUTHORIZED);
        }
        let debug = format!("{token:?}");
        assert!(!debug.contains(key));
        assert!(!debug.contains(token.secret.expose()));
    }

    #[cfg(unix)]
    #[test_case(false; "symlink")]
    #[test_case(true; "public_permissions")]
    fn signing_keys_are_private_regular_files(public: bool) {
        let server = TestServer::start_with_access(access(None));
        let token = create(&server, |spec| spec["signed"] = true.into());
        let key_path = server
            .state_dir
            .persistent_path()
            .join(KEY_DIRECTORY)
            .join(token.token.id.to_string());
        assert_eq!(
            fs::metadata(&key_path).unwrap().permissions().mode() & MODE_MASK,
            PRIVATE_MODE
        );
        if public {
            fs::set_permissions(&key_path, fs::Permissions::from_mode(PUBLIC_MODE)).unwrap();
        } else {
            let moved = key_path.with_file_name(MOVED_KEY);
            fs::rename(&key_path, &moved).unwrap();
            symlink(moved, key_path).unwrap();
        }
        let body = payload(true, TOPIC).to_string();
        let signature = signature(
            token.signing_key.as_ref().unwrap().expose(),
            body.as_bytes(),
        );
        let reply = server.send_without_origin(Method::POST, PUBLISH_PATH, |request| {
            request
                .bearer_auth(token.secret.expose())
                .header(SIGNATURE_HEADER, signature)
                .body(body)
        });
        refused(reply, StatusCode::FORBIDDEN, UNAUTHORIZED);
    }

    #[test_case(false; "past")]
    #[test_case(true; "future")]
    fn stale_requests_do_not_charge(future: bool) {
        let server = TestServer::start_with_access(access(None));
        let token = create(&server, |spec| spec["daily_messages"] = 1.into());
        let mut body = payload(true, TOPIC);
        body["timestamp_ms"] = if future {
            now_ms() + TIMESTAMP_WINDOW_MS * 2
        } else {
            now_ms() - TIMESTAMP_WINDOW_MS * 2
        }
        .into();
        refused(
            send(&server, &token, &body, true),
            StatusCode::BAD_REQUEST,
            STALE,
        );
        body["timestamp_ms"] = now_ms().into();
        assert_eq!(send(&server, &token, &body, true).status, StatusCode::OK);
    }

    #[test_case(false; "same_body")]
    #[test_case(true; "changed_body")]
    fn replay_does_not_charge(changed: bool) {
        let server = TestServer::start_with_access(access(None));
        let token = create(&server, |spec| spec["daily_messages"] = 2.into());
        let mut body = payload(true, TOPIC);
        let first = send(&server, &token, &body, true);
        assert_eq!(first.status, StatusCode::OK);
        if changed {
            body["text"] = SECOND.into();
        }
        let replay = send(&server, &token, &body, true);
        if changed {
            refused(replay, StatusCode::CONFLICT, MISMATCH);
        } else {
            assert_eq!(replay.body, first.body);
        }
        body["request_id"] = SECOND.into();
        assert_eq!(send(&server, &token, &body, true).status, StatusCode::OK);
    }

    /// A request signed again with a new timestamp and other JSON spacing
    /// and field order still means the first one.
    #[cfg(unix)]
    #[test]
    fn resigned_semantic_replay_returns_first_receipt() {
        let server = TestServer::start_with_access(access(None));
        let token = create(&server, |spec| {
            spec["signed"] = true.into();
            spec["daily_messages"] = 1.into();
        });
        let key = token.signing_key.as_ref().unwrap().expose();
        let post = |body: String| {
            let signature = signature(key, body.as_bytes());
            server.send(Method::POST, PUBLISH_PATH, |request| {
                request
                    .bearer_auth(token.secret.expose())
                    .header(SIGNATURE_HEADER, signature)
                    .body(body)
            })
        };
        let first = post(payload(true, TOPIC).to_string());
        assert_eq!(first.status, StatusCode::OK, "{}", first.body);
        let resigned = format!(
            r#"{{ "timestamp_ms": {}, "topic": "{TOPIC}", "request_id": "{REQUEST}", "text": "{TEXT}" }}"#,
            now_ms() + 1
        );

        let replay = post(resigned);

        assert_eq!(replay.status, StatusCode::OK, "{}", replay.body);
        assert_eq!(replay.body, first.body);
    }

    #[test]
    fn changed_text_conflicts_without_charging() {
        let server = TestServer::start_with_access(access(None));
        let token = create(&server, |spec| spec["daily_messages"] = 2.into());
        let mut body = payload(true, TOPIC);
        let first = send(&server, &token, &body, true);
        assert_eq!(first.status, StatusCode::OK, "{}", first.body);
        body["timestamp_ms"] = (now_ms() + 1).into();
        body["text"] = SECOND.into();

        let changed = send(&server, &token, &body, true);

        refused(changed, StatusCode::CONFLICT, MISMATCH);
        body["request_id"] = SECOND.into();
        assert_eq!(send(&server, &token, &body, true).status, StatusCode::OK);
    }

    /// A sender retrying across a hub restart gets the receipt the first
    /// attempt stored, and is not charged again.
    #[test]
    fn a_request_replayed_after_a_restart_returns_its_first_receipt() {
        let server = TestServer::start_with_access(access(None));
        let token = create(&server, |spec| spec["daily_messages"] = 1.into());
        let body = payload(true, TOPIC);
        let first = send(&server, &token, &body, true);
        assert_eq!(first.status, StatusCode::OK, "{}", first.body);

        let server = server.restart_with_access(access(None));
        let replay = send(&server, &token, &body, true);

        assert_eq!(replay.status, StatusCode::OK, "{}", replay.body);
        assert_eq!(replay.body, first.body);
    }

    /// The hub sent a request and recorded it, then its run died before
    /// either key settled. A retry takes both over, charges nothing, and
    /// sends nothing again: one message in the history and one work item.
    #[cfg(unix)]
    #[test]
    fn a_request_a_crash_left_unsettled_is_taken_over_once() {
        let server = TestServer::start_claimed_with_access(access(None));
        let record = read_record(&record_path(&server.state_dir))
            .unwrap()
            .unwrap();
        let client = ServeClient::new().unwrap();
        let command =
            |command: MailCommand| client.mail_command(&record, &command, TIMEOUT).unwrap();
        command(MailCommand::CreateGroup {
            name: GROUP.into(),
            patterns: vec![PATTERN.into()],
            policy: GroupPolicy::default(),
        });
        let token = create(&server, |spec| spec["daily_messages"] = 1.into());
        let body = payload(true, TOPIC);
        let first = send(&server, &token, &body, true);
        assert_eq!(first.status, StatusCode::OK, "{}", first.body);
        let unsettled = IngressTokens::open(&server.state_dir)
            .unwrap()
            .crash_before_settling(&token.token.id, REQUEST, DEAD_RUN)
            .unwrap();
        assert_eq!(unsettled, 2, "{BOTH_KEYS}");

        let retry = send(&server, &token, &body, true);

        assert_eq!(retry.status, StatusCode::OK, "{}", retry.body);
        assert_eq!(retry.body, first.body);
        let CommandAnswer::Log { entries } = command(MailCommand::Log {
            channel: LogChannel::All,
            limit: ROWS,
        }) else {
            panic!("expected the log");
        };
        let CommandAnswer::Work { items } = command(MailCommand::Work {
            filter: WorkFilter::default(),
            before: None,
            limit: ROWS,
        }) else {
            panic!("expected the work");
        };
        assert_eq!((entries.len(), items.len()), (1, 1));
    }

    #[test_case("rate_per_minute", RATE_LIMITED; "rate")]
    #[test_case("daily_messages", DAILY_MESSAGES; "messages")]
    #[test_case("daily_bytes", DAILY_BYTES; "bytes")]
    fn concurrent_budgets(field: &str, reason: &str) {
        let server = TestServer::start_with_access(access(None));
        let token = create(&server, |spec| {
            spec[field] = if field == "daily_bytes" {
                TEXT.len() as u64
            } else {
                1
            }
            .into()
        });
        server.block_on(async {
            let first = payload(true, TOPIC);
            let mut second = first.clone();
            second["request_id"] = SECOND.into();
            let send = |body: Value| {
                server
                    .request(Method::POST, PUBLISH_PATH)
                    .bearer_auth(token.secret.expose())
                    .json(&body)
                    .send()
            };
            let (first, second) = tokio::join!(send(first), send(second));
            let mut accepted = 0;
            for response in [first.unwrap(), second.unwrap()] {
                if response.status() == StatusCode::OK {
                    accepted += 1;
                } else {
                    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
                    assert!(
                        response.headers()[RETRY_AFTER]
                            .to_str()
                            .unwrap()
                            .parse::<u64>()
                            .unwrap()
                            > 0
                    );
                    assert_eq!(response.json::<Value>().await.unwrap()["reason"], reason);
                }
            }
            assert_eq!(accepted, 1);
        });
    }

    #[cfg(unix)]
    #[test_case(false; "unsigned")]
    #[cfg_attr(unix, test_case(true; "signed"))]
    fn owner_crud_never_redisplays_secrets(signed: bool) {
        let server = TestServer::start_claimed_with_access(access(None));
        let record = read_record(&record_path(&server.state_dir))
            .unwrap()
            .unwrap();
        let client = ServeClient::new().unwrap();
        let mut spec = specification();
        spec["signed"] = signed.into();
        let spec: CreateToken = serde_json::from_value(spec).unwrap();
        let token = client.create_mail_token(&record, &spec, TIMEOUT).unwrap();
        let list = client.mail_tokens(&record, TIMEOUT).unwrap();
        let listed = serde_json::to_string(&list).unwrap();
        assert!(!listed.contains(token.secret.expose()));
        if let Some(key) = &token.signing_key {
            assert!(!listed.contains(key.expose()));
        }
        let changed = client
            .change_mail_token(
                &record,
                &token.token.id,
                &ChangeToken {
                    policy: Some(TokenPolicy::Accept),
                    ..Default::default()
                },
                TIMEOUT,
            )
            .unwrap();
        assert_eq!(changed.policy, TokenPolicy::Accept);
        assert_eq!(changed.signed, signed);
        let answer = client
            .mail_command(
                &record,
                &MailCommand::Log {
                    channel: LogChannel::All,
                    limit: 10,
                },
                TIMEOUT,
            )
            .unwrap();
        assert!(matches!(answer, CommandAnswer::Log { .. }));
        client
            .revoke_mail_token(&record, &token.token.id, TIMEOUT)
            .unwrap();
        refused(
            send(&server, &token, &payload(true, TOPIC), true),
            StatusCode::FORBIDDEN,
            UNAUTHORIZED,
        );
        let reply = server.send(
            Method::PATCH,
            &TOKEN_PATH.replace("{id}", &token.token.id.to_string()),
            |request| {
                request
                    .bearer_auth(server.device_token())
                    .json(&json!({"policy": "hold"}))
            },
        );
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
    }

    #[test_case(false; "held_by_default")]
    #[test_case(true; "accept")]
    fn ingress_reaches_local_recipient(accept: bool) {
        let peers = private_dir();
        let host = PeerHost::unlinked_in(peers.path().to_owned(), Arc::default()).unwrap();
        let server = TestServer::start_with_access(access(Some(host.clone())));
        let descriptor = PeerDescriptor {
            session_id: SessionId::generate(),
            name: ALIAS.into(),
            cwd: peers.path().to_owned(),
            mode: AgentMode::Build,
            permission_mode: PermissionMode::Ask,
            inbound: InboundPolicy::Accept,
            blocked: false,
            busy: false,
        };
        let recipient = host
            .register_with_controls(
                descriptor,
                &Default::default(),
                Some(StoredPeerControls {
                    handle: Some(ALIAS.into()),
                    inbound: Some(StoredInboundPolicy::Accept),
                    ..Default::default()
                }),
            )
            .unwrap();
        recipient.claim_handle().unwrap();
        let token = create(&server, |spec| {
            if accept {
                spec["policy"] = "accept".into();
            }
        });
        let response = send(&server, &token, &payload(false, ALIAS), false);
        assert_eq!(response.status, StatusCode::OK, "{}", response.body);
        let receipt: Value = serde_json::from_str(&response.body).unwrap();
        assert_eq!(
            receipt["recipients"][0]["status"],
            if accept { STATUS_QUEUED } else { STATUS_HELD }
        );
        assert_eq!(recipient.held().len(), usize::from(!accept));
        if !accept {
            let reply = server.send(
                Method::DELETE,
                &TOKEN_PATH.replace("{id}", &token.token.id.to_string()),
                |request| request.bearer_auth(server.device_token()),
            );
            assert_eq!(reply.status, StatusCode::NO_CONTENT);
            assert_eq!(recipient.held().len(), 1);
        }
    }

    #[test_case(false; "text_cap")]
    #[test_case(true; "body_cap")]
    fn oversized_requests(whole_body: bool) {
        let server = TestServer::start_with_access(access(None));
        let token = create(&server, |_| {});
        let mut body = payload(true, TOPIC);
        body["text"] = "x"
            .repeat(if whole_body {
                BODY_LIMIT
            } else {
                TEXT_LIMIT + 1
            })
            .into();
        refused(
            send(&server, &token, &body, true),
            if whole_body {
                StatusCode::PAYLOAD_TOO_LARGE
            } else {
                StatusCode::BAD_REQUEST
            },
            INVALID_REQUEST,
        );
    }
}
