//! The hub's side of a node across a link: each ACP client and each HTTP
//! request on a channel of its own, preserving link close reasons across
//! WebSocket upgrades.

use std::io;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use axum::Json;
use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::response::{IntoResponse, Response};
use caudra_agent::tools::native::computer::wire::{AGENT_PATH, AgentReply, MAX_CALL_BYTES};
use caudra_link::identity::random_id;
use caudra_link::{Acting, Channel, ChannelKind, CloseCode, Link, LinkError, OpenHeader};
use caudra_storage::id::SessionId;
use futures_lite::future;
use futures_lite::io::{AsyncWriteExt, copy, split};
use futures_util::future::BoxFuture;
use futures_util::{FutureExt, SinkExt, StreamExt};
use http::header::UPGRADE;
use http::{HeaderValue, Method, StatusCode, Version};
use hyper::body::Incoming;
use hyper::client::conn::http1;
use hyper::upgrade::OnUpgrade;
use hyper_util::rt::TokioIo;
use serde::Deserialize;
use tokio::io::{AsyncRead, AsyncWrite, copy_bidirectional};
use tokio::sync::{oneshot, watch};
use tokio::time;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Error as SocketError;
use tokio_tungstenite::tungstenite::protocol::Role;
use tokio_util::compat::FuturesAsyncReadCompatExt;
use tokio_util::sync::CancellationToken;

use super::spaces::MachineGate;
use crate::acp_socket::{SOCKET_LIMITS, close_with_reason};
use crate::auth::{self, Auth, Principal};
use crate::incognito::INCOGNITO_PATH;
use crate::lifetime::{Hold, Lifetime};
use crate::node::{AcpClient, Caller, Node};
use crate::route::Route;
use crate::take_over::TAKE_OVER_PATH;
use crate::websocket::{self, Upgrade};

/// What starts every header only the hub sets on a request for a node, and
/// so strips from what a browser sent.
pub(crate) const HUB_HEADER_PREFIX: &str = "caudra-";
/// Present when the request came from a page the hub served.
pub(crate) const SAME_ORIGIN_HEADER: &str = "caudra-same-origin";
pub(crate) const SAME_ORIGIN: &str = "true";
/// The session a caller claims to act for. The hub sets it for a node only
/// once the claim is proven.
pub(crate) const SESSION_HEADER: &str = "caudra-session";
/// The `:protocol` of an HTTP/2 extended `CONNECT` the hub sends a node as
/// an HTTP/1.1 upgrade, which the node turns back into that `CONNECT`.
pub(crate) const PROTOCOL_HEADER: &str = "caudra-protocol";
/// The policy revision a node's answer depends on: the hub holds the answer
/// until the node's link told it that revision.
pub(crate) const POLICY_REVISION_HEADER: &str = "caudra-policy-revision";
/// Who an open channel names when the request came without a credential.
pub(crate) const ANONYMOUS: &str = "anonymous";
/// The longest the hub holds an answer for the policy it depends on, and a
/// session for a machine that has to apply the hub's spaces first.
pub(super) const POLICY_WAIT: Duration = Duration::from_secs(5);
const LINK_LOST: &str = "The link to this node was lost; try again once it is back\n";
pub(super) const NODE_REFUSED: &str = "The node refused this request\n";
const NODE_FAILED: &str = "The node did not answer this request\n";
pub(super) const ID_PARAMETER: &str = "{id}";

/// A link as the hub holds it, with the code the hub closed it with. The
/// node's end of a closed link just drops, so a channel that was opening as
/// it closed fails as lost; this answers why the hub closed it instead.
#[derive(Clone)]
pub(crate) struct HubLink {
    pub(crate) link: Link,
    /// How the link reaches the hub.
    pub(crate) route: Route,
    closed_with: Arc<OnceLock<CloseCode>>,
}

impl HubLink {
    pub(crate) fn new(link: Link, route: Route) -> Self {
        Self {
            link,
            route,
            closed_with: Arc::default(),
        }
    }

    pub(crate) fn close(&self, code: CloseCode) {
        let _ = self.closed_with.set(code.clone());
        self.link.close(code);
    }

