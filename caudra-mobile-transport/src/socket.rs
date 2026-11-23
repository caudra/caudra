//! A socket's life: its opening, checked before anything goes out; a
//! session to its host, within the dialer's opening time; the extended
//! `CONNECT`, decided on the answer's fields alone; then messages both
//! ways until the close handshake, bounded from whichever side starts it,
//! or until the stream ends.

use std::collections::HashMap;
use std::io;
use std::ops::RangeInclusive;
use std::pin::pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use caudra_h3::{Carried, OpenError, Unanswered, websocket_opening};
use futures_util::stream::SplitSink;
use futures_util::{SinkExt, StreamExt};
use http::header::{ORIGIN, SEC_WEBSOCKET_EXTENSIONS, SEC_WEBSOCKET_PROTOCOL};
use http::{HeaderMap, HeaderName, HeaderValue, Request};
use quinn::{ConnectionError, TransportErrorCode};
use rustls::AlertDescription;
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc::{self, UnboundedReceiver};
use tokio::time::{self, Instant};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Role};
use url::Url;

use crate::pool::Lease;
use crate::{
    Dialer, MAX_BUFFERED, MAX_QUEUED_MESSAGES, SocketError, SocketEvent, SocketListener, Unreached,
};

const SECURE_WEBSOCKET: &str = "wss";
const HTTPS: &str = "https";
const PROTOCOL_SEPARATOR: &str = ", ";
/// What a subprotocol, an HTTP token, must not hold (RFC 9110 section 5.6.2).
const DELIMITERS: &str = "\"(),/:;<=>?@[\\]{}";
/// What starts a pseudo-header's name (RFC 9114 section 4.3).
const PSEUDO_HEADER: char = ':';
/// The fields the opening itself sets, or that HTTP/3 forbids (RFC 9114
/// section 4.2), which the app may not send.
const REFUSED_FIELDS: &[&str] = &[
    "sec-websocket-version",
    "sec-websocket-protocol",
    "sec-websocket-extensions",
    "connection",
    "upgrade",
    "host",
    "te",
    "transfer-encoding",
    "keep-alive",
    "proxy-connection",
];
/// The parts of a URL a socket refuses it for.
const URL_SYNTAX: &str = "syntax";
const URL_SCHEME: &str = "scheme";
const URL_FRAGMENT: &str = "fragment";
const URL_HOST: &str = "host";
const URL_PORT: &str = "port";
/// Where QUIC's codes for TLS alerts start (RFC 9001 section 4.8).
const CRYPTO_ERROR: u64 = 0x100;
pub(crate) const NORMAL_CLOSURE: u16 = 1000;
pub(crate) const GOING_AWAY: u16 = 1001;
/// What a close frame without a code reads as.
pub(crate) const NO_STATUS: u16 = 1005;
/// A socket that ended without a close handshake.
pub(crate) const ABNORMAL_CLOSURE: u16 = 1006;
/// The codes besides [`NORMAL_CLOSURE`] a socket closes with, as a
/// WebSocket's `close` takes.
const APPLICATION_CODES: RangeInclusive<u16> = 3000..=4999;
const MAX_REASON_BYTES: usize = 123;
pub(crate) const TIMED_OUT: &str = "the opening did not go out in time";
const UNANSWERED_IN_TIME: &str = "the server did not answer the opening in time";

pub(crate) enum Command {
    Send(Message),
    Close(Option<CloseFrame>),
}

/// An opening checked as a WebSocket's constructor checks it.
pub(crate) struct Opening {
    request: Request<()>,
    host: String,
    port: u16,
    protocols: Vec<String>,
}

impl Opening {
    pub(crate) fn new(
        url: &str,
        protocols: Vec<String>,
        headers: &HashMap<String, String>,
    ) -> Result<Self, SocketError> {
        let invalid = |part: &str| SocketError::Url {
            part: part.to_owned(),
        };
        let target = Url::parse(url).map_err(|_| invalid(URL_SYNTAX))?;
        if target.scheme() != SECURE_WEBSOCKET {
            return Err(invalid(URL_SCHEME));
        }
        if target.fragment().is_some() {
            return Err(invalid(URL_FRAGMENT));
        }
        let host = target
            .host_str()
            .ok_or_else(|| invalid(URL_HOST))?
            .to_owned();
        let port = target
            .port_or_known_default()
            .ok_or_else(|| invalid(URL_PORT))?;
        let mut opening = websocket_opening(&target).ok_or_else(|| invalid(URL_SCHEME))?;
        let fields = opening.headers_mut().ok_or_else(|| invalid(URL_SYNTAX))?;
        add_fields(fields, &target, headers)?;
        if !protocols.is_empty() {
            fields.insert(SEC_WEBSOCKET_PROTOCOL, offered(&protocols)?);
        }
        Ok(Self {
            request: opening.body(()).map_err(|_| invalid(URL_SYNTAX))?,
            host,
            port,
            protocols,
        })
    }

