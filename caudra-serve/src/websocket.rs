//! The WebSocket opening handshake in every form it arrives in: a `GET`
//! that asks HTTP/1.1 to upgrade (RFC 6455), and an extended `CONNECT` that
//! opens the socket on one stream of an HTTP/2 connection (RFC 8441) or an
//! HTTP/3 one (RFC 9220), which a page shares with its other requests.

use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};

use axum::body::Body;
use axum::extract::Request;
use axum::handler::Handler;
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodFilter, MethodRouter, on};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use http::header::{
    CONNECTION, SEC_WEBSOCKET_ACCEPT, SEC_WEBSOCKET_KEY, SEC_WEBSOCKET_PROTOCOL,
    SEC_WEBSOCKET_VERSION, UPGRADE,
};
use http::{HeaderMap, HeaderValue, Method, Request as HttpRequest, StatusCode, Version};
use hyper::ext::Protocol;
use hyper::upgrade::OnUpgrade;
use hyper_util::rt::TokioIo;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::oneshot;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;

use crate::acp_socket::single;
use crate::lifetime::{Hold, Lifetime};
use crate::link::PROTOCOL_HEADER;

pub(crate) const WEBSOCKET: &str = "websocket";
pub(crate) const CONNECTION_UPGRADE: &str = "upgrade";
pub(crate) const WEBSOCKET_VERSION: &str = "13";
const TOKEN_SEPARATOR: char = ',';
const NOT_A_WEBSOCKET: &str = "This route takes only a WebSocket upgrade\n";
const BAD_KEY: &str = "Send one Sec-WebSocket-Key: 16 random bytes in base64\n";
const OTHER_VERSION: &str = "This server speaks WebSocket version 13 only\n";
/// RFC 6455: the key is a random 16-byte value.
const KEY_BYTES: usize = 16;

/// Why a request is not a WebSocket opening handshake this server takes.
#[derive(Debug)]
pub(crate) enum Refusal {
    NotAWebSocket,
    BadKey,
    OtherVersion,
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        match self {
            Self::NotAWebSocket => (StatusCode::BAD_REQUEST, NOT_A_WEBSOCKET).into_response(),
            Self::BadKey => (StatusCode::BAD_REQUEST, BAD_KEY).into_response(),
            Self::OtherVersion => (
                StatusCode::UPGRADE_REQUIRED,
                [(SEC_WEBSOCKET_VERSION, WEBSOCKET_VERSION)],
                OTHER_VERSION,
            )
                .into_response(),
        }
    }
}

/// A socket route: a `GET` over HTTP/1.1, a `CONNECT` over HTTP/2.
pub(crate) fn route<H, T, S>(handler: H) -> MethodRouter<S>
where
    H: Handler<T, S>,
    T: 'static,
    S: Clone + Send + Sync + 'static,
{
    on(MethodFilter::GET.or(MethodFilter::CONNECT), handler)
}

/// An opening handshake this server takes: over HTTP/1.1, with the key its
/// answer proves it read; over HTTP/2, whose answer proves nothing.
pub(crate) struct Opening {
    accept: Option<HeaderValue>,
}

/// The request's opening handshake, when it is one of the version this
/// server speaks: over HTTP/1.1 with one key of the size RFC 6455 sets.
pub(crate) fn opening(request: &Request) -> Result<Opening, Refusal> {
    let headers = request.headers();
    if *request.method() == Method::CONNECT {
        if request.extensions().get::<Protocol>().map(Protocol::as_str) != Some(WEBSOCKET) {
            return Err(Refusal::NotAWebSocket);
        }
        check_version(headers)?;
        return Ok(Opening { accept: None });
    }
    let has_token = |name, token: &str| {
        headers.get_all(name).iter().any(|value| {
            value.to_str().is_ok_and(|value| {
                value
                    .split(TOKEN_SEPARATOR)
                    .any(|part| part.trim().eq_ignore_ascii_case(token))
            })
        })
    };
    if !(*request.method() == Method::GET
        && has_token(CONNECTION, CONNECTION_UPGRADE)
        && has_token(UPGRADE, WEBSOCKET))
    {
        return Err(Refusal::NotAWebSocket);
    }
    check_version(headers)?;
    let key = single(headers, SEC_WEBSOCKET_KEY).ok_or(Refusal::BadKey)?;
    match STANDARD.decode(key) {
        Ok(nonce) if nonce.len() == KEY_BYTES => {
            let accept = HeaderValue::try_from(derive_accept_key(key.as_bytes()))
                .map_err(|_| Refusal::BadKey)?;
            Ok(Opening {
                accept: Some(accept),
            })
        }
        _ => Err(Refusal::BadKey),
    }
}

