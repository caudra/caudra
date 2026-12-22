use std::collections::HashSet;
use std::future;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::Arc;
use std::time::Instant;

use axum::extract::{Query, Request, State};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use caudra_agent::cancel::{CancelToken, CancelTrigger};
use caudra_agent::incognito::{
    Control, Decision, MAX_REQUEST_BYTES, Request as Turn, TEXT_ONLY_VERSION, Update, VERSION,
    allows_yolo,
};
use caudra_link::CloseCode as LinkCloseCode;
use caudra_link::control::ProcessKind;
use caudra_storage::sessions::PermissionMode;
use flume::{Receiver, Sender};
use futures_util::StreamExt;
use http::StatusCode;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::{task, time};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{Role, WebSocketConfig};
use tokio_tungstenite::tungstenite::{Bytes, Message};
use tokio_util::sync::CancellationToken;

use crate::acp_socket::{
    Handshake, SocketLimits, TOO_MANY_SOCKETS, accept_held, close_with_reason, send,
};
use crate::auth::Principal;
use crate::link::{LiveNodePolicy, PAUSED, PolicySnapshot};
use crate::node::NodeState;
use crate::websocket;

pub(crate) const INCOGNITO_PATH: &str = "/incognito";
pub(crate) const INCOGNITO_TICKET_PATH: &str = "/incognito/ticket";
pub(crate) const INCOGNITO_CONNECT_PATH: &str = "/incognito/connect";
pub(crate) const INCOGNITO_PROTOCOL: &str = "caudra.incognito";
pub(crate) const NO_INCOGNITO: &str = "This node can't run incognito chats";
const NEW_SESSIONS_OFF: &str = "This node's link limits turn new sessions off";
const OUTSIDE_ROOTS: &str = "This folder is outside the roots this node's link limits allow";
const CAP_CHANGED: &str =
    "This node's permission limit changed. Send the question again to use the new limit.";
const NOT_A_FOLDER: &str = "This folder doesn't exist on this node";
const INVALID_REQUEST: &str = "Send a valid incognito request as the first message";
const HANDSHAKE: Handshake = Handshake {
    protocol: INCOGNITO_PROTOCOL,
    no_protocol: "Ask for the caudra.incognito subprotocol\n",
    ticket_refused: "Open the socket with a fresh ticket from POST /api/n/<node>/incognito/ticket, offered as a caudra.ticket.<ticket> subprotocol\n",
};
const QUEUED_UPDATES: usize = 64;
const CAPABILITY: Capability = Capability {
    version: TEXT_ONLY_VERSION,
    versions: None,
    yolo: None,
};

type Socket = WebSocketStream<websocket::Socket>;

pub struct IncognitoTurn {
    pub request: Turn,
    pub events: Sender<Update>,
    pub decisions: Receiver<Control>,
    pub cancel: CancelToken,
    pub max_permission_mode: Option<PermissionMode>,
}

/// Clients from before chat steps accept only `{"version":1}`, so `versions` and `yolo` appear
/// only when asked for with `?versions`.
#[derive(Serialize)]
struct Capability {
    version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    versions: Option<[u32; 2]>,
    /// Whether a chat may run every call without asking, which the `yolo` steer asks for.
    #[serde(skip_serializing_if = "Option::is_none")]
    yolo: Option<bool>,
}

#[derive(Deserialize)]
pub(crate) struct CapabilityQuery {
    versions: Option<String>,
}

#[derive(Serialize)]
struct Refusal {
    error: &'static str,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Steer {
    Permission { id: String, allow: bool },
    Yolo { on: bool },
    Cancel,
}