    /// The extended `CONNECT` the opening sends, anew for each try.
    fn request(&self) -> Request<()> {
        let mut request = Request::new(());
        request.method_mut().clone_from(self.request.method());
        request.uri_mut().clone_from(self.request.uri());
        request.headers_mut().clone_from(self.request.headers());
        request
            .extensions_mut()
            .clone_from(self.request.extensions());
        request
    }
}

/// Adds `headers` to `fields`, refusing those a request may not carry, and
/// the origin of `target` as `Origin` unless they name one.
pub(crate) fn add_fields(
    fields: &mut HeaderMap,
    target: &Url,
    headers: &HashMap<String, String>,
) -> Result<(), SocketError> {
    for (name, value) in headers {
        let refused = || SocketError::Field { name: name.clone() };
        let field = HeaderName::try_from(name).map_err(|_| refused())?;
        if name.starts_with(PSEUDO_HEADER) || REFUSED_FIELDS.contains(&field.as_str()) {
            return Err(refused());
        }
        fields.append(field, HeaderValue::try_from(value).map_err(|_| refused())?);
    }
    if !fields.contains_key(ORIGIN) {
        let origin = origin(target).ok_or_else(|| SocketError::Url {
            part: URL_HOST.to_owned(),
        })?;
        fields.insert(ORIGIN, origin);
    }
    Ok(())
}

/// The origin a page at `target` would send, as `https:`.
fn origin(target: &Url) -> Option<HeaderValue> {
    let mut page = target.clone();
    page.set_scheme(HTTPS).ok()?;
    HeaderValue::try_from(page.origin().ascii_serialization()).ok()
}

/// `protocols` as one field value, refused as a WebSocket's constructor
/// refuses them: each a token, none twice.
fn offered(protocols: &[String]) -> Result<HeaderValue, SocketError> {
    let refused = |at: usize| SocketError::Protocol {
        index: u32::try_from(at).unwrap_or(u32::MAX),
    };
    for (at, protocol) in protocols.iter().enumerate() {
        let token = !protocol.is_empty()
            && protocol
                .chars()
                .all(|c| c.is_ascii_graphic() && !DELIMITERS.contains(c));
        if !token || protocols[..at].contains(protocol) {
            return Err(refused(at));
        }
    }
    HeaderValue::try_from(protocols.join(PROTOCOL_SEPARATOR)).map_err(|_| refused(0))
}

/// The close frame `close_with(code, reason)` sends, refused as a
/// WebSocket's `close` refuses it. A reason without a code closes normally.
pub(crate) fn closing_frame(
    code: Option<u16>,
    reason: String,
) -> Result<Option<CloseFrame>, SocketError> {
    if let Some(code) = code
        && code != NORMAL_CLOSURE
        && !APPLICATION_CODES.contains(&code)
    {
        return Err(SocketError::CloseCode { code });
    }
    if reason.len() > MAX_REASON_BYTES {
        return Err(SocketError::CloseReason);
    }
    if code.is_none() && reason.is_empty() {
        return Ok(None);
    }
    Ok(Some(CloseFrame {
        code: code.unwrap_or(NORMAL_CLOSURE).into(),
        reason: reason.into(),
    }))
}

/// Why a socket did not open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Failure {
    /// The opening never went out.
    Unanswered {
        unreached: Unreached,
        reason: String,
    },
    /// The opening went out: the server refused it, answered one the socket
    /// cannot take, or never answered.
    Answered,
}

impl Failure {
    pub(crate) fn unresolved(error: io::Error) -> Self {
        Self::Unanswered {
            unreached: Unreached::Name,
            reason: error.to_string(),
        }
    }

