use futures::{
    Future, FutureExt, StreamExt,
    channel::{mpsc, oneshot},
    future::{BoxFuture, Either, Shared, poll_fn, select},
    io::AsyncReadExt,
    stream::FuturesUnordered,
};
use serde::{Deserialize, Serialize};
use std::{
    io,
    ops::Not,
    pin::{Pin, pin},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    task::{Context, Poll},
};
use tokio_util::sync::{CancellationToken, WaitForCancellationFutureOwned};
use yamux::{Config, Connection, Mode};

use crate::{
    CloseCode, HubAddress, LinkError, MAX_HANDSHAKE, MAX_PLAINTEXT, PIPE_CAPACITY, PublicIdentity,
    Result, Session, WIRE_VERSION,
    channel::{Channel, Closures, TrackedStream},
    clock::{Clock, Liveness, SystemClock},
    control::{
        COMPUTER_NODE_FEATURE, Control, Counter, Hello, HelloAck, MAX_CONTROL_MESSAGE, Message,
        read_bytes, read_json, write_bytes, write_json,
    },
    handshake::{Permit, deadline},
    identity::Locator,
    secure::SecureIo,
};

pub const MAX_STREAMS: usize = 64;
pub const MAX_DATA_STREAMS: usize = MAX_STREAMS - 1;
const CONTROL_WIRE_ID: u32 = 1;
const READ_ONLY_NOT_NATIVE: &str = "only a native channel opens read-only";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelKind {
    Control,
    Acp,
    Http,
    Native,
    Mail,
    /// A node's global memory collections, kept in step with its hub.
    Memory,
    /// The hub library entries a managed node holds, kept in step with the
    /// hub that manages it.
    Library,
    /// The project registry of a managed node, merged into the one of the
    /// hub that manages it.
    Projects,
    /// The hub firewall profiles a managed node holds copies of, kept in
    /// step with the hub that manages it.
    Firewall,
    ComputerRevocations,
    ComputerTunnel,
    ComputerEnrollment,
    ComputerWork,
    ComputerSession,
    /// An ACP client the hub opens as its agent host, which alone may open
    /// a persistent agent's conversation.
    Agent,
}

impl ChannelKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Control => "control",
            Self::Acp => "acp",
            Self::Http => "http",
            Self::Native => "native",
            Self::Mail => "mail",
            Self::Memory => "memory",
            Self::Library => "library",
            Self::Projects => "projects",
            Self::Firewall => "firewall",
            Self::ComputerRevocations => "computer_revocations_v1",
            Self::ComputerTunnel => "computer_tunnel_v2",
            Self::ComputerEnrollment => "computer_enrollment_v3",
            Self::ComputerWork => "computer_work_v2",
            Self::ComputerSession => COMPUTER_NODE_FEATURE,
            Self::Agent => "agent",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenHeader {
    pub v: u16,
    pub kind: String,
    pub request_id: String,
    pub controller: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_version: Option<u32>,
    /// A `native` channel that only observes its session: the host refuses whatever would
    /// change it. A node that predates the field refuses the header rather than open it
    /// writable.
    #[serde(default, skip_serializing_if = "Not::not")]
    pub read_only: bool,
    /// Whom the hub opens the channel for, as the hub asserts it. `None` is the hub's own
    /// work, which a node admits only where it needs no one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_behalf_of: Option<Acting>,
}

/// Who a hub acts for when it opens a channel toward a node. A tagged object, so it can
/// carry a proof of its own later.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Acting {
    /// The hub's command line, which holds its secret.
    Cli,
    /// A device signed in to the hub, by the hub's id for it.
    Device { id: String },
    /// A process sharing the hub's state, by its instance.
    Local { instance: Locator },
}

impl OpenHeader {
    pub fn new(kind: ChannelKind, request_id: String, controller: String) -> Self {
        Self {
            v: WIRE_VERSION,
            kind: kind.as_str().into(),
            request_id,
            controller,
            session: None,
            native_version: None,
            read_only: false,
            on_behalf_of: None,
        }
    }

    pub fn on_behalf_of(self, acting: Option<Acting>) -> Self {
        Self {
            on_behalf_of: acting,
            ..self
        }
    }