    /// Why a channel that failed with `seen` ended: the code the hub closed
    /// the link with, once it did.
    fn ended(&self, seen: CloseCode) -> CloseCode {
        self.closed_with.get().cloned().unwrap_or(seen)
    }
}

/// A node that serves the hub over `link`, naming each caller by what
/// `auth` knows of them, with the policy revision its link last told, and
/// `gate`, which every session there passes.
pub(crate) struct LinkedNode {
    link: HubLink,
    auth: Arc<Auth>,
    policy: watch::Receiver<u64>,
    pub(super) gate: MachineGate,
}

impl LinkedNode {
    pub(crate) fn new(
        link: HubLink,
        auth: Arc<Auth>,
        policy: watch::Receiver<u64>,
        gate: MachineGate,
    ) -> Self {
        Self {
            link,
            auth,
            policy,
            gate,
        }
    }
}

impl LinkedNode {
    /// Relays `client` over a channel of `kind`, for the one session it
    /// names if any, while the gate lets it, answering why it ended.
    fn relay(&self, kind: ChannelKind, client: AcpClient) -> oneshot::Receiver<CloseCode> {
        let (ended, end) = oneshot::channel();
        let (link, gate) = (self.link.clone(), self.gate.clone());
        tokio::spawn(async move {
            let AcpClient {
                input,
                mut output,
                controller,
                on_behalf_of,
                session,
                ..
            } = client;
            let opened = async {
                gate.ready()
                    .await
                    .map_err(|_| LinkError::Closed(CloseCode::PolicyDenied))?;
                open(&link.link, kind, controller, on_behalf_of, session).await
            };
            let lost = gate.clone().lost();
            let code = match relay_acp(opened, input, &mut output, lost).await {
                CloseCode::Normal => CloseCode::Normal,
                seen => link.ended(seen),
            };
            let _ = ended.send(code);
            drop(output);
        });
        end
    }
}

impl Node for LinkedNode {
    fn connect_acp(&self, client: AcpClient) -> Option<oneshot::Receiver<CloseCode>> {
        Some(self.relay(ChannelKind::Acp, client))
    }

    /// The node's own host decides whether it opens agents: one that does
    /// not ends the channel unanswered.
    fn connect_agent(&self, client: AcpClient) -> bool {
        self.relay(ChannelKind::Agent, client);
        true
    }

    /// Sends `request` on a channel that names whom the hub acts for, and
    /// tells the node in a header only the hub sets whether it came from a
    /// page the hub served. Only a request that [`opens_session`] and an
    /// agent's call to a computer pass the gate.
    fn http(&self, mut request: Request) -> BoxFuture<'static, Response> {
        let caller = request.extensions_mut().remove::<Caller>();
        let principal = caller.as_ref().and_then(|caller| caller.principal.as_ref());
        let controller = principal.map_or_else(
            || ANONYMOUS.to_owned(),
            |principal| self.auth.attribution(principal),
        );
        let on_behalf_of = principal.and_then(Principal::acting);
        if caller.as_ref().is_some_and(|caller| caller.same_origin) {
            request
                .headers_mut()
                .insert(SAME_ORIGIN_HEADER, HeaderValue::from_static(SAME_ORIGIN));
        }
        if let Some(session) = caller.as_ref().and_then(|caller| caller.session)
            && let Ok(value) = HeaderValue::from_str(&session.to_string())
        {
            request.headers_mut().insert(SESSION_HEADER, value);
        }
        let upgrading =
            request.headers().contains_key(UPGRADE) || request.method() == Method::CONNECT;
        let signed_out = match principal.filter(|_| upgrading) {
            Some(principal) => match self.auth.closer(principal) {
                Some(signed_out) => signed_out,
                None => return future::ready(auth::unauthorized()).boxed(),
            },
            None => CancellationToken::new(),
        };
        let socket_held = websocket::held(&request);
        let lifetime = request.extensions_mut().remove::<Lifetime>();
        let link = self.link.clone();
        let policy = self.policy.clone();
        let path = request.uri().path();
        let calls_computer = path == AGENT_PATH;
        let gate = if calls_computer || opens_session(path) {
            self.gate.clone()
        } else {
            MachineGate::default()
        };
        async move {
            let _held = lifetime.as_ref().map(Lifetime::hold_open);
            if let Err(blocked) = gate.ready().await {
                if !calls_computer {
                    return (StatusCode::FORBIDDEN, format!("{blocked}\n")).into_response();
                }
                let Some(from_user) = made_by_user(request).await else {
                    return Json(AgentReply::Error(blocked)).into_response();
                };
                request = from_user;
            }
            match open(
                &link.link,
                ChannelKind::Http,
                controller,
                on_behalf_of,
                None,
            )
            .await
            {
                Ok(channel) => {
                    let response = exchange(channel, request, link, socket_held, signed_out).await;
                    once_told(response, policy).await
                }
                Err(error) => refused(&link.ended(error.close_code())),
            }
        }
        .boxed()
    }
}