    fn timed_out() -> Self {
        Self::Unanswered {
            unreached: Unreached::TimedOut,
            reason: TIMED_OUT.to_owned(),
        }
    }
}

impl From<Unanswered> for Failure {
    fn from(error: Unanswered) -> Self {
        match error {
            Unanswered::TimedOut => Self::timed_out(),
            error => Self::Unanswered {
                unreached: unreached(&error),
                reason: error.to_string(),
            },
        }
    }
}

impl From<OpenError> for Failure {
    fn from(error: OpenError) -> Self {
        match error {
            OpenError::Unanswered(error) => error.into(),
            OpenError::Lost(_) | OpenError::Refused { .. } => Self::Answered,
        }
    }
}

fn unreached(error: &Unanswered) -> Unreached {
    match error {
        Unanswered::NoAddress => Unreached::Name,
        Unanswered::NoExtendedConnect => Unreached::NoExtendedConnect,
        Unanswered::TimedOut => Unreached::TimedOut,
        Unanswered::Connection(ConnectionError::TransportError(error))
            if is_certificate_alert(error.code) =>
        {
            Unreached::Certificate
        }
        Unanswered::Endpoint(_)
        | Unanswered::Connect(_)
        | Unanswered::Connection(_)
        | Unanswered::Session(_)
        | Unanswered::Draining
        | Unanswered::NoStream(_) => Unreached::Connection,
    }
}

/// Whether `code` carries the TLS alert of a certificate that failed.
fn is_certificate_alert(code: TransportErrorCode) -> bool {
    u64::from(code)
        .checked_sub(CRYPTO_ERROR)
        .and_then(|alert| u8::try_from(alert).ok())
        .is_some_and(|alert| {
            matches!(
                AlertDescription::from(alert),
                AlertDescription::BadCertificate
                    | AlertDescription::UnsupportedCertificate
                    | AlertDescription::CertificateRevoked
                    | AlertDescription::CertificateExpired
                    | AlertDescription::CertificateUnknown
                    | AlertDescription::UnknownCA
            )
        })
}

/// The subprotocol the server chose, if any, which must be one `offered`,
/// in an answer that names no extension, as none was offered.
fn accepted(headers: &HeaderMap, offered: &[String]) -> Result<String, Failure> {
    if headers.contains_key(SEC_WEBSOCKET_EXTENSIONS) {
        return Err(Failure::Answered);
    }
    let mut chosen = headers.get_all(SEC_WEBSOCKET_PROTOCOL).iter();
    let protocol = match (chosen.next(), chosen.next()) {
        (None, _) => return Ok(String::new()),
        (Some(protocol), None) => protocol,
        (Some(_), Some(_)) => return Err(Failure::Answered),
    };
    protocol
        .to_str()
        .ok()
        .map(str::trim)
        .filter(|protocol| offered.iter().any(|offer| offer == protocol))
        .map(str::to_owned)
        .ok_or(Failure::Answered)
}

/// The socket `opening` opens through `dialer`, the subprotocol the server
/// chose, and the socket's hold on its session. The opening must go out
/// within the dialer's opening time, a session and a request stream for it
/// included, and the answer come within its answer time after. An opening
/// a draining session never sent goes once more on a new one, within the
/// same opening time. A session that lost an opening, or left it
/// unanswered, takes no later ones.
async fn opened(
    dialer: &Dialer,
    opening: &Opening,
) -> Result<(WebSocketStream<Carried>, String, Lease), Failure> {
    let timing = dialer.timing();
    let deadline = Instant::now() + timing.open_within;
    let mut redialed = false;
    let (sent, lease) = loop {
        let lease = time::timeout_at(deadline, dialer.lease(&opening.host, opening.port))
            .await
            .map_err(|_| Failure::timed_out())??;
        match lease.session().send(opening.request(), deadline).await {
            Ok(sent) => break (sent, lease),
            Err(OpenError::Unanswered(Unanswered::Draining)) if !redialed => {
                dialer.forget(&lease);
                redialed = true;
            }
            Err(error) => {
                if matches!(error, OpenError::Lost(_)) {
                    dialer.forget(&lease);
                }
                return Err(error.into());
            }
        }
    };
    let answered = time::timeout(timing.answer_within, sent.answer())
        .await
        .unwrap_or_else(|_| Err(OpenError::Lost(UNANSWERED_IN_TIME.to_owned())));
    if matches!(answered, Err(OpenError::Lost(_))) {
        dialer.forget(&lease);
    }
    let opened = answered?;
    let protocol = accepted(&opened.headers, &opening.protocols)?;
    let socket = WebSocketStream::from_raw_socket(opened.socket, Role::Client, None).await;
    Ok((socket, protocol, lease))
}