    fn validate(&self, negotiated: &HelloAck) -> Result<()> {
        if self.v != WIRE_VERSION {
            return Err(LinkError::Closed(CloseCode::VersionMismatch));
        }
        if negotiated.is_local_control() || self.request_id.is_empty() || self.controller.is_empty()
        {
            return Err(LinkError::Closed(CloseCode::PolicyDenied));
        }
        match self.kind.as_str() {
            kind if kind == ChannelKind::ComputerRevocations.as_str()
                || kind == ChannelKind::ComputerSession.as_str()
                || kind == ChannelKind::ComputerWork.as_str()
                || kind == ChannelKind::ComputerEnrollment.as_str()
                || kind == ChannelKind::ComputerTunnel.as_str() =>
            {
                if !negotiated.features.contains(kind) {
                    return Err(LinkError::Closed(CloseCode::VersionMismatch));
                }
                if self.read_only
                    || self.session.is_some()
                    || self.native_version.is_some()
                    || self.on_behalf_of.is_some()
                {
                    return Err(LinkError::Closed(CloseCode::PolicyDenied));
                }
                Ok(())
            }
            "acp" | "http" | "mail" | "memory" | "library" | "projects" | "firewall" | "agent"
                if !self.read_only =>
            {
                Ok(())
            }
            "acp" | "http" | "mail" | "memory" | "library" | "projects" | "firewall" | "agent" => {
                Err(LinkError::Protocol(READ_ONLY_NOT_NATIVE))
            }
            "native"
                if self.native_version.is_some()
                    && self.native_version == negotiated.native_version =>
            {
                Ok(())
            }
            "native" => Err(LinkError::Closed(CloseCode::VersionMismatch)),
            _ => Err(LinkError::Protocol("unknown channel kind")),
        }
    }
}

/// The wire version of a header, read before its fields, which another
/// version may name differently, and the request it answers.
#[derive(Deserialize)]
struct Versioned {
    v: u16,
    #[serde(default)]
    request_id: String,
}

/// The request a peer's opening of the control channel makes. One of
/// another wire version is answered too, so the hellos that follow refuse
/// the link on both sides, each by the version the other names.
fn control_request(opened: &[u8]) -> Result<String> {
    let versioned: Versioned = serde_json::from_slice(opened)?;
    if versioned.v != WIRE_VERSION {
        return Ok(versioned.request_id);
    }
    let header: OpenHeader = serde_json::from_slice(opened)?;
    if header.kind != ChannelKind::Control.as_str()
        || header.controller.is_empty()
        || header.request_id.is_empty()
    {
        return Err(LinkError::Protocol("first stream must open control"));
    }
    Ok(header.request_id)
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum OpenResponse {
    Opened { request_id: String },
    Refused { request_id: String, code: CloseCode },
}

pub type ChannelPolicy = Arc<dyn Fn(&OpenHeader) -> Result<()> + Send + Sync>;

pub struct LinkOptions {
    pub addresses: Vec<HubAddress>,
    pub hello: Hello,
    pub link_epoch: Counter,
    pub authorize: ChannelPolicy,
}

#[derive(Debug, Clone)]
pub struct Negotiated {
    pub peer: Hello,
    pub selected: HelloAck,
}

type Ready = Shared<BoxFuture<'static, std::result::Result<Negotiated, CloseCode>>>;
type DriverFuture = BoxFuture<'static, Result<()>>;

#[derive(Clone)]
pub struct Link {
    requests: Arc<Mutex<mpsc::Sender<Request>>>,
    incoming: Arc<futures::lock::Mutex<mpsc::Receiver<(OpenHeader, Responder)>>>,
    ready: Ready,
    control: Control,
    streams: Arc<AtomicUsize>,
    closed: Arc<Termination>,
    closures: Arc<Closures>,
    liveness: Arc<Liveness>,
}

pub struct Driver {
    future: DriverFuture,
}

impl Future for Driver {
    type Output = Result<()>;
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.future.as_mut().poll(cx)
    }
}

struct Request(oneshot::Sender<TrackedStream>);
enum Decision {
    Accept(oneshot::Sender<Result<Channel>>),
    Refuse(CloseCode),
}

pub struct Responder {
    decision: oneshot::Sender<Decision>,
}