enum Ending {
    Finished,
    Gone,
    Closed,
    Revoked(&'static str),
    Unsupported,
}

pub(crate) async fn capability(
    State(state): State<Arc<NodeState>>,
    Query(query): Query<CapabilityQuery>,
) -> Response {
    let capability = if query.versions.is_some() {
        let cap = state
            .policy
            .as_ref()
            .map(|policy| policy.snapshot().policy.max_permission_mode.clone());
        Capability {
            versions: Some([TEXT_ONLY_VERSION, VERSION]),
            yolo: Some(allows_yolo(cap.as_ref())),
            ..CAPABILITY
        }
    } else {
        CAPABILITY
    };
    unavailable(&state).unwrap_or_else(|| Json(capability).into_response())
}

pub(crate) async fn ticket(State(state): State<Arc<NodeState>>) -> Response {
    unavailable(&state).unwrap_or_else(|| StatusCode::NO_CONTENT.into_response())
}

pub(crate) async fn connect(
    State(state): State<Arc<NodeState>>,
    Extension(holder): Extension<Principal>,
    mut request: Request,
) -> Response {
    if let Some(refused) = unavailable(&state) {
        return refused;
    }
    let accepted = match accept_held(&mut request, &HANDSHAKE, &state.auth, &holder) {
        Ok(accepted) => accepted,
        Err(refusal) => return *refusal,
    };
    let Some(slot) = state.sockets.slot() else {
        return (StatusCode::SERVICE_UNAVAILABLE, TOO_MANY_SOCKETS).into_response();
    };
    let limits = state.sockets.limits();
    let closed = accepted.closed;
    tokio::spawn(async move {
        match accepted.upgrading.opened().await {
            Ok(socket) => {
                let socket =
                    WebSocketStream::from_raw_socket(socket, Role::Server, Some(config(&limits)))
                        .await;
                serve(socket, &state, &limits, &closed).await;
            }
            Err(error) => tracing::debug!(%error, "an incognito upgrade did not finish"),
        }
        drop(slot);
    });
    accepted.response
}

fn unavailable(state: &NodeState) -> Option<Response> {
    if state.kind == ProcessKind::Tui || !state.host.runs_incognito() {
        return Some(refused(StatusCode::NOT_FOUND, NO_INCOGNITO));
    }
    let snapshot = state.policy.as_ref()?.in_effect();
    refusal(&snapshot, None).map(|reason| refused(StatusCode::FORBIDDEN, reason))
}

fn refused(status: StatusCode, error: &'static str) -> Response {
    (status, Json(Refusal { error })).into_response()
}

fn refusal(snapshot: &PolicySnapshot, cwd: Option<&Path>) -> Option<&'static str> {
    if !snapshot.enabled {
        Some(LinkCloseCode::LinkDisabled.websocket_reason())
    } else if snapshot.paused {
        Some(PAUSED)
    } else if !snapshot.policy.allow_new_sessions {
        Some(NEW_SESSIONS_OFF)
    } else if cwd.is_some_and(|cwd| !snapshot.reaches(cwd)) {
        Some(OUTSIDE_ROOTS)
    } else {
        None
    }
}

fn config(limits: &SocketLimits) -> WebSocketConfig {
    let config = WebSocketConfig::default();
    let max_write_buffer = config.write_buffer_size + limits.max_frame_bytes;
    config
        .max_message_size(Some(MAX_REQUEST_BYTES))
        .max_frame_size(Some(MAX_REQUEST_BYTES))
        .max_write_buffer_size(max_write_buffer)
}