/// Opens `opening` through `dialer`, then carries messages between the
/// socket and `commands` and `listener` until it ends. Whatever `commands`
/// sends before the socket opened waits until it did. What is sent and not
/// yet written counts in `backlog`.
pub(crate) async fn run(
    dialer: Dialer,
    opening: Opening,
    mut commands: UnboundedReceiver<Command>,
    backlog: Arc<Backlog>,
    listener: Box<dyn SocketListener>,
) {
    let mut held = Vec::new();
    let opened = {
        let mut opening = pin!(opened(&dialer, &opening));
        loop {
            tokio::select! {
                opened = &mut opening => break Some(opened),
                command = commands.recv() => match command {
                    Some(Command::Send(message)) => held.push(message),
                    Some(Command::Close(_)) | None => break None,
                },
            }
        }
    };
    let last = match opened {
        None | Some(Err(Failure::Answered)) => lost(),
        Some(Err(Failure::Unanswered { unreached, reason })) => {
            SocketEvent::Unanswered { unreached, reason }
        }
        Some(Ok((socket, protocol, lease))) => {
            listener.on_event(SocketEvent::Opened {
                protocol,
                direct: lease.direct(),
            });
            let ended = carry(
                socket,
                held,
                &mut commands,
                &backlog,
                listener.as_ref(),
                dialer.timing().closing_within,
            )
            .await;
            drop(lease);
            ended
        }
    };
    listener.on_event(last);
}

fn lost() -> SocketEvent {
    SocketEvent::Closed {
        code: ABNORMAL_CLOSURE,
        reason: String::new(),
        clean: false,
    }
}

/// Carries messages until the socket ends, and how it ended: what the
/// server's close frame said once both sides sent theirs, and ours, or our
/// reply to theirs, went out whole, else lost. A socket whose `commands`
/// end closes as going away. The close handshake, from either side, has
/// `closing_within` from its start, however stalled the writes before it
/// are. Commands are taken before what the server sent, so whatever the
/// app sent before the server's close frame came is written first.
async fn carry(
    socket: WebSocketStream<Carried>,
    held: Vec<Message>,
    commands: &mut UnboundedReceiver<Command>,
    backlog: &Backlog,
    listener: &dyn SocketListener,
    closing_within: Duration,
) -> SocketEvent {
    let (sink, mut stream) = socket.split();
    let (outgoing, queued) = mpsc::unbounded_channel();
    for message in held {
        let _ = outgoing.send(message);
    }
    let mut outgoing = Some(outgoing);
    let mut writing = pin!(write(sink, queued, backlog));
    let mut written = None;
    let mut deadline = pin!(time::sleep(closing_within));
    let mut heard = None;
    loop {
        tokio::select! {
            biased;
            () = &mut deadline, if outgoing.is_none() => break,
            command = commands.recv(), if outgoing.is_some() => {
                let closing = match command {
                    Some(Command::Send(message)) => {
                        send(&outgoing, message);
                        continue;
                    }
                    Some(Command::Close(frame)) => frame,
                    None => Some(CloseFrame {
                        code: GOING_AWAY.into(),
                        reason: "".into(),
                    }),
                };
                send(&outgoing, Message::Close(closing));
                outgoing = None;
                deadline.as_mut().reset(Instant::now() + closing_within);
            },
            sink = &mut writing, if written.is_none() => written = Some(sink),
            message = stream.next() => match message {
                Some(Ok(Message::Text(text))) => listener.on_event(SocketEvent::Text {
                    text: text.as_str().to_owned(),
                }),
                Some(Ok(Message::Binary(data))) => listener.on_event(SocketEvent::Binary {
                    data: data.to_vec(),
                }),
                Some(Ok(Message::Close(frame))) => {
                    heard = Some(closed(frame));
                    if outgoing.take().is_some() {
                        deadline.as_mut().reset(Instant::now() + closing_within);
                    }
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_))) => {}
                Some(Err(_)) | None => break,
            },
        }
    }
    let Some(heard) = heard else {
        return lost();
    };
    let replied = time::timeout_at(deadline.deadline(), async move {
        let mut sink = match written {
            Some(sink) => sink,
            None => writing.await,
        };
        let flushed = sink.close().await.is_ok();
        if flushed && let Ok(mut socket) = sink.reunite(stream) {
            let _ = socket.get_mut().shutdown().await;
        }
        flushed
    })
    .await;
    if replied == Ok(true) { heard } else { lost() }
}