fn check_version(headers: &HeaderMap) -> Result<(), Refusal> {
    match single(headers, SEC_WEBSOCKET_VERSION) {
        Some(WEBSOCKET_VERSION) => Ok(()),
        _ => Err(Refusal::OtherVersion),
    }
}

impl Opening {
    /// The answer that opens the socket, with `protocol` as the subprotocol
    /// chosen when the route has one, and the socket that opens once the
    /// answer went out. Over HTTP/2 and HTTP/3 the socket holds its
    /// connection open, as the connection carries it.
    pub(crate) fn accept(
        self,
        request: &mut Request,
        protocol: Option<&'static str>,
    ) -> (Response, Upgrading) {
        let mut response = match self.accept {
            Some(accept) => {
                let mut response = switching(WEBSOCKET);
                response.headers_mut().insert(SEC_WEBSOCKET_ACCEPT, accept);
                response
            }
            None => Response::new(Body::empty()),
        };
        if let Some(protocol) = protocol {
            response
                .headers_mut()
                .insert(SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static(protocol));
        }
        let upgrading = Upgrading {
            upgrade: upgrade_of(request),
            held: held(request),
        };
        (response, upgrading)
    }
}

/// Whether a connection of `version` carries its sockets as streams among
/// its requests, rather than handing itself over to one.
pub(crate) fn carries_sockets(version: Version) -> bool {
    matches!(version, Version::HTTP_2 | Version::HTTP_3)
}

/// What keeps the connection of `request` open while its socket lives: an
/// HTTP/1.1 connection hands its socket over and ends, an HTTP/2 or HTTP/3
/// one carries it.
pub(crate) fn held(request: &Request) -> Option<Hold> {
    carries_sockets(request.version())
        .then(|| {
            request
                .extensions()
                .get::<Lifetime>()
                .map(Lifetime::hold_open)
        })
        .flatten()
}

/// The answer that switches an HTTP/1.1 connection to `protocol`.
pub(crate) fn switching(protocol: &'static str) -> Response {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
    let headers = response.headers_mut();
    headers.insert(UPGRADE, HeaderValue::from_static(protocol));
    headers.insert(CONNECTION, HeaderValue::from_static(CONNECTION_UPGRADE));
    response
}

/// Rewrites an HTTP/2 extended `CONNECT` into the HTTP/1.1 upgrade a node
/// takes over its link, under a key of the hub's own, naming its
/// `:protocol` in [`PROTOCOL_HEADER`] so the node routes and refuses it as
/// the hub's own node does the `CONNECT`. True when it did, so the node's
/// `101` is answered as HTTP/2 answers, by [`as_opened`].
pub(crate) fn as_upgrade(request: &mut Request) -> Result<bool, getrandom::Error> {
    let Some(protocol) = request
        .extensions()
        .get::<Protocol>()
        .filter(|_| *request.method() == Method::CONNECT)
        .and_then(|protocol| HeaderValue::from_str(protocol.as_str()).ok())
    else {
        return Ok(false);
    };
    let mut nonce = [0; KEY_BYTES];
    getrandom::fill(&mut nonce)?;
    request.extensions_mut().remove::<Protocol>();
    *request.method_mut() = Method::GET;
    *request.version_mut() = Version::HTTP_11;
    let headers = request.headers_mut();
    headers.insert(PROTOCOL_HEADER, protocol);
    headers.insert(UPGRADE, HeaderValue::from_static(WEBSOCKET));
    headers.insert(CONNECTION, HeaderValue::from_static(CONNECTION_UPGRADE));
    if let Ok(key) = HeaderValue::try_from(STANDARD.encode(nonce)) {
        headers.insert(SEC_WEBSOCKET_KEY, key);
    }
    Ok(true)
}

/// On a node, turns an upgrade the hub rewrote with [`as_upgrade`] back
/// into the extended `CONNECT` it was. The accept key that proves the node
/// read the hub's key, for [`as_switched`], when it did.
pub(crate) fn as_connect(request: &mut Request) -> Option<HeaderValue> {
    let headers = request.headers_mut();
    let protocol = Protocol::from(headers.remove(PROTOCOL_HEADER)?.to_str().ok()?);
    let key = headers.remove(SEC_WEBSOCKET_KEY)?;
    let accept = HeaderValue::try_from(derive_accept_key(key.as_bytes())).ok()?;
    for name in [UPGRADE, CONNECTION] {
        headers.remove(name);
    }
    *request.method_mut() = Method::CONNECT;
    request.extensions_mut().insert(protocol);
    Some(accept)
}