async fn serve(
    mut socket: Socket,
    state: &NodeState,
    limits: &SocketLimits,
    closed: &CancellationToken,
) {
    let first = tokio::select! {
        biased;
        () = gone(closed, &state.stop) => return,
        first = first_request(&mut socket, limits) => first,
    };
    let mut turn = match first {
        Ok(turn) => turn,
        Err(Some(message)) => return fail(&mut socket, message, limits).await,
        Err(None) => return,
    };
    let mut policy_changes = state.policy.as_ref().map(LiveNodePolicy::subscribe);
    let cwd = PathBuf::from(&turn.cwd);
    let policy = state.policy.clone();
    let admitted = task::spawn_blocking(move || admit(&cwd, policy.as_ref()))
        .await
        .unwrap_or(Err(NO_INCOGNITO));
    let (cwd, max_permission_mode) = match admitted {
        Ok(admitted) => admitted,
        Err(reason) => return fail(&mut socket, reason, limits).await,
    };
    let Some(canonical) = cwd.to_str() else {
        return fail(&mut socket, NOT_A_FOLDER, limits).await;
    };
    turn.cwd = canonical.to_owned();
    if closed.is_cancelled() || state.stop.is_cancelled() {
        return;
    }
    let stepped = turn.version == VERSION;
    let (events_sender, events) = flume::bounded(QUEUED_UPDATES);
    let (decisions, decided) = flume::unbounded();
    let (trigger, cancel) = CancelToken::new();
    let started = state.host.incognito(IncognitoTurn {
        request: turn,
        events: events_sender,
        decisions: decided,
        cancel,
        max_permission_mode: max_permission_mode.clone(),
    });
    if started.is_err() {
        return fail(&mut socket, NO_INCOGNITO, limits).await;
    }
    let mut trigger = Some(trigger);
    let ending = relay(
        &mut socket,
        Relay {
            events: &events,
            decisions,
            trigger: &mut trigger,
            policy_changes: &mut policy_changes,
            cap: max_permission_mode.as_ref(),
            cwd: &cwd,
            stepped,
        },
        limits,
        gone(closed, &state.stop),
    )
    .await;
    if !matches!(ending, Ending::Finished) {
        drop(trigger.take());
    }
    let close = match ending {
        Ending::Finished => Some((CloseCode::Normal, "")),
        Ending::Gone => None,
        Ending::Closed => Some((CloseCode::Away, "")),
        Ending::Revoked(reason) => {
            emit(&mut socket, &error(reason), limits).await;
            Some((CloseCode::Policy, reason))
        }
        Ending::Unsupported => Some((CloseCode::Unsupported, INVALID_REQUEST)),
    };
    if let Some((code, reason)) = close {
        let _ = time::timeout(
            limits.close_timeout,
            close_with_reason(&mut socket, code, reason),
        )
        .await;
    }
    drop(socket);
    while events.recv_async().await.is_ok() {}
    if let Some(trigger) = trigger {
        trigger.disarm();
    }
}

async fn gone(closed: &CancellationToken, stop: &CancellationToken) {
    tokio::select! {
        () = closed.cancelled() => (),
        () = stop.cancelled() => (),
    }
}

async fn first_request(
    socket: &mut Socket,
    limits: &SocketLimits,
) -> Result<Turn, Option<&'static str>> {
    loop {
        let message = time::timeout(limits.idle_timeout, socket.next())
            .await
            .map_err(|_| None)?;
        return match message {
            Some(Ok(Message::Text(text))) => {
                let turn: Turn = serde_json::from_str(&text).map_err(|_| Some(INVALID_REQUEST))?;
                turn.validate().map_err(Some)?;
                Ok(turn)
            }
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
            Some(Ok(Message::Binary(_) | Message::Frame(_))) => Err(Some(INVALID_REQUEST)),
            _ => Err(None),
        };
    }
}

fn admit(
    cwd: &Path,
    policy: Option<&LiveNodePolicy>,
) -> Result<(PathBuf, Option<PermissionMode>), &'static str> {
    let cwd = cwd
        .canonicalize()
        .ok()
        .filter(|cwd| cwd.is_dir())
        .ok_or(NOT_A_FOLDER)?;
    let Some(policy) = policy else {
        return Ok((cwd, None));
    };
    let snapshot = policy.snapshot();
    match refusal(&snapshot, Some(&cwd)) {
        Some(reason) => Err(reason),
        None => Ok((cwd, Some(snapshot.policy.max_permission_mode.clone()))),
    }
}