impl Responder {
    pub async fn accept(self) -> Result<Channel> {
        let (send, receive) = oneshot::channel();
        self.decision
            .send(Decision::Accept(send))
            .map_err(|_| LinkError::Closed(CloseCode::LinkLost))?;
        receive
            .await
            .map_err(|_| LinkError::Closed(CloseCode::LinkLost))?
    }

    pub fn refuse(self, code: CloseCode) -> Result<()> {
        self.decision
            .send(Decision::Refuse(code))
            .map_err(|_| LinkError::Closed(CloseCode::LinkLost))
    }
}

impl Link {
    pub fn start(session: Session, options: LinkOptions) -> Result<(Self, Driver)> {
        Self::start_with_clock(session, options, Box::new(SystemClock))
    }

    pub(crate) fn start_with_clock(
        mut session: Session,
        options: LinkOptions,
        clock: Box<dyn Clock>,
    ) -> Result<(Self, Driver)> {
        options.hello.verify_identity(&session.local)?;
        let liveness = Arc::new(Liveness::new(clock));
        session.records.liveness = liveness.clone();
        let mut config = Config::default();
        config
            .set_max_num_streams(MAX_STREAMS)
            .set_max_connection_receive_window(Some(MAX_STREAMS * PIPE_CAPACITY))
            .set_split_send_size(MAX_PLAINTEXT);
        let mode = if session.node {
            Mode::Client
        } else {
            Mode::Server
        };
        let mut connection = Connection::new(SecureIo::new(session.records), config, mode);
        let (requests, receiver) = mpsc::channel(MAX_STREAMS);
        let (incoming, channels) = mpsc::channel(MAX_DATA_STREAMS);
        let (ready_send, ready_receive) = oneshot::channel();
        let ready = ready_receive
            .map(|result| result.unwrap_or(Err(CloseCode::LinkLost)))
            .boxed()
            .shared();
        let link = Self {
            requests: Arc::new(Mutex::new(requests)),
            incoming: Arc::new(futures::lock::Mutex::new(channels)),
            ready,
            control: Control::new(),
            streams: Arc::default(),
            closed: Arc::default(),
            closures: Arc::default(),
            liveness: liveness.clone(),
        };
        let (control_send, control_receive) = oneshot::channel();
        let guard = DriverGuard {
            control: link.control.clone(),
            closed: link.closed.clone(),
            _permit: session.permit,
        };
        let driver_link = link.clone();
        let future = async move {
            let mut guard = guard;
            let mux = drive_mux(
                &mut connection,
                receiver,
                incoming,
                control_send,
                &driver_link,
                &options,
            );
            let control = async {
                let result = deadline(negotiate(
                    &driver_link,
                    control_receive,
                    session.node,
                    &session.peer,
                    &options,
                ))
                .await;
                let (stream, negotiated) = match result {
                    Ok(result) => result,
                    Err(error) => {
                        let _ = ready_send.send(Err(error.close_code()));
                        return Err(error);
                    }
                };
                let local_control = negotiated.selected.is_local_control();
                let _ = ready_send.send(Ok(negotiated));
                drive_control(
                    stream,
                    &driver_link.control,
                    &liveness,
                    &driver_link.closures,
                    local_control,
                )
                .await
            };
            let io = select(Box::pin(mux), Box::pin(control));
            let result = match select(Box::pin(io), Box::pin(driver_link.closed.wait())).await {
                Either::Left((Either::Left((result, _)) | Either::Right((result, _)), _))
                | Either::Right((result, _)) => result,
            };
            let closed_here = driver_link.closed.is_closed();
            guard.close(
                result
                    .as_ref()
                    .err()
                    .map_or(CloseCode::Normal, LinkError::close_code),
            );
            if closed_here {
                let closing = poll_fn(|cx| connection.poll_close(cx));
                select(pin!(closing), pin!(liveness.closing_deadline())).await;
            }
            result
        }
        .boxed();
        Ok((link, Driver { future }))
    }

    pub async fn ready(&self) -> Result<Negotiated> {
        self.ready.clone().await.map_err(LinkError::Closed)
    }
    pub fn control(&self) -> Control {
        self.control.clone()
    }