/// Whether a request for `path` opens a session in the node's own host: an
/// incognito chat, or one taken over from a terminal there.
fn opens_session(path: &str) -> bool {
    path.starts_with(INCOGNITO_PATH)
        || TAKE_OVER_PATH
            .split_once(ID_PARAMETER)
            .is_some_and(|(before, after)| path.starts_with(before) && path.ends_with(after))
}

/// `call` to a computer, unless an agent makes it. The user reaches the
/// computers of every machine.
async fn made_by_user(call: Request) -> Option<Request> {
    #[derive(Deserialize)]
    struct Made {
        #[serde(default)]
        user: bool,
    }
    let (parts, body) = call.into_parts();
    let body = to_bytes(body, MAX_CALL_BYTES).await.ok()?;
    let made: Made = serde_json::from_slice(&body).ok()?;
    made.user
        .then(|| Request::from_parts(parts, Body::from(body)))
}

/// `response` once `policy` reached the revision the node says it depends
/// on, or once [`POLICY_WAIT`] ran out, so what the hub routes next follows
/// the policy the answer was given under.
async fn once_told(mut response: Response, mut policy: watch::Receiver<u64>) -> Response {
    let Some(revision) = response
        .headers_mut()
        .remove(POLICY_REVISION_HEADER)
        .and_then(|value| value.to_str().ok()?.parse::<u64>().ok())
    else {
        return response;
    };
    let told = matches!(
        time::timeout(POLICY_WAIT, policy.wait_for(|told| *told >= revision)).await,
        Ok(Ok(_))
    );
    if !told {
        tracing::debug!(
            revision,
            told = *policy.borrow(),
            "a node answered before its link told the policy the answer depends on"
        );
    }
    response
}

/// Opens a channel of `kind` for `controller`, acting for `on_behalf_of`,
/// to reach `session` alone when it names one.
async fn open(
    link: &Link,
    kind: ChannelKind,
    controller: String,
    on_behalf_of: Option<Acting>,
    session: Option<SessionId>,
) -> Result<Channel, LinkError> {
    let request_id = random_id()?.to_string();
    let header = OpenHeader {
        session: session.map(|session| session.to_string()),
        ..OpenHeader::new(kind, request_id, controller).on_behalf_of(on_behalf_of)
    };
    link.open(header).await
}