/// The `101` the hub's upgrade waits for, from the success a node's route
/// answered the `CONNECT` of [`as_connect`] with. A refusal stays as it is.
pub(crate) fn as_switched(response: &mut Response, accept: HeaderValue) {
    if response.status() != StatusCode::OK {
        return;
    }
    *response.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
    let headers = response.headers_mut();
    headers.insert(UPGRADE, HeaderValue::from_static(WEBSOCKET));
    headers.insert(CONNECTION, HeaderValue::from_static(CONNECTION_UPGRADE));
    headers.insert(SEC_WEBSOCKET_ACCEPT, accept);
}

/// The HTTP/2 answer to an opening a node switched protocols for.
pub(crate) fn as_opened(response: &mut Response) {
    *response.status_mut() = StatusCode::OK;
    let headers = response.headers_mut();
    for name in [UPGRADE, CONNECTION, SEC_WEBSOCKET_ACCEPT] {
        headers.remove(name);
    }
}

/// Bytes both ways, as a socket carries them.
pub(crate) trait Duplex: AsyncRead + AsyncWrite + Send + Unpin {}

impl<T: AsyncRead + AsyncWrite + Send + Unpin> Duplex for T {}

pub(crate) type Stream = Box<dyn Duplex>;

/// Why a socket did not open once its answer went out.
#[derive(Debug, Error)]
pub(crate) enum UpgradeFailed {
    #[error(transparent)]
    Http(#[from] hyper::Error),
    #[error("the HTTP/3 stream of a socket ended before it opened")]
    Http3,
}

/// What an HTTP/3 opening carries in place of hyper's upgrade, which only
/// hyper's own connections make: the request stream, which the connection
/// hands over once the route answered with success.
#[derive(Clone)]
pub(crate) struct H3Upgrade(Arc<Mutex<Option<oneshot::Receiver<Stream>>>>);

impl H3Upgrade {
    /// The extension, and where the connection sends the stream.
    pub(crate) fn new() -> (Self, oneshot::Sender<Stream>) {
        let (opened, stream) = oneshot::channel();
        (Self(Arc::new(Mutex::new(Some(stream)))), opened)
    }
}

/// How the socket of an opening reaches the route.
pub(crate) enum Upgrade {
    Http(OnUpgrade),
    Http3(Option<oneshot::Receiver<Stream>>),
}

impl Upgrade {
    pub(crate) async fn opened(self) -> Result<Stream, UpgradeFailed> {
        match self {
            Self::Http(upgrade) => Ok(Box::new(TokioIo::new(upgrade.await?))),
            Self::Http3(Some(stream)) => stream.await.map_err(|_| UpgradeFailed::Http3),
            Self::Http3(None) => Err(UpgradeFailed::Http3),
        }
    }
}

/// Takes the upgrade of `request`, over whichever HTTP it came.
pub(crate) fn upgrade_of<B>(request: &mut HttpRequest<B>) -> Upgrade {
    match request.extensions_mut().remove::<H3Upgrade>() {
        Some(H3Upgrade(stream)) => {
            Upgrade::Http3(stream.lock().unwrap_or_else(PoisonError::into_inner).take())
        }
        None => Upgrade::Http(hyper::upgrade::on(request)),
    }
}

/// An opening whose answer is on its way.
pub(crate) struct Upgrading {
    upgrade: Upgrade,
    held: Option<Hold>,
}

impl Upgrading {
    pub(crate) async fn opened(self) -> Result<Socket, UpgradeFailed> {
        Ok(Socket {
            io: self.upgrade.opened().await?,
            _held: self.held,
        })
    }
}

/// An open socket's bytes, which keep its connection open while it lives.
pub(crate) struct Socket {
    io: Stream,
    _held: Option<Hold>,
}

impl AsyncRead for Socket {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_read(context, buffer)
    }
}

impl AsyncWrite for Socket {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.io).poll_write(context, bytes)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffers: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.io).poll_write_vectored(context, buffers)
    }

    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_flush(context)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(context)
    }
}

#[cfg(test)]
mod tests {
    use axum::body::{Body, to_bytes};
    use axum::extract::Request;
    use axum::response::IntoResponse;
    use http::header::{
        CONNECTION, SEC_WEBSOCKET_ACCEPT, SEC_WEBSOCKET_PROTOCOL, SEC_WEBSOCKET_VERSION, UPGRADE,
    };
    use http::{HeaderName, Method, StatusCode, Version};
    use hyper::ext::Protocol;
    use test_case::test_case;
    use tokio::runtime::Builder;