    fn request(&self, request: Request) -> Result<()> {
        self.requests
            .lock()
            .map_err(|_| LinkError::Closed(CloseCode::ProtocolError))?
            .try_send(request)
            .map_err(|error| {
                LinkError::Closed(if error.is_full() {
                    CloseCode::SlowConsumer
                } else {
                    CloseCode::LinkLost
                })
            })
    }

    pub(crate) async fn raw_stream(&self) -> Result<TrackedStream> {
        let (send, receive) = oneshot::channel();
        self.request(Request(send))?;
        receive
            .await
            .map_err(|_| LinkError::Closed(CloseCode::LinkLost))
    }

    pub async fn open(&self, header: OpenHeader) -> Result<Channel> {
        let negotiated = self.ready().await?;
        header.validate(&negotiated.selected)?;
        let permit = Permit::acquire(&self.streams, MAX_DATA_STREAMS)?;
        deadline(async {
            let mut stream = self.raw_stream().await?;
            write_json(&mut stream, &header, MAX_HANDSHAKE).await?;
            match read_json(&mut stream, MAX_HANDSHAKE).await? {
                OpenResponse::Opened { request_id } if request_id == header.request_id => {
                    Ok(Channel::new(
                        stream,
                        permit,
                        self.control.clone(),
                        self.closed.clone(),
                        self.liveness.clone(),
                    ))
                }
                OpenResponse::Refused { request_id, code } if request_id == header.request_id => {
                    Err(LinkError::Closed(code))
                }
                _ => Err(LinkError::Protocol(
                    "channel response has the wrong request ID",
                )),
            }
        })
        .await
    }

    pub async fn accept(&self) -> Result<(OpenHeader, Responder)> {
        self.ready().await?;
        self.incoming
            .lock()
            .await
            .next()
            .await
            .ok_or(LinkError::Closed(CloseCode::LinkLost))
    }

    pub fn close(&self, code: CloseCode) {
        self.closed.close(code.clone());
        self.control.close(code);
    }

    /// Whether `other` is a handle to this same link.
    pub fn same_link(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.closed, &other.closed)
    }
}

struct DriverGuard {
    control: Control,
    closed: Arc<Termination>,
    _permit: Option<Permit>,
}

impl DriverGuard {
    fn close(&mut self, code: CloseCode) {
        self.closed.close(code.clone());
        self.control.close(code);
    }
}

impl Drop for DriverGuard {
    fn drop(&mut self) {
        let code = self
            .closed
            .code
            .lock()
            .ok()
            .and_then(|closed| closed.clone())
            .unwrap_or(CloseCode::LinkLost);
        self.control.close(code.clone());
        self.closed.close(code);
    }
}

#[derive(Default)]
pub(crate) struct Termination {
    code: Mutex<Option<CloseCode>>,
    /// Set once `code` is, so the I/O of an open link checks it without a
    /// lock.
    ended: AtomicBool,
    closed: CancellationToken,
}

impl Termination {
    pub(crate) fn check_open(&self) -> io::Result<()> {
        if !self.ended.load(Ordering::Acquire) {
            return Ok(());
        }
        if let Some(code) = &*self
            .code
            .lock()
            .map_err(|_| io::Error::other("link state lock failed"))?
        {
            return Err(io::Error::other(LinkError::Closed(code.clone())));
        }
        Ok(())
    }

    fn close(&self, code: CloseCode) {
        if let Ok(mut closed) = self.code.lock() {
            closed.get_or_insert(code);
        }
        self.ended.store(true, Ordering::Release);
        self.closed.cancel();
    }

    /// Whether the link is marked closed: before its driver ends, only by
    /// [`Link::close`], however its I/O ended meanwhile.
    fn is_closed(&self) -> bool {
        self.closed.is_cancelled()
    }

    /// Resolves once the link is marked closed.
    pub(crate) fn closed(&self) -> WaitForCancellationFutureOwned {
        self.closed.clone().cancelled_owned()
    }

    async fn wait(&self) -> Result<()> {
        self.closed.cancelled().await;
        let code = self.code.lock().ok().and_then(|code| code.clone());
        Err(LinkError::Closed(code.unwrap_or(CloseCode::ProtocolError)))
    }
}