/// Sends `request` over `channel` as the one request of its HTTP connection,
/// and relays the upgraded socket once the node switched protocols, until
/// `signed_out` is cancelled, holding the browser's connection open with
/// `held` while an HTTP/2 one carries it. The link carries HTTP/1.1, so an
/// HTTP/2 opening crosses it as an upgrade.
async fn exchange(
    channel: Channel,
    mut request: Request,
    link: HubLink,
    held: Option<Hold>,
    signed_out: CancellationToken,
) -> Response {
    let over_http2 = match websocket::as_upgrade(&mut request) {
        Ok(rewritten) => rewritten,
        Err(error) => {
            tracing::error!(%error, "no key for a socket to a node");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    let websocket = request.headers().get(UPGRADE).is_some_and(|value| {
        value
            .as_bytes()
            .eq_ignore_ascii_case(websocket::WEBSOCKET.as_bytes())
    });
    let browser = websocket::upgrade_of(&mut request);
    let response = match send(channel.compat(), request).await {
        Ok(response) => response,
        Err(error) => {
            tracing::debug!(%error, "a node did not answer a request");
            return (StatusCode::BAD_GATEWAY, NODE_FAILED).into_response();
        }
    };
    let mut response = response.map(Body::new);
    if response.status() == StatusCode::SWITCHING_PROTOCOLS {
        let node = hyper::upgrade::on(&mut response);
        if over_http2 {
            websocket::as_opened(&mut response);
        }
        tokio::spawn(
            signed_out
                .run_until_cancelled_owned(relay_upgraded(browser, node, websocket, link, held)),
        );
    }
    response
}

/// Sends `request` as HTTP/1.1, the only version a link carries, whatever
/// version the browser reached the hub with.
async fn send(
    io: impl AsyncRead + AsyncWrite + Send + Unpin + 'static,
    mut request: Request,
) -> hyper::Result<http::Response<Incoming>> {
    *request.version_mut() = Version::HTTP_11;
    let (mut sender, connection) = http1::handshake(TokioIo::new(io)).await?;
    tokio::spawn(async move {
        if let Err(error) = connection.with_upgrades().await {
            tracing::debug!(%error, "a request's connection to a node ended with an error");
        }
    });
    sender.ready().await?;
    sender.send_request(request).await
}

async fn relay_upgraded(
    browser: Upgrade,
    node: OnUpgrade,
    websocket: bool,
    link: HubLink,
    _held: Option<Hold>,
) {
    let (mut browser, node) = match tokio::join!(browser.opened(), node) {
        (Ok(browser), Ok(node)) => (browser, node),
        (Err(error), _) => {
            tracing::debug!(%error, "a browser's socket to a node did not finish upgrading");
            return;
        }
        (_, Err(error)) => {
            tracing::debug!(%error, "a socket to a node did not finish upgrading");
            return;
        }
    };
    if websocket {
        relay_websocket(browser, TokioIo::new(node), move |code| link.ended(code)).await;
        return;
    }
    if let Err(error) = copy_bidirectional(&mut browser, &mut TokioIo::new(node)).await {
        tracing::debug!(%error, "a socket to a node ended with an error");
    }
}

async fn relay_websocket<B, N>(browser: B, node: N, ended: impl Fn(CloseCode) -> CloseCode)
where
    B: AsyncRead + AsyncWrite + Unpin,
    N: AsyncRead + AsyncWrite + Unpin,
{
    let config = crate::browser::relay_config();
    let mut browser = WebSocketStream::from_raw_socket(browser, Role::Server, Some(config)).await;
    let mut node = WebSocketStream::from_raw_socket(node, Role::Client, Some(config)).await;
    let code = loop {
        tokio::select! {
            message = browser.next() => {
                let Some(Ok(message)) = message else { return };
                let closed = message.is_close();
                if !matches!(time::timeout(SOCKET_LIMITS.send_timeout, node.send(message)).await, Ok(Ok(()))) || closed {
                    return;
                }
            }
            message = node.next() => {
                match message {
                    Some(Ok(message)) => {
                        let closed = message.is_close();
                        if !matches!(time::timeout(SOCKET_LIMITS.send_timeout, browser.send(message)).await, Ok(Ok(()))) || closed {
                            return;
                        }
                    }
                    Some(Err(SocketError::Io(error))) => break ended(close_code(&error)),
                    _ => break ended(CloseCode::LinkLost),
                }
            }
        }
    };
    let _ = time::timeout(
        SOCKET_LIMITS.close_timeout,
        close_with_reason(
            &mut browser,
            code.websocket_code().into(),
            code.websocket_reason(),
        ),
    )
    .await;
}

/// Relays one ACP client over the channel `opened` opens, until the node's
/// side ends or `lost` resolves, and answers why: [`CloseCode::Normal`] when
/// the node ended it.
async fn relay_acp(
    opened: impl Future<Output = Result<Channel, LinkError>>,
    input: impl futures_lite::AsyncRead + Unpin,
    output: &mut (impl futures_lite::AsyncWrite + Unpin),
    lost: impl Future<Output = CloseCode>,
) -> CloseCode {
    let relayed = async {
        let channel = match opened.await {
            Ok(channel) => channel,
            Err(error) => return error.close_code(),
        };
        let (from_node, mut to_node) = split(channel);
        let upstream = async {
            if copy(input, &mut to_node).await.is_ok() {
                let _ = to_node.close().await;
            }
            future::pending().await
        };
        match future::or(copy(from_node, output), upstream).await {
            Ok(_) => CloseCode::Normal,
            Err(error) => close_code(&error),
        }
    };
    future::or(relayed, lost).await
}

/// Why a channel's read or write failed: the link's own code when the link
/// ended, and a lost link for any other failure of the transport.
pub(crate) fn close_code(error: &io::Error) -> CloseCode {
    error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<LinkError>())
        .map_or(CloseCode::LinkLost, LinkError::close_code)
}

/// What a request hears when no channel to its node opened, for `code`.
fn refused(code: &CloseCode) -> Response {
    match code {
        CloseCode::PolicyDenied
        | CloseCode::Revoked
        | CloseCode::Removed
        | CloseCode::LinkDisabled => (StatusCode::FORBIDDEN, NODE_REFUSED).into_response(),
        _ => (StatusCode::SERVICE_UNAVAILABLE, LINK_LOST).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;
    use std::io;
    use std::pin::{Pin, pin};
    use std::task::{Context, Poll};

    use axum::body::Body;
    use axum::extract::Request;
    use caudra_link::{CloseCode, LinkError};
    use futures_util::{FutureExt, SinkExt, StreamExt};
    use http::{Response, StatusCode, Version};
    use hyper::body::Incoming;
    use hyper::server::conn::http1;
    use hyper::service::service_fn;
    use hyper_util::rt::TokioIo;
    use test_case::test_case;
    use tokio::io::{AsyncRead, AsyncWrite, ReadBuf, duplex};
    use tokio::runtime::Builder;
    use tokio::sync::{mpsc, watch};
    use tokio::time::timeout;
    use tokio_tungstenite::WebSocketStream;
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Role};

    use super::{POLICY_REVISION_HEADER, SOCKET_LIMITS, once_told, relay_websocket, send};

    const PIPE_BYTES: usize = 4096;
    const TOLD_REVISION: u64 = 3;
    const ANSWERED_REVISION: u64 = 4;
    const NODE_PATH: &str = "/api/sessions";
    const NODE_STATUS: StatusCode = StatusCode::OK;
    const LARGE_FRAME_BYTES: usize = SOCKET_LIMITS.max_frame_bytes + 1;
    const FRAME_BYTE: u8 = b'x';
    const POLICY_CODE: u16 = 1008;
    const OFF_REASON: &str = "linking turned off in the TUI";

    /// A browser's HTTP/2 or HTTP/3 request reaches a node as the HTTP/1.1
    /// one the link carries.
    #[test_case(Version::HTTP_2; "http2")]
    #[test_case(Version::HTTP_3; "http3")]
    fn request_crosses_a_link_as_http_1_1(version: Version) {
        Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let (hub, node) = duplex(PIPE_BYTES);
                let (seen, mut versions) = mpsc::unbounded_channel();
                let serving = tokio::spawn(http1::Builder::new().serve_connection(
                    TokioIo::new(node),
                    service_fn(move |request: Request<Incoming>| {
                        let _ = seen.send(request.version());
                        async {
                            let mut response = Response::new(Body::empty());
                            *response.status_mut() = NODE_STATUS;
                            Ok::<_, Infallible>(response)
                        }
                    }),
                ));
                let request = Request::get(NODE_PATH)
                    .version(version)
                    .body(Body::empty())
                    .unwrap();

                let response = timeout(SOCKET_LIMITS.send_timeout, send(hub, request))
                    .await
                    .unwrap()
                    .unwrap();

                assert_eq!(response.status(), NODE_STATUS);
                assert_eq!(versions.recv().await, Some(Version::HTTP_11));
                serving.abort();
            });
    }

    #[test_case(true; "to_browser")]
    #[test_case(false; "to_node")]
    fn websocket_relay_preserves_browser_frames_larger_than_acp_and_close_reasons(
        to_browser: bool,
    ) {
        Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let (browser, browser_peer) = duplex(PIPE_BYTES);
                let (node, node_peer) = duplex(PIPE_BYTES);
                let mut browser =
                    WebSocketStream::from_raw_socket(browser, Role::Client, None).await;
                let mut node = WebSocketStream::from_raw_socket(node, Role::Server, None).await;
                let relay = tokio::spawn(relay_websocket(browser_peer, node_peer, |code| code));
                let payload = Message::Binary(vec![FRAME_BYTE; LARGE_FRAME_BYTES].into());
                let (sending, receiving) = if to_browser {
                    (&mut node, &mut browser)
                } else {
                    (&mut browser, &mut node)
                };
                let (sent, received) = timeout(SOCKET_LIMITS.send_timeout, async {
                    tokio::join!(sending.send(payload.clone()), receiving.next())
                })
                .await
                .unwrap();
                sent.unwrap();
                assert_eq!(received.unwrap().unwrap(), payload);
                let close = Message::Close(Some(CloseFrame {
                    code: POLICY_CODE.into(),
                    reason: OFF_REASON.into(),
                }));
                sending.send(close.clone()).await.unwrap();
                assert_eq!(
                    timeout(SOCKET_LIMITS.close_timeout, receiving.next())
                        .await
                        .unwrap()
                        .unwrap()
                        .unwrap(),
                    close
                );
                timeout(SOCKET_LIMITS.close_timeout, relay)
                    .await
                    .unwrap()
                    .unwrap();
            });
    }

    struct ClosedChannel(CloseCode);

    impl AsyncRead for ClosedChannel {
        fn poll_read(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            _: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            Poll::Ready(Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                LinkError::Closed(self.0.clone()),
            )))
        }
    }

    impl AsyncWrite for ClosedChannel {
        fn poll_write(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            data: &[u8],
        ) -> Poll<io::Result<usize>> {
            Poll::Ready(Ok(data.len()))
        }
        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    #[test_case(true; "told")]
    #[test_case(false; "link_ended")]
    fn an_answer_waits_for_the_policy_it_depends_on_until_told_or_the_link_ends(told: bool) {
        Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let (policy, heard) = watch::channel(TOLD_REVISION);
                let mut response = Response::new(Body::empty());
                response
                    .headers_mut()
                    .insert(POLICY_REVISION_HEADER, ANSWERED_REVISION.into());
                let mut answer = pin!(once_told(response, heard));

                assert!((&mut answer).now_or_never().is_none());
                if told {
                    policy.send_replace(ANSWERED_REVISION);
                } else {
                    drop(policy);
                }
                let answered = timeout(SOCKET_LIMITS.send_timeout, answer).await.unwrap();

                assert!(answered.headers().get(POLICY_REVISION_HEADER).is_none());
            });
    }

    #[test_case(CloseCode::LinkDisabled; "off")]
    #[test_case(CloseCode::Revoked; "revoked")]
    #[test_case(CloseCode::Removed; "removed")]
    #[test_case(CloseCode::PolicyDenied; "policy")]
    fn websocket_relay_keeps_the_typed_channel_close(code: CloseCode) {
        Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let (browser, peer) = duplex(PIPE_BYTES);
                let mut browser =
                    WebSocketStream::from_raw_socket(browser, Role::Client, None).await;
                let relay =
                    tokio::spawn(relay_websocket(peer, ClosedChannel(code.clone()), |code| {
                        code
                    }));
                let closed = timeout(SOCKET_LIMITS.close_timeout, browser.next())
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    closed,
                    Message::Close(Some(CloseFrame {
                        code: code.websocket_code().into(),
                        reason: code.websocket_reason().into()
                    }))
                );
                browser.flush().await.unwrap();
                timeout(SOCKET_LIMITS.close_timeout, relay)
                    .await
                    .unwrap()
                    .unwrap();
            });
    }
}