    use super::{
        BAD_KEY, NOT_A_WEBSOCKET, OTHER_VERSION, WEBSOCKET, WEBSOCKET_VERSION, as_connect,
        as_opened, as_switched, as_upgrade, opening,
    };

    const PATH: &str = "/api/acp?node=self";
    const UPGRADE_TOKEN: &str = "Upgrade, close";
    const VERSION_FIELD: (&str, &str) = ("sec-websocket-version", "13");
    /// The sample key of RFC 6455, and the accept key it gives.
    const KEY: &str = "dGhlIHNhbXBsZSBub25jZQ==";
    const ACCEPT: &str = "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=";
    const KEY_FIELD: &str = "sec-websocket-key";
    const PROTOCOL: &str = "caudra.acp";
    const OTHER_PROTOCOL: &str = "connect-udp";

    /// An HTTP/1.1 opening with `fields` after the ones every one needs.
    fn upgrade_request(fields: &[(&str, &str)]) -> Request {
        let mut request = Request::builder()
            .method(Method::GET)
            .uri(PATH)
            .header(CONNECTION, UPGRADE_TOKEN)
            .header(UPGRADE, WEBSOCKET);
        for (name, value) in fields {
            request = request.header(*name, *value);
        }
        request.body(Body::empty()).unwrap()
    }

    /// An HTTP/2 opening for `protocol` with `fields`.
    fn connect_request(protocol: Option<&'static str>, fields: &[(&str, &str)]) -> Request {
        let mut request = Request::builder()
            .method(Method::CONNECT)
            .version(Version::HTTP_2)
            .uri(PATH);
        for (name, value) in fields {
            request = request.header(*name, *value);
        }
        let mut request = request.body(Body::empty()).unwrap();
        if let Some(protocol) = protocol {
            request
                .extensions_mut()
                .insert(Protocol::from_static(protocol));
        }
        request
    }

    /// The status, fields and body a refusal of `request` answers with.
    fn refusal(request: &Request) -> (StatusCode, Option<String>, String) {
        let response = opening(request).err().unwrap().into_response();
        let status = response.status();
        let version = response
            .headers()
            .get(SEC_WEBSOCKET_VERSION)
            .map(|value| value.to_str().unwrap().to_owned());
        let body = Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(to_bytes(response.into_body(), usize::MAX))
            .unwrap();
        (status, version, String::from_utf8(body.to_vec()).unwrap())
    }

    #[test_case(&[] ; "no_key")]
    #[test_case(&[(KEY_FIELD, "")] ; "empty_key")]
    #[test_case(&[(KEY_FIELD, "not a key at all!!!!!==")] ; "not_base64")]
    #[test_case(&[(KEY_FIELD, "AAAAAAAAAAAAAAAAAAAA")] ; "fifteen_bytes")]
    #[test_case(&[(KEY_FIELD, "AAAAAAAAAAAAAAAAAAAAAAA=")] ; "seventeen_bytes")]
    #[test_case(&[(KEY_FIELD, "dGhlIHNhbXBsZSBub25jZQ")] ; "unpadded")]
    #[test_case(&[(KEY_FIELD, KEY), (KEY_FIELD, KEY)] ; "two_keys")]
    fn handshake_without_one_sixteen_byte_key_is_refused(key: &[(&str, &str)]) {
        let fields = [&[VERSION_FIELD], key].concat();

        assert_eq!(
            refusal(&upgrade_request(&fields)),
            (StatusCode::BAD_REQUEST, None, BAD_KEY.to_owned())
        );
    }

    #[test_case(upgrade_request(&[(KEY_FIELD, KEY)]) ; "upgrade_without_a_version")]
    #[test_case(upgrade_request(&[("sec-websocket-version", "8"), (KEY_FIELD, KEY)]) ; "upgrade_of_an_older_version")]
    #[test_case(upgrade_request(&[VERSION_FIELD, VERSION_FIELD, (KEY_FIELD, KEY)]) ; "upgrade_with_two_versions")]
    #[test_case(connect_request(Some(WEBSOCKET), &[]) ; "connect_without_a_version")]
    #[test_case(connect_request(Some(WEBSOCKET), &[("sec-websocket-version", "8")]) ; "connect_of_an_older_version")]
    fn handshake_of_another_version_names_the_one_spoken(request: Request) {
        assert_eq!(
            refusal(&request),
            (
                StatusCode::UPGRADE_REQUIRED,
                Some(WEBSOCKET_VERSION.to_owned()),
                OTHER_VERSION.to_owned()
            )
        );
    }