async fn drive_mux(
    connection: &mut Connection<SecureIo>,
    mut requests: mpsc::Receiver<Request>,
    incoming: mpsc::Sender<(OpenHeader, Responder)>,
    control_send: oneshot::Sender<TrackedStream>,
    link: &Link,
    options: &LinkOptions,
) -> Result<()> {
    let mut pending = None;
    let mut control_send = Some(control_send);
    let mut tasks: FuturesUnordered<BoxFuture<'_, Result<()>>> = FuturesUnordered::new();
    poll_fn(|cx| {
        if pending.is_none()
            && let Poll::Ready(Some(Request(request))) = requests.poll_next_unpin(cx)
        {
            pending = Some(request);
        }
        if pending.is_some()
            && let Poll::Ready(result) = connection.poll_new_outbound(cx)
        {
            let stream = result.map_err(|_| LinkError::Closed(CloseCode::LinkLost))?;
            let stream = link.closures.track(stream)?;
            if let Some(request) = pending.take() {
                let _ = request.send(stream);
            }
            cx.waker().wake_by_ref();
        }
        match connection.poll_next_inbound(cx) {
            Poll::Ready(Some(Ok(stream))) => {
                let stream = link.closures.track(stream)?;
                if stream.id() == CONTROL_WIRE_ID {
                    let sender = control_send
                        .take()
                        .ok_or(LinkError::Protocol("duplicate control channel"))?;
                    sender
                        .send(stream)
                        .map_err(|_| LinkError::Closed(CloseCode::LinkLost))?;
                } else {
                    let permit = Permit::acquire(&link.streams, MAX_DATA_STREAMS)?;
                    let sender = incoming.clone();
                    tasks.push(receive_channel(stream, permit, link, options, sender).boxed());
                }
                cx.waker().wake_by_ref();
            }
            Poll::Ready(Some(Err(_))) | Poll::Ready(None) => {
                return Poll::Ready(Err(LinkError::Closed(CloseCode::LinkLost)));
            }
            Poll::Pending => {}
        }
        while let Poll::Ready(Some(result)) = tasks.poll_next_unpin(cx) {
            result?;
        }
        Poll::Pending
    })
    .await
}

async fn receive_channel(
    mut stream: TrackedStream,
    permit: Permit,
    link: &Link,
    options: &LinkOptions,
    mut incoming: mpsc::Sender<(OpenHeader, Responder)>,
) -> Result<()> {
    let channel = stream.id().to_string();
    let result = deadline(async {
        let negotiated = link.ready().await?;
        let header: OpenHeader = read_json(&mut stream, MAX_HANDSHAKE).await?;
        let request_id = header.request_id.clone();
        let decision = match header
            .validate(&negotiated.selected)
            .and_then(|()| (options.authorize)(&header))
        {
            Ok(()) => {
                let (send, receive) = oneshot::channel();
                incoming
                    .try_send((header, Responder { decision: send }))
                    .map_err(|_| LinkError::Closed(CloseCode::SlowConsumer))?;
                receive
                    .await
                    .unwrap_or(Decision::Refuse(CloseCode::PolicyDenied))
            }
            Err(error) => Decision::Refuse(error.close_code()),
        };
        match decision {
            Decision::Accept(sender) => {
                write_json(
                    &mut stream,
                    &OpenResponse::Opened { request_id },
                    MAX_HANDSHAKE,
                )
                .await?;
                let _ = sender.send(Ok(Channel::new(
                    stream,
                    permit,
                    link.control.clone(),
                    link.closed.clone(),
                    link.liveness.clone(),
                )));
            }
            Decision::Refuse(code) => {
                write_json(
                    &mut stream,
                    &OpenResponse::Refused {
                        request_id,
                        code: code.clone(),
                    },
                    MAX_HANDSHAKE,
                )
                .await?;
                link.control.send(Message::ChannelClosed {
                    channel: channel.clone(),
                    code,
                })?;
            }
        }
        Ok(())
    })
    .await;
    if let Err(error) = result {
        link.control.send(Message::ChannelClosed {
            channel,
            code: error.close_code(),
        })?;
    }
    Ok(())
}