struct Relay<'a> {
    events: &'a Receiver<Update>,
    decisions: Sender<Control>,
    trigger: &'a mut Option<CancelTrigger>,
    policy_changes: &'a mut Option<watch::Receiver<Arc<PolicySnapshot>>>,
    cap: Option<&'a PermissionMode>,
    cwd: &'a Path,
    /// Whether the turn answers in steps, the only kind a `yolo` steer may change.
    stepped: bool,
}

async fn relay(
    socket: &mut Socket,
    relay: Relay<'_>,
    limits: &SocketLimits,
    gone: impl Future<Output = ()>,
) -> Ending {
    let Relay {
        events,
        decisions,
        trigger,
        policy_changes,
        cap,
        cwd,
        stepped,
    } = relay;
    let mut asked = HashSet::new();
    let mut yolo = None;
    let mut ping = time::interval(limits.ping_interval);
    let mut heard = Instant::now();
    let mut gone = pin!(gone);
    loop {
        tokio::select! {
            biased;
            () = &mut gone => return Ending::Closed,
            reason = revoked(policy_changes, cwd, cap) => return Ending::Revoked(reason),
            update = events.recv_async() => {
                let Ok(update) = update else { return Ending::Finished };
                let last = matches!(update, Update::Done { .. } | Update::Error { .. });
                match &update {
                    Update::Permission { id, .. } => {
                        asked.insert(id.clone());
                    }
                    Update::Settled { id } => {
                        asked.remove(id);
                    }
                    _ => {}
                }
                let sent = tokio::select! {
                    sent = emit(socket, &update, limits) => sent,
                    reason = revoked(policy_changes, cwd, cap) => return Ending::Revoked(reason),
                };
                if !sent {
                    return Ending::Gone;
                }
                if last {
                    return Ending::Finished;
                }
            }
            message = socket.next() => {
                heard = Instant::now();
                match message {
                    Some(Ok(Message::Text(text))) => match serde_json::from_str(&text) {
                        Ok(Steer::Permission { id, allow }) => {
                            if asked.remove(&id) {
                                let _ = decisions.send(Decision { id, allow }.into());
                            }
                        }
                        Ok(Steer::Yolo { .. }) if !stepped => return Ending::Unsupported,
                        Ok(Steer::Yolo { on }) => {
                            if yolo != Some(on) && (!on || allows_yolo(cap)) {
                                yolo = Some(on);
                                let _ = decisions.send(Control::Yolo(on));
                            }
                        }
                        Ok(Steer::Cancel) => drop(trigger.take()),
                        Err(_) => return Ending::Unsupported,
                    },
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => (),
                    Some(Ok(Message::Binary(_) | Message::Frame(_))) => return Ending::Unsupported,
                    _ => return Ending::Gone,
                }
            }
            _ = ping.tick() => {
                if heard.elapsed() >= limits.idle_timeout
                    || !send(socket, Message::Ping(Bytes::new()), limits.send_timeout).await
                {
                    return Ending::Gone;
                }
            }
        }
    }
}

async fn revoked(
    changes: &mut Option<watch::Receiver<Arc<PolicySnapshot>>>,
    cwd: &Path,
    cap: Option<&PermissionMode>,
) -> &'static str {
    let Some(changes) = changes else {
        return future::pending().await;
    };
    loop {
        if changes.changed().await.is_err() {
            return future::pending().await;
        }
        let snapshot = Arc::clone(&changes.borrow_and_update());
        if let Some(reason) = refusal(&snapshot, Some(cwd)) {
            return reason;
        }
        if Some(&snapshot.policy.max_permission_mode) != cap {
            return CAP_CHANGED;
        }
    }
}

fn error(message: &str) -> Update {
    Update::Error {
        message: message.to_owned(),
    }
}

async fn emit(socket: &mut Socket, update: &Update, limits: &SocketLimits) -> bool {
    let Ok(text) = serde_json::to_string(update) else {
        return false;
    };
    send(socket, Message::Text(text.into()), limits.send_timeout).await
}