fn send(outgoing: &Option<mpsc::UnboundedSender<Message>>, message: Message) {
    if let Some(outgoing) = outgoing {
        let _ = outgoing.send(message);
    }
}

/// Writes what `queued` holds in turn until it ends or a write fails,
/// taking each message the app sent off `backlog` once written, and gives
/// the sink back.
async fn write(
    mut sink: SplitSink<WebSocketStream<Carried>, Message>,
    mut queued: UnboundedReceiver<Message>,
    backlog: &Backlog,
) -> SplitSink<WebSocketStream<Carried>, Message> {
    while let Some(message) = queued.recv().await {
        let counted = match &message {
            Message::Text(_) | Message::Binary(_) => Some(message.len() as u64),
            Message::Close(_) | Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => None,
        };
        let sent = sink.send(message).await;
        if let Some(bytes) = counted {
            backlog.written(bytes);
        }
        if sent.is_err() {
            break;
        }
    }
    sink
}

/// What a socket holds of the messages the app sent and the server has not
/// yet taken, bounded by [`MAX_BUFFERED`] payload bytes and
/// [`MAX_QUEUED_MESSAGES`] messages.
#[derive(Default)]
pub(crate) struct Backlog(Mutex<Queued>);

#[derive(Default)]
struct Queued {
    bytes: u64,
    messages: u64,
}

impl Backlog {
    fn queued(&self) -> MutexGuard<'_, Queued> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes a message of `bytes` on, unless it would go past a bound.
    pub(crate) fn queue(&self, bytes: u64) -> Result<(), SocketError> {
        let mut queued = self.queued();
        if queued.messages >= MAX_QUEUED_MESSAGES || bytes > MAX_BUFFERED - queued.bytes {
            return Err(SocketError::Backlogged {
                buffered: queued.bytes,
                messages: queued.messages,
            });
        }
        queued.bytes += bytes;
        queued.messages += 1;
        Ok(())
    }

    /// Takes a message of `bytes` off, as it was written or never will be.
    pub(crate) fn written(&self, bytes: u64) {
        let mut queued = self.queued();
        queued.bytes -= bytes;
        queued.messages -= 1;
    }

    pub(crate) fn bytes(&self) -> u64 {
        self.queued().bytes
    }
}