async fn negotiate(
    link: &Link,
    incoming: oneshot::Receiver<TrackedStream>,
    node: bool,
    peer: &PublicIdentity,
    options: &LinkOptions,
) -> Result<(TrackedStream, Negotiated)> {
    let mut stream = if node {
        let mut stream = link.raw_stream().await?;
        let header = OpenHeader::new(
            ChannelKind::Control,
            options.hello.instance.to_string(),
            options.hello.instance.to_string(),
        );
        write_json(&mut stream, &header, MAX_HANDSHAKE).await?;
        match read_json(&mut stream, MAX_HANDSHAKE).await? {
            OpenResponse::Opened { request_id } if request_id == header.request_id => {}
            _ => return Err(LinkError::Protocol("control channel refused")),
        }
        stream
    } else {
        let mut stream = incoming
            .await
            .map_err(|_| LinkError::Closed(CloseCode::LinkLost))?;
        let request_id = control_request(&read_bytes(&mut stream, MAX_HANDSHAKE).await?)?;
        write_json(
            &mut stream,
            &OpenResponse::Opened { request_id },
            MAX_HANDSHAKE,
        )
        .await?;
        stream
    };
    write_bytes(
        &mut stream,
        &Message::Hello(options.hello.clone()).encode()?,
    )
    .await?;
    let Message::Hello(hello) =
        Message::decode(&read_bytes(&mut stream, MAX_CONTROL_MESSAGE).await?)?
    else {
        return Err(LinkError::Protocol("expected hello"));
    };
    hello.verify_identity(peer)?;
    if options.hello.computer.is_some() && !options.addresses.is_empty() {
        return Err(LinkError::Closed(CloseCode::PolicyDenied));
    }
    let selected = if node {
        let Message::HelloAck(selected) =
            Message::decode(&read_bytes(&mut stream, MAX_CONTROL_MESSAGE).await?)?
        else {
            return Err(LinkError::Protocol("expected hello_ack"));
        };
        let mut expected = options.hello.negotiate(&hello, selected.link_epoch)?;
        if options.hello.computer.is_none() {
            expected.addresses.clone_from(&selected.addresses);
        }
        if expected != selected {
            return Err(LinkError::Closed(CloseCode::VersionMismatch));
        }
        selected
    } else {
        let mut selected = options.hello.negotiate(&hello, options.link_epoch)?;
        selected.addresses.clone_from(&options.addresses);
        write_bytes(&mut stream, &Message::HelloAck(selected.clone()).encode()?).await?;
        selected
    };
    Ok((
        stream,
        Negotiated {
            peer: hello,
            selected,
        },
    ))
}