async fn fail(socket: &mut Socket, message: &'static str, limits: &SocketLimits) {
    if emit(socket, &error(message), limits).await {
        let _ = time::timeout(
            limits.close_timeout,
            close_with_reason(socket, CloseCode::Normal, ""),
        )
        .await;
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::mpsc::{self, Receiver as SeenReceiver, Sender as SeenSender};
    use std::thread;
    use std::time::Duration;

    use caudra_config::LinkService;
    use caudra_storage::id::SessionId;
    use caudra_storage::sessions::OpenSession;
    use futures_lite::future;
    use futures_util::SinkExt;
    use http::Method;
    use http::header::{ORIGIN, SEC_WEBSOCKET_PROTOCOL};
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use test_case::test_case;
    use tokio::net::TcpStream;
    use tokio_tungstenite::client_async;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    use super::*;
    use crate::acp_socket::{AcpInput, AcpOutput, AcpStopError, TICKET_PROTOCOL_PREFIX};
    use crate::link::NodePolicy;
    use crate::roots::Roots;
    use crate::test_server::{TestServer, self_path};
    use crate::{Access, AcpConnector, HostClaim, HostSessions, IdleClose};

    const PAGE_SCHEME: &str = "http://";
    const TICKET_FIELD: &str = "ticket";
    const LIST_VERSIONS: &str = "?versions";
    const TYPE_FIELD: &str = "type";
    const PERMISSION_ID: &str = "permission-1";
    const UNASKED_ID: &str = "permission-never-asked";
    const TOOL: &str = "file_read";
    const QUESTION: &str = "What does this project do?";
    const ANSWER: &str = "It serves Caudra.";
    const STOPPED: &str = "stopped";
    const WAIT: Duration = Duration::from_secs(10);
    const INSIDE: &str = "inside";
    const OUTSIDE: &str = "outside";
    const MISSING: &str = "missing";

    type Client = WebSocketStream<TcpStream>;

    #[derive(Debug, PartialEq)]
    enum Seen {
        Decided { id: String, allow: bool },
        Yolo(bool),
        Cancelled { delivered: bool },
    }

    struct Turns {
        runs: bool,
        seen: SeenSender<Seen>,
    }

    impl Turns {
        fn new(runs: bool) -> (Arc<Self>, SeenReceiver<Seen>) {
            let (seen, sees) = mpsc::channel();
            (Arc::new(Self { runs, seen }), sees)
        }
    }

    impl HostSessions for Turns {
        fn open_sessions(&self) -> Option<Vec<OpenSession>> {
            Some(Vec::new())
        }

        fn claim(&self, _: &Path) -> Option<HostClaim> {
            Some(HostClaim::new(|_, _| IdleClose::Closed))
        }

        fn stopping(&self, _: &[SessionId]) -> Vec<SessionId> {
            Vec::new()
        }
    }

    impl AcpConnector for Turns {
        fn connect(&self, _: AcpInput, _: AcpOutput, _: usize, _: Option<String>) -> Option<u64> {
            None
        }

        fn shutdown(&self) -> Result<(), AcpStopError> {
            Ok(())
        }

        fn runs_incognito(&self) -> bool {
            self.runs
        }

        fn incognito(&self, turn: IncognitoTurn) -> Result<(), String> {
            let seen = self.seen.clone();
            thread::spawn(move || future::block_on(take_turn(turn, seen)));
            Ok(())
        }
    }

    async fn take_turn(turn: IncognitoTurn, seen: SeenSender<Seen>) {
        let IncognitoTurn {
            request,
            events,
            decisions,
            cancel,
            ..
        } = turn;
        let asked = Update::Permission {
            id: PERMISSION_ID.to_owned(),
            tool: TOOL.to_owned(),
            detail: request.question,
        };
        let _ = events.send_async(asked).await;
        let decided = future::or(
            async {
                loop {
                    match decisions.recv_async().await.ok() {
                        Some(Control::Yolo(on)) => {
                            let _ = seen.send(Seen::Yolo(on));
                        }
                        decided => return decided,
                    }
                }
            },
            async {
                cancel.cancelled().await;
                None
            },
        )
        .await;
        let Some(Control::Decision(Decision { id, allow })) = decided else {
            cancel.cancelled().await;
            let delivered = events.send_async(error(STOPPED)).await.is_ok();
            let _ = seen.send(Seen::Cancelled { delivered });
            return;
        };
        let _ = seen.send(Seen::Decided { id, allow });
        let _ = events
            .send_async(Update::Done {
                answer: ANSWER.to_owned(),
                items: Vec::new(),
            })
            .await;
    }

    struct Rig {
        server: TestServer,
        dir: TempDir,
        sees: SeenReceiver<Seen>,
    }

    impl Rig {
        fn new(runs: bool) -> Self {
            let (turns, sees) = Turns::new(runs);
            Self {
                server: TestServer::start_hosting_with_access(turns, Access::default()),
                dir: TempDir::new().unwrap(),
                sees,
            }
        }

        fn api(&self, method: Method, path: &str) -> (StatusCode, String) {
            let secret = self.server.server.secret().expose().to_owned();
            let reply = self.server.send(method, &self_path(path), |request| {
                request.bearer_auth(secret)
            });
            (reply.status, reply.body)
        }

        fn open(&self) -> Client {
            let (status, body) = self.api(Method::POST, INCOGNITO_TICKET_PATH);
            assert_eq!(status, StatusCode::OK, "{body}");
            let reply: Value = serde_json::from_str(&body).unwrap();
            let ticket = reply[TICKET_FIELD].as_str().unwrap();
            let addr = self.server.server.url().addr();
            let mut request = format!("ws://{addr}{}", self_path(INCOGNITO_CONNECT_PATH))
                .into_client_request()
                .unwrap();
            let protocols = format!("{INCOGNITO_PROTOCOL}, {TICKET_PROTOCOL_PREFIX}{ticket}");
            let headers = request.headers_mut();
            headers.insert(SEC_WEBSOCKET_PROTOCOL, protocols.parse().unwrap());
            headers.insert(ORIGIN, format!("{PAGE_SCHEME}{addr}").parse().unwrap());
            self.server.block_on(async {
                let stream = TcpStream::connect(addr).await.unwrap();
                client_async(request, stream).await.unwrap().0
            })
        }

        fn request(&self) -> Value {
            json!({
                "version": VERSION,
                "cwd": self.dir.path(),
                "question": QUESTION,
                "history": [],
            })
        }

        fn say(&self, client: &mut Client, message: &Value) {
            self.server.block_on(async {
                client
                    .send(Message::Text(message.to_string().into()))
                    .await
                    .unwrap();
            });
        }

        fn next_update(&self, client: &mut Client) -> Value {
            self.server.block_on(async {
                time::timeout(WAIT, async {
                    loop {
                        if let Message::Text(text) = client.next().await.unwrap().unwrap() {
                            return serde_json::from_str(&text).unwrap();
                        }
                    }
                })
                .await
                .unwrap()
            })
        }

        fn close_code(&self, client: &mut Client) -> Option<u16> {
            self.server.block_on(async {
                time::timeout(WAIT, async {
                    while let Some(Ok(message)) = client.next().await {
                        if let Message::Close(frame) = message {
                            return frame.map(|frame| u16::from(frame.code));
                        }
                    }
                    None
                })
                .await
                .unwrap()
            })
        }

        fn seen(&self) -> Seen {
            self.sees.recv_timeout(WAIT).unwrap()
        }
    }

    fn permission(id: &str, allow: bool) -> Value {
        json!({ TYPE_FIELD: "permission", "id": id, "allow": allow })
    }

    #[test_case(true, StatusCode::OK ; "where_turns_run")]
    #[test_case(false, StatusCode::NOT_FOUND ; "where_none_run")]
    fn the_capability_is_advertised_only_where_turns_run(runs: bool, expected: StatusCode) {
        let rig = Rig::new(runs);

        let (status, body) = rig.api(Method::GET, INCOGNITO_PATH);

        assert_eq!(status, expected, "{body}");
        if runs {
            assert_eq!(body, json!({ "version": TEXT_ONLY_VERSION }).to_string());
        }
    }

    #[test]
    fn only_a_client_that_asks_sees_every_version() {
        let rig = Rig::new(true);

        let (status, body) = rig.api(Method::GET, &format!("{INCOGNITO_PATH}{LIST_VERSIONS}"));

        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body,
            json!({ "version": TEXT_ONLY_VERSION, "versions": [TEXT_ONLY_VERSION, VERSION], "yolo": true })
                .to_string()
        );
    }

    #[test]
    fn a_text_only_turn_refuses_a_yolo_steer() {
        let rig = Rig::new(true);
        let mut client = rig.open();
        let mut request = rig.request();
        request["version"] = json!(TEXT_ONLY_VERSION);

        rig.say(&mut client, &request);
        rig.next_update(&mut client);
        rig.say(&mut client, &json!({ TYPE_FIELD: "yolo", "on": true }));

        assert_eq!(
            rig.close_code(&mut client),
            Some(u16::from(CloseCode::Unsupported))
        );
    }

    #[test]
    fn a_yolo_steer_reaches_the_turn_once_and_the_socket_stays_open() {
        let rig = Rig::new(true);
        let mut client = rig.open();

        rig.say(&mut client, &rig.request());
        rig.next_update(&mut client);
        rig.say(&mut client, &json!({ TYPE_FIELD: "yolo", "on": true }));
        rig.say(&mut client, &json!({ TYPE_FIELD: "yolo", "on": true }));
        rig.say(&mut client, &permission(PERMISSION_ID, true));

        assert_eq!(rig.seen(), Seen::Yolo(true));
        assert_eq!(
            rig.seen(),
            Seen::Decided {
                id: PERMISSION_ID.to_owned(),
                allow: true
            }
        );
        assert_eq!(
            rig.next_update(&mut client),
            json!({ TYPE_FIELD: "done", "answer": ANSWER })
        );
    }

    #[test]
    fn a_turn_takes_only_the_answer_it_asked_for_and_ends_with_its_answer() {
        let rig = Rig::new(true);
        let mut client = rig.open();

        rig.say(&mut client, &rig.request());
        let asked = rig.next_update(&mut client);
        rig.say(&mut client, &permission(UNASKED_ID, false));
        rig.say(&mut client, &permission(PERMISSION_ID, true));

        assert_eq!(
            asked,
            json!({ TYPE_FIELD: "permission", "id": PERMISSION_ID, "tool": TOOL, "detail": QUESTION })
        );
        assert_eq!(
            rig.seen(),
            Seen::Decided {
                id: PERMISSION_ID.to_owned(),
                allow: true
            }
        );
        assert_eq!(
            rig.next_update(&mut client),
            json!({ TYPE_FIELD: "done", "answer": ANSWER })
        );
        assert_eq!(
            rig.close_code(&mut client),
            Some(u16::from(CloseCode::Normal))
        );
    }

    #[test]
    fn a_cancel_stops_the_turn_and_the_page_hears_it_end() {
        let rig = Rig::new(true);
        let mut client = rig.open();

        rig.say(&mut client, &rig.request());
        rig.next_update(&mut client);
        rig.say(&mut client, &json!({ TYPE_FIELD: "cancel" }));

        assert_eq!(rig.seen(), Seen::Cancelled { delivered: true });
        assert_eq!(
            rig.next_update(&mut client),
            json!({ TYPE_FIELD: "error", "message": STOPPED })
        );
    }

    #[test]
    fn a_page_that_leaves_cancels_the_turn_which_still_ends() {
        let rig = Rig::new(true);
        let mut client = rig.open();

        rig.say(&mut client, &rig.request());
        rig.next_update(&mut client);
        drop(client);

        assert_eq!(rig.seen(), Seen::Cancelled { delivered: true });
    }

    #[test_case(json!({}) ; "no_fields")]
    #[test_case(json!({ "version": VERSION + 1, "cwd": "/", "question": QUESTION, "history": [] }) ; "another_version")]
    fn an_invalid_request_hears_an_error_and_starts_no_turn(request: Value) {
        let rig = Rig::new(true);
        let mut client = rig.open();

        rig.say(&mut client, &request);

        assert_eq!(rig.next_update(&mut client)[TYPE_FIELD], "error");
        assert_eq!(
            rig.close_code(&mut client),
            Some(u16::from(CloseCode::Normal))
        );
        assert!(rig.sees.try_recv().is_err());
    }

    struct Tree(TempDir);

    impl Tree {
        fn new() -> Self {
            let tree = Self(TempDir::new().unwrap());
            for directory in [INSIDE, OUTSIDE] {
                fs::create_dir(tree.path(directory)).unwrap();
            }
            tree
        }

        fn path(&self, relative: &str) -> PathBuf {
            self.0.path().join(relative)
        }

        fn policy(&self, allow_new_sessions: bool) -> LiveNodePolicy {
            LiveNodePolicy::new(NodePolicy {
                roots: Arc::new(Roots::new(&[self.path(INSIDE)]).unwrap()),
                services: [LinkService::Terminal].into(),
                max_permission_mode: PermissionMode::Auto,
                allow_new_sessions,
            })
        }
    }

    #[test_case(true, OUTSIDE, OUTSIDE_ROOTS ; "outside_the_roots")]
    #[test_case(false, INSIDE, NEW_SESSIONS_OFF ; "new_sessions_off")]
    #[test_case(true, MISSING, NOT_A_FOLDER ; "missing_folder")]
    fn a_link_refuses_a_turn(allow_new_sessions: bool, cwd: &str, reason: &str) {
        let tree = Tree::new();

        let admitted = admit(&tree.path(cwd), Some(&tree.policy(allow_new_sessions)));

        assert_eq!(admitted.err(), Some(reason));
    }

    #[test]
    fn tightening_the_link_cap_revokes_an_active_turn() {
        let tree = Tree::new();
        let policy = tree.policy(true);
        let mut changes = Some(policy.subscribe());
        let mut limits = policy.snapshot().policy.clone();
        limits.max_permission_mode = PermissionMode::Ask;
        policy.set_policy(limits).unwrap();
        let cwd = tree.path(INSIDE).canonicalize().unwrap();
        assert_eq!(
            future::block_on(revoked(&mut changes, &cwd, Some(&PermissionMode::Auto))),
            CAP_CHANGED
        );
    }

    #[test]
    fn a_paused_link_refuses_a_turn() {
        let tree = Tree::new();
        let policy = tree.policy(true);
        policy.set_paused(true).unwrap();

        assert_eq!(admit(&tree.path(INSIDE), Some(&policy)).err(), Some(PAUSED));
    }

    #[test_case(true, Some(PermissionMode::Auto) ; "linked_node_caps_the_mode")]
    #[test_case(false, None ; "own_node_caps_nothing")]
    fn a_turn_inside_the_roots_runs_at_the_cap(linked: bool, cap: Option<PermissionMode>) {
        let tree = Tree::new();
        let policy = linked.then(|| tree.policy(true));

        let admitted = admit(&tree.path(INSIDE), policy.as_ref());

        let inside = tree.path(INSIDE).canonicalize().unwrap();
        assert_eq!(admitted, Ok((inside, cap)));
    }
}