fn closed(frame: Option<CloseFrame>) -> SocketEvent {
    let (code, reason) = frame.map_or((NO_STATUS, String::new()), |frame| {
        (u16::from(frame.code), frame.reason.as_str().to_owned())
    });
    SocketEvent::Closed {
        code,
        reason,
        clean: true,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use h3::ext::Protocol;
    use http::header::{ORIGIN, SEC_WEBSOCKET_EXTENSIONS, SEC_WEBSOCKET_PROTOCOL};
    use http::{HeaderMap, HeaderName, HeaderValue, Method};
    use quinn::TransportErrorCode;
    use rustls::AlertDescription;
    use test_case::test_case;
    use tokio_tungstenite::tungstenite::protocol::CloseFrame;

    use super::{
        Failure, MAX_REASON_BYTES, NORMAL_CLOSURE, Opening, accepted, closing_frame,
        is_certificate_alert,
    };
    use crate::SocketError;

    const SOCKET_URL: &str = "wss://quiet-otter.eu.d.caudra.net/api/acp";
    const SOCKET_TARGET: &str = "https://quiet-otter.eu.d.caudra.net/api/acp";
    const SOCKET_ORIGIN: &str = "https://quiet-otter.eu.d.caudra.net";
    const PORTED_URL: &str = "wss://localhost:8443/socket";
    const PORTED_ORIGIN: &str = "https://localhost:8443";
    const OTHER_ORIGIN: &str = "https://elsewhere.example";
    const ACP: &str = "caudra.acp.v1";
    const TICKET: &str = "caudra.ticket.abc";
    const OFFERED: &str = "caudra.acp.v1, caudra.ticket.abc";
    const SECRET_PATH: &str = "wss://quiet-otter.eu.d.caudra.net/secret-path";

    fn protocols(names: &[&str]) -> Vec<String> {
        names.iter().map(|&name| name.to_owned()).collect()
    }

    fn fields(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|&(name, value)| (name.to_owned(), value.to_owned()))
            .collect()
    }

    fn refused(url: &str, protocols: Vec<String>, headers: &[(&str, &str)]) -> SocketError {
        Opening::new(url, protocols, &fields(headers))
            .err()
            .unwrap()
    }

    #[test_case("ws://quiet-otter.eu.d.caudra.net/api/acp", "scheme" ; "plain_websocket")]
    #[test_case("https://quiet-otter.eu.d.caudra.net/api/acp", "scheme" ; "https")]
    #[test_case("wss://quiet-otter.eu.d.caudra.net/api/acp#part", "fragment" ; "fragment")]
    #[test_case("not a url", "syntax" ; "not_a_url")]
    fn an_opening_takes_only_a_secure_websocket_url(url: &str, part: &str) {
        assert_eq!(
            refused(url, Vec::new(), &[]),
            SocketError::Url {
                part: part.to_owned()
            }
        );
    }

    /// The ticket goes in the protocols and the path may be secret, so no
    /// refusal tells either.
    #[test_case("ws://quiet-otter.eu.d.caudra.net/secret-path", protocols(&[TICKET]), &[] ; "url")]
    #[test_case(SECRET_PATH, protocols(&[TICKET, "a,b"]), &[] ; "protocol")]
    #[test_case(SECRET_PATH, protocols(&[TICKET]), &[("x-fine", "secret\nvalue")] ; "field_value")]
    fn a_refused_opening_tells_no_secret(
        url: &str,
        offered: Vec<String>,
        headers: &[(&str, &str)],
    ) {
        let told = refused(url, offered, headers).to_string();

        for secret in ["secret", TICKET] {
            assert!(!told.contains(secret), "{told}");
        }
    }

    #[test]
    fn an_opening_is_an_extended_connect_with_its_origin_and_protocols() {
        let opening = Opening::new(SOCKET_URL, protocols(&[ACP, TICKET]), &HashMap::new()).unwrap();

        let request = opening.request();
        assert_eq!(request.method(), Method::CONNECT);
        assert_eq!(request.uri(), SOCKET_TARGET);
        assert_eq!(
            request.extensions().get::<Protocol>(),
            Some(&Protocol::WEBSOCKET)
        );
        assert_eq!(request.headers()[ORIGIN], SOCKET_ORIGIN);
        assert_eq!(request.headers()[SEC_WEBSOCKET_PROTOCOL], OFFERED);
        assert_eq!(
            (opening.host.as_str(), opening.port),
            ("quiet-otter.eu.d.caudra.net", 443)
        );
    }

    #[test_case(PORTED_URL, &[], PORTED_ORIGIN ; "port_in_the_origin")]
    #[test_case(PORTED_URL, &[("origin", OTHER_ORIGIN)], OTHER_ORIGIN ; "named_origin_kept")]
    fn an_opening_carries_one_origin(url: &str, headers: &[(&str, &str)], expected: &str) {
        let opening = Opening::new(url, Vec::new(), &fields(headers)).unwrap();

        let request = opening.request();
        let origins: Vec<_> = request.headers().get_all(ORIGIN).iter().collect();
        assert_eq!(origins, [expected]);
    }

    #[test_case("bad name", "value" ; "name")]
    #[test_case("x-fine", "a\nb" ; "value")]
    #[test_case(":path", "/other" ; "pseudo_header")]
    #[test_case("Sec-WebSocket-Version", "8" ; "websocket_version")]
    #[test_case("sec-websocket-protocol", ACP ; "websocket_protocol")]
    #[test_case("sec-websocket-extensions", "permessage-deflate" ; "websocket_extensions")]
    #[test_case("connection", "upgrade" ; "connection")]
    #[test_case("upgrade", "websocket" ; "upgrade")]
    #[test_case("host", "elsewhere.example" ; "host")]
    #[test_case("te", "trailers" ; "te")]
    #[test_case("transfer-encoding", "chunked" ; "transfer_encoding")]
    #[test_case("keep-alive", "timeout=5" ; "keep_alive")]
    #[test_case("proxy-connection", "keep-alive" ; "proxy_connection")]
    fn an_opening_refuses_a_field_it_cannot_send(name: &str, value: &str) {
        assert_eq!(
            refused(SOCKET_URL, Vec::new(), &[(name, value)]),
            SocketError::Field {
                name: name.to_owned()
            }
        );
    }

    #[test_case(&[""], 0 ; "empty")]
    #[test_case(&[ACP, "two words"], 1 ; "space")]
    #[test_case(&["a,b"], 0 ; "delimiter")]
    #[test_case(&[ACP, TICKET, ACP], 2 ; "twice")]
    fn an_opening_refuses_protocols_a_websocket_refuses(names: &[&str], index: u32) {
        assert_eq!(
            refused(SOCKET_URL, protocols(names), &[]),
            SocketError::Protocol { index }
        );
    }

    #[test_case(None, "", None ; "nothing")]
    #[test_case(None, "bye", Some((NORMAL_CLOSURE, "bye")) ; "reason_alone")]
    #[test_case(Some(1000), "", Some((1000, "")) ; "normal")]
    #[test_case(Some(4000), "done", Some((4000, "done")) ; "application_code")]
    fn closing_sends_the_frame_a_websocket_sends(
        code: Option<u16>,
        reason: &str,
        expected: Option<(u16, &str)>,
    ) {
        let frame = closing_frame(code, reason.to_owned()).unwrap();

        let sent = frame
            .as_ref()
            .map(|frame: &CloseFrame| (u16::from(frame.code), frame.reason.as_str()));
        assert_eq!(sent, expected);
    }

    #[test_case(Some(1001), "", SocketError::CloseCode { code: 1001 } ; "reserved_code")]
    #[test_case(Some(5000), "", SocketError::CloseCode { code: 5000 } ; "past_the_application_codes")]
    #[test_case(None, &"r".repeat(MAX_REASON_BYTES + 1), SocketError::CloseReason ; "long_reason")]
    fn closing_refuses_what_a_websocket_refuses(
        code: Option<u16>,
        reason: &str,
        expected: SocketError,
    ) {
        assert_eq!(
            closing_frame(code, reason.to_owned()).unwrap_err(),
            expected
        );
    }

    #[test_case(&[], Ok("") ; "none_chosen")]
    #[test_case(&[(SEC_WEBSOCKET_PROTOCOL, ACP)], Ok(ACP) ; "one_offered")]
    #[test_case(&[(SEC_WEBSOCKET_PROTOCOL, "caudra.other")], Err(Failure::Answered) ; "one_not_offered")]
    #[test_case(&[(SEC_WEBSOCKET_PROTOCOL, OFFERED)], Err(Failure::Answered) ; "two_in_one_field")]
    #[test_case(&[(SEC_WEBSOCKET_PROTOCOL, ACP), (SEC_WEBSOCKET_PROTOCOL, TICKET)], Err(Failure::Answered) ; "two_fields")]
    #[test_case(&[(SEC_WEBSOCKET_EXTENSIONS, "permessage-deflate")], Err(Failure::Answered) ; "an_extension")]
    fn the_server_chooses_one_offered_protocol_and_no_extension(
        answered: &[(HeaderName, &str)],
        expected: Result<&str, Failure>,
    ) {
        let mut headers = HeaderMap::new();
        for (name, value) in answered {
            headers.append(name, HeaderValue::from_str(value).unwrap());
        }

        assert_eq!(
            accepted(&headers, &protocols(&[ACP, TICKET])),
            expected.map(str::to_owned)
        );
    }

    #[test_case(AlertDescription::BadCertificate, true ; "bad_certificate")]
    #[test_case(AlertDescription::UnknownCA, true ; "unknown_issuer")]
    #[test_case(AlertDescription::CertificateExpired, true ; "expired")]
    #[test_case(AlertDescription::HandshakeFailure, false ; "handshake_failure")]
    fn a_certificate_alert_is_told_apart(alert: AlertDescription, certificate: bool) {
        assert_eq!(
            is_certificate_alert(TransportErrorCode::crypto(u8::from(alert))),
            certificate
        );
    }
}