async fn drive_control(
    stream: TrackedStream,
    control: &Control,
    liveness: &Liveness,
    closures: &Closures,
    local_control: bool,
) -> Result<()> {
    let (mut reader, mut writer) = AsyncReadExt::split(stream);
    let read = async {
        loop {
            let message = Message::decode(&read_bytes(&mut reader, MAX_CONTROL_MESSAGE).await?)?;
            if local_control {
                message.validate_local_control()?;
            }
            match message {
                Message::Hello(_) | Message::HelloAck(_) => {
                    return Err(LinkError::Protocol("duplicate hello"));
                }
                Message::Ping { nonce } => control.outgoing.push(Message::Pong { nonce })?,
                Message::Pong { .. } => {}
                Message::ChannelClosed { channel, code } => {
                    let id = channel
                        .parse()
                        .map_err(|_| LinkError::Protocol("invalid channel ID"))?;
                    closures.receive(id, code.clone())?;
                    if code != CloseCode::Normal {
                        control
                            .incoming
                            .push(Message::ChannelClosed { channel, code })?;
                    }
                }
                message => control.incoming.push(message)?,
            }
        }
    };
    let write = async {
        loop {
            let message = control.outgoing.pop().await?;
            if local_control {
                message.validate_local_control()?;
            }
            write_bytes(&mut writer, &message.encode()?).await?;
        }
    };
    let io = select(Box::pin(read), Box::pin(write));
    match select(Box::pin(io), Box::pin(liveness.run(control))).await {
        Either::Left((Either::Left((result, _)) | Either::Right((result, _)), _))
        | Either::Right((result, _)) => result,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use test_case::test_case;

    use super::*;

    const REQUEST: &str = "request";
    const CONTROLLER: &str = "laptop";
    const NATIVE_VERSION: u32 = 1;
    const UNKNOWN_KIND: &str = "from-a-later-build";

    #[test_case(ChannelKind::ComputerRevocations; "revocations")]
    #[test_case(ChannelKind::ComputerTunnel; "tunnel")]
    #[test_case(ChannelKind::ComputerEnrollment; "enrollment")]
    #[test_case(ChannelKind::ComputerWork; "work")]
    #[test_case(ChannelKind::ComputerSession; "session")]
    fn computer_channels_require_negotiation_and_no_delegation(kind: ChannelKind) {
        let mut header = OpenHeader::new(kind, REQUEST.into(), CONTROLLER.into());
        let mut selected = negotiated();
        assert!(matches!(
            header.validate(&selected),
            Err(LinkError::Closed(CloseCode::VersionMismatch))
        ));
        selected.features.insert(header.kind.clone());
        header.validate(&selected).unwrap();
        header.on_behalf_of = Some(Acting::Cli);
        assert!(header.validate(&selected).is_err());
    }

    fn negotiated() -> HelloAck {
        HelloAck {
            addresses: Vec::new(),
            link_version: WIRE_VERSION,
            native_version: Some(NATIVE_VERSION),
            features: BTreeSet::new(),
            link_epoch: Counter(0),
        }
    }

    /// A header of `kind` that observes when `read_only` is admitted only where an observer
    /// can be held to reads: a native channel.
    #[test_case(ChannelKind::Acp, false => true ; "acp")]
    #[test_case(ChannelKind::Acp, true => false ; "read_only_acp")]
    #[test_case(ChannelKind::Native, false => true ; "native")]
    #[test_case(ChannelKind::Native, true => true ; "read_only_native")]
    #[test_case(ChannelKind::Library, false => true ; "library")]
    #[test_case(ChannelKind::Library, true => false ; "read_only_library")]
    #[test_case(ChannelKind::Projects, false => true ; "projects")]
    #[test_case(ChannelKind::Projects, true => false ; "read_only_projects")]
    #[test_case(ChannelKind::Firewall, false => true ; "firewall")]
    #[test_case(ChannelKind::Firewall, true => false ; "read_only_firewall")]
    fn only_a_native_channel_opens_read_only(kind: ChannelKind, read_only: bool) -> bool {
        let header = OpenHeader {
            native_version: Some(NATIVE_VERSION),
            read_only,
            ..OpenHeader::new(kind, REQUEST.into(), CONTROLLER.into())
        };
        header.validate(&negotiated()).is_ok()
    }

    /// A kind this build does not know, as `library` is to a build before it, breaks the
    /// link's protocol: a channel of a kind added within a wire version opens only toward a
    /// peer whose hello offers its feature.
    #[test]
    fn a_kind_this_build_does_not_know_breaks_the_protocol() {
        let header = OpenHeader {
            kind: UNKNOWN_KIND.into(),
            ..OpenHeader::new(ChannelKind::Acp, REQUEST.into(), CONTROLLER.into())
        };

        assert!(matches!(
            header.validate(&negotiated()),
            Err(LinkError::Protocol(_))
        ));
    }

    /// A peer of the previous wire version, whose hello the link refuses
    /// next, hears that refusal through this build's hello instead of
    /// seeing its control channel go unanswered.
    #[test_case(WIRE_VERSION ; "current")]
    #[test_case(WIRE_VERSION - 1 ; "previous")]
    fn the_control_channel_opens_for_a_peer_of_any_version(version: u16) {
        let mut header = OpenHeader::new(ChannelKind::Control, REQUEST.into(), CONTROLLER.into());
        header.v = version;

        let request = control_request(&serde_json::to_vec(&header).unwrap()).unwrap();

        assert_eq!(request, REQUEST);
    }

    #[test]
    fn the_first_stream_of_this_version_must_open_control() {
        let header = OpenHeader::new(ChannelKind::Acp, REQUEST.into(), CONTROLLER.into());

        let refused = control_request(&serde_json::to_vec(&header).unwrap());

        assert!(matches!(refused, Err(LinkError::Protocol(_))));
    }
}