    #[test_case(connect_request(None, &[VERSION_FIELD]) ; "connect_without_a_protocol")]
    #[test_case(connect_request(Some(OTHER_PROTOCOL), &[VERSION_FIELD]) ; "connect_for_another_protocol")]
    #[test_case(Request::builder().uri(PATH).header(SEC_WEBSOCKET_VERSION, WEBSOCKET_VERSION).header(KEY_FIELD, KEY).body(Body::empty()).unwrap() ; "get_without_upgrade")]
    fn request_that_opens_no_websocket_is_refused(request: Request) {
        assert_eq!(
            refusal(&request),
            (StatusCode::BAD_REQUEST, None, NOT_A_WEBSOCKET.to_owned())
        );
    }

    /// HTTP/1.1 switches protocols and proves it read the key; HTTP/2 opens
    /// the stream with a plain success and no key at all.
    #[test_case(upgrade_request(&[VERSION_FIELD, (KEY_FIELD, KEY)]), StatusCode::SWITCHING_PROTOCOLS, Some(ACCEPT) ; "upgrade")]
    #[test_case(connect_request(Some(WEBSOCKET), &[VERSION_FIELD]), StatusCode::OK, None ; "connect")]
    fn opening_is_answered_in_its_own_form(
        mut request: Request,
        status: StatusCode,
        accept: Option<&str>,
    ) {
        let (response, _upgrading) = opening(&request)
            .unwrap()
            .accept(&mut request, Some(PROTOCOL));

        let field = |name: HeaderName| {
            response
                .headers()
                .get(name)
                .map(|value| value.to_str().unwrap())
        };
        assert_eq!(response.status(), status);
        assert_eq!(field(SEC_WEBSOCKET_ACCEPT), accept);
        assert_eq!(field(UPGRADE), accept.map(|_| WEBSOCKET));
        assert_eq!(field(SEC_WEBSOCKET_PROTOCOL), Some(PROTOCOL));
    }

    /// The hub hands a node an HTTP/2 opening as the HTTP/1.1 one the link
    /// carries, and the node's answer back as HTTP/2's.
    #[test]
    fn connect_opening_crosses_a_link_as_an_upgrade() {
        let mut request = connect_request(Some(WEBSOCKET), &[VERSION_FIELD]);

        assert!(as_upgrade(&mut request).unwrap());
        assert_eq!(request.method(), Method::GET);
        assert_eq!(request.headers()[UPGRADE], WEBSOCKET);
        let accept = as_connect(&mut request).unwrap();
        let (mut response, _upgrading) = opening(&request)
            .unwrap()
            .accept(&mut request, Some(PROTOCOL));
        as_switched(&mut response, accept);
        assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
        as_opened(&mut response);

        assert_eq!(response.status(), StatusCode::OK);
        for name in [UPGRADE, CONNECTION, SEC_WEBSOCKET_ACCEPT] {
            assert!(!response.headers().contains_key(name));
        }
        assert_eq!(response.headers()[SEC_WEBSOCKET_PROTOCOL], PROTOCOL);
    }

    /// The node takes an opening for another protocol as the `CONNECT` it
    /// was, so it refuses it as the hub's own node does.
    #[test]
    fn connect_for_another_protocol_crosses_a_link_to_its_refusal() {
        let mut request = connect_request(Some(OTHER_PROTOCOL), &[VERSION_FIELD]);

        assert!(as_upgrade(&mut request).unwrap());
        assert!(as_connect(&mut request).is_some());

        assert_eq!(request.method(), Method::CONNECT);
        assert_eq!(
            request.extensions().get::<Protocol>().map(Protocol::as_str),
            Some(OTHER_PROTOCOL)
        );
        assert_eq!(
            refusal(&request),
            (StatusCode::BAD_REQUEST, None, NOT_A_WEBSOCKET.to_owned())
        );
    }

    #[test]
    fn upgrade_opening_crosses_a_link_unchanged() {
        let mut request = upgrade_request(&[VERSION_FIELD, (KEY_FIELD, KEY)]);

        assert!(!as_upgrade(&mut request).unwrap());
        assert!(as_connect(&mut request).is_none());
        assert_eq!(request.method(), Method::GET);
        assert_eq!(request.headers()[KEY_FIELD], KEY);
    }
}
