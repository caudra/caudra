//! Places a local interactive ACP client's sessions: everything goes to the
//! in-process host, except the sessions a session host holds. One page socket
//! carries every local chat, so each session/new, and each load or resume of a
//! held session, may open a channel to its own host, after which the
//! messages naming that session go there.

use std::collections::HashMap;
use std::fmt;
use std::future::poll_fn;
use std::io;
use std::mem;
use std::os::unix::net::UnixStream as StdUnixStream;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Poll, ready};

use caudra_acp::AcpHost;
use caudra_serve::{AcpInput, AcpOutput};
use caudra_storage::id::SessionId;
use color_eyre::Result;
use serde::de::{IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};
use smol::Task;
use smol::channel::{self, Receiver, Sender};
use smol::io::{AsyncBufRead, AsyncWrite, AsyncWriteExt, BufReader};
use smol::net::unix::UnixStream;
use tracing::warn;

use super::{Holders, Record, State};

const LOCAL: usize = 0;
const QUEUED_LINES: usize = 64;
const NEWLINE: u8 = b'\n';
/// What a line too long to hold keeps, enough to find a request id leading it.
const OVERSIZED_HEAD_BYTES: usize = 64 * 1024;
/// The id the client's `initialize` is replayed to a session host under, whose
/// answer the client already had from the in-process host.
const REPLAY_ID: &str = "caudra-placement-initialize";
const INVALID_REQUEST: i64 = -32600;
const LINE_TOO_LONG: &str = "message exceeds the line limit";
const INITIALIZE: &str = "initialize";
const SESSION_NEW: &str = "session/new";
const SESSION_LOAD: &str = "session/load";
const SESSION_RESUME: &str = "session/resume";
const SESSION_OBSERVE: &str = "_caudra/session/observe";
const REQUEST_RESOLVED: &str = "_caudra/request/resolved";
const REQUEST_REFUSED: &str = "_caudra/request/refused";
const CANCEL_REQUEST: &str = "$/cancel_request";
const ID_POINTER: &str = "/id";
const REQUEST_ID_POINTER: &str = "/params/requestId";

/// Where a session goes: a channel to its host, `None` for the in-process
/// host. A `None` session asks for a host for a new one.
trait Placer: Clone + Send + Sync + 'static {
    fn place(
        &self,
        session: Option<SessionId>,
        max_line: usize,
        controller: Option<String>,
    ) -> Result<Option<StdUnixStream>>;

    /// Whether a host runs `session` now, so an observer can reach it without
    /// waking one.
    fn runs(&self, session: SessionId) -> bool;
}

impl Placer for Holders {
    fn place(
        &self,
        session: Option<SessionId>,
        max_line: usize,
        controller: Option<String>,
    ) -> Result<Option<StdUnixStream>> {
        self.channel(session, max_line, controller)
    }

    fn runs(&self, session: SessionId) -> bool {
        Record::read(&self.dir, session)
            .ok()
            .flatten()
            .is_some_and(|record| record.state == State::Running)
    }
}

/// Serves an interactive client on `local`, placing its sessions through
/// `holders`. The number `local` gave the client.
pub(in crate::cmd) fn connect(
    holders: Holders,
    local: &AcpHost,
    input: AcpInput,
    output: AcpOutput,
    max_line: usize,
    controller: Option<String>,
) -> Option<u64> {
    let (ours, theirs) = UnixStream::pair()
        .inspect_err(|error| warn!(%error, "no channel to the session host for a chat"))
        .ok()?;
    let connection = local.connect_for(
        BufReader::new(theirs.clone()),
        theirs,
        max_line,
        controller.clone(),
        None,
    );
    start(holders, ours, input, output, max_line, controller);
    Some(connection.into())
}

fn start(
    placer: impl Placer,
    local: UnixStream,
    input: AcpInput,
    output: AcpOutput,
    max_line: usize,
    controller: Option<String>,
) {
    let (events, heard) = channel::bounded(QUEUED_LINES);
    let (out, lines) = channel::bounded(QUEUED_LINES);
    let mut router = Router {
        placer,
        max_line,
        controller,
        shared: Arc::default(),
        backends: Vec::new(),
        _tasks: vec![
            smol::spawn(write_out(output, lines)),
            smol::spawn(read_client(input, max_line, events.clone())),
        ],
        events,
        out,
        initialize: None,
    };
    router.attach(local, None);
    smol::spawn(router.run(heard)).detach();
}

enum Event {
    Line(Vec<u8>),
    Oversized(Value),
    ClientEnded,
    Ended,
}

/// The leading fields routing reads; the rest of a message is skipped.
#[derive(Deserialize)]
struct Envelope {
    #[serde(default)]
    id: Option<Value>,
    #[serde(default)]
    method: Option<String>,
    #[serde(default)]
    params: Option<Scope>,
    #[serde(default)]
    result: Option<Scope>,
}

#[derive(Deserialize)]
struct Scope {
    #[serde(rename = "sessionId", default)]
    session_id: Option<String>,
}

/// What the client's channels share: which host holds each placed session,
/// and the requests a host sent the client, numbered apart from the
/// in-process host's, since every host counts its own from the same start.
#[derive(Default)]
struct Shared {
    sessions: HashMap<String, usize>,
    asks: HashMap<i64, (usize, i64)>,
    proxied: HashMap<(usize, i64), i64>,
    last_ask: i64,
}

impl Shared {
    fn ask(&mut self, backend: usize, original: i64) -> i64 {
        self.last_ask -= 1;
        self.asks.insert(self.last_ask, (backend, original));
        self.proxied.insert((backend, original), self.last_ask);
        self.last_ask
    }

    fn answer(&mut self, proxy: i64) -> Option<(usize, i64)> {
        let asked = self.asks.remove(&proxy)?;
        self.proxied.remove(&asked);
        Some(asked)
    }
}

fn locked(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Backend {
    stream: UnixStream,
    _reader: Task<()>,
}

struct Router<P> {
    placer: P,
    max_line: usize,
    controller: Option<String>,
    shared: Arc<Mutex<Shared>>,
    backends: Vec<Backend>,
    _tasks: Vec<Task<()>>,
    events: Sender<Event>,
    out: Sender<Vec<u8>>,
    initialize: Option<Vec<u8>>,
}

impl<P: Placer> Router<P> {
    /// Routes until the client or any host it reaches ends, then drops every
    /// channel, so the client reconnects and places its sessions again.
    async fn run(mut self, heard: Receiver<Event>) {
        while let Ok(event) = heard.recv().await {
            match event {
                Event::Line(line) => self.route(line).await,
                Event::Oversized(id) => self.refuse(id, LINE_TOO_LONG.to_owned()).await,
                Event::ClientEnded | Event::Ended => return,
            }
        }
    }

    fn attach(&mut self, stream: UnixStream, creating: Option<Value>) -> usize {
        let index = self.backends.len();
        let relay = Relay {
            index,
            shared: Arc::clone(&self.shared),
            creating,
        };
        let reader = smol::spawn(read_backend(
            relay,
            stream.clone(),
            self.max_line,
            self.out.clone(),
            self.events.clone(),
        ));
        self.backends.push(Backend {
            stream,
            _reader: reader,
        });
        index
    }

    async fn route(&mut self, line: Vec<u8>) {
        let Ok(envelope) = serde_json::from_slice::<Envelope>(&line) else {
            return self.write(LOCAL, &line).await;
        };
        let Some(method) = envelope.method else {
            return self.answer(envelope.id, line).await;
        };
        let session = envelope.params.and_then(|scope| scope.session_id);
        let placed = session
            .as_ref()
            .and_then(|session| locked(&self.shared).sessions.get(session).copied());
        if method == INITIALIZE {
            self.initialize = replayed(&line);
        }
        let placing = match (method.as_str(), placed, &session) {
            (SESSION_NEW, _, _) => Some(None),
            (SESSION_LOAD | SESSION_RESUME, None, Some(session)) => session
                .parse()
                .ok()
                .map(|id: SessionId| Some((id, session.clone()))),
            (SESSION_OBSERVE, None, Some(session)) => match session.parse::<SessionId>() {
                Ok(id) if self.running(id).await => Some(Some((id, session.clone()))),
                _ => None,
            },
            _ => None,
        };
        match (placing, envelope.id) {
            (Some(placing), Some(id)) if self.initialize.is_some() => {
                self.place(placing, id, line).await;
            }
            _ => self.write(placed.unwrap_or(LOCAL), &line).await,
        }
    }

    async fn running(&self, session: SessionId) -> bool {
        let placer = self.placer.clone();
        smol::unblock(move || placer.runs(session)).await
    }

    /// Sends the client's answer to the host that asked.
    async fn answer(&mut self, id: Option<Value>, line: Vec<u8>) {
        let asked = id
            .as_ref()
            .and_then(Value::as_i64)
            .filter(|id| *id < 0)
            .and_then(|id| locked(&self.shared).answer(id));
        let Some((backend, original)) = asked else {
            return self.write(LOCAL, &line).await;
        };
        if let Some(line) = with_number(&line, ID_POINTER, original) {
            self.write(backend, &line).await;
        }
    }

    async fn place(&mut self, placing: Option<(SessionId, String)>, id: Value, line: Vec<u8>) {
        let placer = self.placer.clone();
        let session = placing.as_ref().map(|(session, _)| *session);
        let (max_line, controller) = (self.max_line, self.controller.clone());
        let placed = smol::unblock(move || placer.place(session, max_line, controller))
            .await
            .and_then(|stream| Ok(stream.map(UnixStream::try_from).transpose()?));
        let stream = match placed {
            Ok(Some(stream)) => stream,
            Ok(None) => return self.write(LOCAL, &line).await,
            Err(error) => {
                warn!(?session, %error, "could not place a chat on a session host");
                return self.refuse(id, error.to_string()).await;
            }
        };
        let creating = placing.is_none().then_some(id);
        let index = self.attach(stream, creating);
        if let Some((_, key)) = placing {
            locked(&self.shared).sessions.insert(key, index);
        }
        let initialize = self.initialize.clone().unwrap_or_default();
        self.write(index, &initialize).await;
        self.write(index, &line).await;
    }

    async fn refuse(&self, id: Value, message: String) {
        let refusal = json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {"code": INVALID_REQUEST, "message": message},
        });
        if let Ok(line) = serde_json::to_vec(&refusal) {
            let _ = self.out.send(line).await;
        }
    }

    /// A host that stops taking input ends its reader, which ends the routing.
    async fn write(&self, backend: usize, line: &[u8]) {
        let mut stream = self.backends[backend].stream.clone();
        if let Err(error) = write_line(&mut stream, line).await {
            warn!(backend, %error, "a session host stopped taking a chat's input");
        }
    }
}

/// The client's `initialize` under [`REPLAY_ID`], `None` when it is no request.
fn replayed(line: &[u8]) -> Option<Vec<u8>> {
    let mut message: Value = serde_json::from_slice(line).ok()?;
    *message.pointer_mut(ID_POINTER)? = REPLAY_ID.into();
    serde_json::to_vec(&message).ok()
}

fn with_number(line: &[u8], pointer: &str, number: i64) -> Option<Vec<u8>> {
    let mut message: Value = serde_json::from_slice(line).ok()?;
    *message.pointer_mut(pointer)? = number.into();
    serde_json::to_vec(&message).ok()
}

/// Reads one host's lines for the client.
struct Relay {
    index: usize,
    shared: Arc<Mutex<Shared>>,
    /// The id of the session/new this host was opened for, whose answer names
    /// the session it holds.
    creating: Option<Value>,
}

impl Relay {
    /// What the client hears of `line`, `None` for nothing.
    fn relay(&mut self, line: Vec<u8>) -> Option<Vec<u8>> {
        if self.index == LOCAL {
            return Some(line);
        }
        let Ok(envelope) = serde_json::from_slice::<Envelope>(&line) else {
            return Some(line);
        };
        match envelope.method.as_deref() {
            None if envelope.id.as_ref().and_then(Value::as_str) == Some(REPLAY_ID) => None,
            None => {
                if envelope.id.is_some() && envelope.id == self.creating {
                    self.creating = None;
                    if let Some(session) = envelope.result.and_then(|result| result.session_id) {
                        locked(&self.shared).sessions.insert(session, self.index);
                    }
                }
                Some(line)
            }
            Some(_) if envelope.id.is_some() => {
                let Some(original) = envelope.id.as_ref().and_then(Value::as_i64) else {
                    return Some(line);
                };
                let proxy = locked(&self.shared).ask(self.index, original);
                with_number(&line, ID_POINTER, proxy).or(Some(line))
            }
            Some(method @ (REQUEST_RESOLVED | REQUEST_REFUSED | CANCEL_REQUEST)) => {
                let message: Option<Value> = serde_json::from_slice(&line).ok();
                let original = message
                    .as_ref()
                    .and_then(|message| message.pointer(REQUEST_ID_POINTER))
                    .and_then(Value::as_i64);
                let mut shared = locked(&self.shared);
                let Some(proxy) = original
                    .and_then(|original| shared.proxied.get(&(self.index, original)).copied())
                else {
                    return Some(line);
                };
                if method != REQUEST_REFUSED {
                    shared.answer(proxy);
                }
                drop(shared);
                with_number(&line, REQUEST_ID_POINTER, proxy).or(Some(line))
            }
            Some(_) => Some(line),
        }
    }
}

async fn read_backend(
    mut relay: Relay,
    stream: UnixStream,
    max_line: usize,
    out: Sender<Vec<u8>>,
    events: Sender<Event>,
) {
    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();
    while let Ok(Some(overflowed)) = read_capped_line(&mut reader, max_line, &mut line).await {
        if overflowed {
            warn!(backend = relay.index, "skipped a host line over the limit");
        } else if let Some(relayed) = relay.relay(mem::take(&mut line))
            && out.send(relayed).await.is_err()
        {
            break;
        }
        line.clear();
    }
    let _ = events.send(Event::Ended).await;
}

async fn read_client(mut input: AcpInput, max_line: usize, events: Sender<Event>) {
    let mut line = Vec::new();
    while let Ok(Some(overflowed)) = read_capped_line(&mut input, max_line, &mut line).await {
        let event = if overflowed {
            head_request(&line).map(Event::Oversized)
        } else {
            Some(Event::Line(mem::take(&mut line)))
        };
        if let Some(event) = event
            && events.send(event).await.is_err()
        {
            return;
        }
        line.clear();
    }
    let _ = events.send(Event::ClientEnded).await;
}

async fn write_out(mut output: AcpOutput, lines: Receiver<Vec<u8>>) {
    while let Ok(line) = lines.recv().await {
        if write_line(&mut output, &line).await.is_err()
            || (lines.is_empty() && output.flush().await.is_err())
        {
            return;
        }
    }
    let _ = output.close().await;
}

async fn write_line(writer: &mut (impl AsyncWrite + Unpin), line: &[u8]) -> io::Result<()> {
    writer.write_all(line).await?;
    writer.write_all(&[NEWLINE]).await
}

/// Reads through the next newline into `line`, keeping only a head once the
/// line outgrows `max_line`. `None` at end of input, else whether it overflowed.
async fn read_capped_line(
    reader: &mut (impl AsyncBufRead + Unpin),
    max_line: usize,
    line: &mut Vec<u8>,
) -> io::Result<Option<bool>> {
    let mut overflowed = false;
    let mut read_any = false;
    loop {
        let complete = poll_fn(|cx| {
            let available = ready!(Pin::new(&mut *reader).poll_fill_buf(cx))?;
            if available.is_empty() {
                return Poll::Ready(Ok::<_, io::Error>(None));
            }
            let (chunk, complete) = match available.iter().position(|&byte| byte == NEWLINE) {
                Some(end) => (&available[..end], true),
                None => (available, false),
            };
            let consumed = chunk.len() + usize::from(complete);
            if !overflowed {
                if line.len() + chunk.len() > max_line {
                    let head = max_line.min(OVERSIZED_HEAD_BYTES);
                    let wanted = head.saturating_sub(line.len()).min(chunk.len());
                    line.extend_from_slice(&chunk[..wanted]);
                    line.truncate(head);
                    overflowed = true;
                } else {
                    line.extend_from_slice(chunk);
                }
            }
            Pin::new(&mut *reader).consume(consumed);
            Poll::Ready(Ok(Some(complete)))
        })
        .await?;
        match complete {
            None => return Ok(read_any.then_some(overflowed)),
            Some(true) => return Ok(Some(overflowed)),
            Some(false) => read_any = true,
        }
    }
}

/// The id of the request a cut-off line leads with, as far as it reads.
fn head_request(head: &[u8]) -> Option<Value> {
    let mut found = Head::default();
    let _ = serde_json::Deserializer::from_slice(head).deserialize_map(&mut found);
    found.id.filter(|_| found.method)
}

#[derive(Default)]
struct Head {
    id: Option<Value>,
    method: bool,
}

impl<'de> Visitor<'de> for &mut Head {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("a JSON-RPC message")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                "id" => self.id = Some(map.next_value()?),
                "method" => {
                    map.next_value::<IgnoredAny>()?;
                    self.method = true;
                }
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::time::Duration;

    use color_eyre::eyre::eyre;
    use futures_lite::future;
    use smol::Timer;
    use smol::io::AsyncBufReadExt;
    use test_case::test_case;

    use super::*;

    const LIMIT: usize = 1024;
    const WAIT: Duration = Duration::from_secs(10);
    const HOLDER_FAILED: &str = "Session host unavailable";
    const QUIET: &str = "no line arrived in time";
    const HOST_ASK_ID: i64 = 1000;

    /// Hands out the queued channels, one per placement, and records the
    /// sessions asked for.
    #[derive(Clone, Default)]
    struct Fake {
        channels: Arc<Mutex<VecDeque<Result<Option<StdUnixStream>>>>>,
        asked: Arc<Mutex<Vec<Option<SessionId>>>>,
        running: bool,
    }

    impl Placer for Fake {
        fn place(
            &self,
            session: Option<SessionId>,
            _max_line: usize,
            _controller: Option<String>,
        ) -> Result<Option<StdUnixStream>> {
            self.asked.lock().unwrap().push(session);
            self.channels
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(Ok(None))
        }

        fn runs(&self, _session: SessionId) -> bool {
            self.running
        }
    }

    impl Fake {
        /// Queues a host, returning the end the test plays it on.
        fn holder(&self) -> Peer {
            let (theirs, ours) = StdUnixStream::pair().unwrap();
            self.channels.lock().unwrap().push_back(Ok(Some(theirs)));
            Peer::new(UnixStream::try_from(ours).unwrap())
        }
    }

    struct Peer {
        reader: BufReader<UnixStream>,
        writer: UnixStream,
    }

    impl Peer {
        fn new(stream: UnixStream) -> Self {
            Self {
                reader: BufReader::new(stream.clone()),
                writer: stream,
            }
        }

        async fn send(&mut self, message: Value) {
            let line = serde_json::to_vec(&message).unwrap();
            write_line(&mut self.writer, &line).await.unwrap();
        }

        async fn next(&mut self) -> Value {
            let mut line = String::new();
            let read = async { Some(self.reader.read_line(&mut line).await) };
            let timed_out = async {
                Timer::after(WAIT).await;
                None
            };
            future::or(read, timed_out).await.expect(QUIET).unwrap();
            serde_json::from_str(&line).unwrap()
        }
    }

    struct Wired {
        client: Peer,
        local: Peer,
    }

    fn wire(placer: Fake) -> Wired {
        let (local, ours) = UnixStream::pair().unwrap();
        let (client, theirs) = UnixStream::pair().unwrap();
        start(
            placer,
            ours,
            Box::new(BufReader::new(theirs.clone())),
            Box::new(theirs),
            LIMIT,
            None,
        );
        Wired {
            client: Peer::new(client),
            local: Peer::new(local),
        }
    }

    fn request(id: i64, method: &str, params: Value) -> Value {
        json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
    }

    async fn initialized(wired: &mut Wired) {
        wired
            .client
            .send(request(0, INITIALIZE, json!({"protocolVersion": 1})))
            .await;
        assert_eq!(wired.local.next().await["method"], INITIALIZE);
    }

    #[test]
    fn a_new_chat_goes_to_its_host_and_its_session_follows() {
        let placer = Fake::default();
        let mut holder = placer.holder();
        let mut wired = wire(placer.clone());
        let session = SessionId::generate().to_string();
        let other = SessionId::generate().to_string();
        smol::block_on(async {
            initialized(&mut wired).await;
            wired
                .client
                .send(request(1, SESSION_NEW, json!({"cwd": "/"})))
                .await;

            let replay = holder.next().await;
            assert_eq!(
                (&replay["id"], &replay["method"]),
                (&json!(REPLAY_ID), &json!(INITIALIZE))
            );
            assert_eq!(holder.next().await["method"], SESSION_NEW);
            holder
                .send(json!({"jsonrpc": "2.0", "id": REPLAY_ID, "result": {}}))
                .await;
            holder
                .send(json!({"jsonrpc": "2.0", "id": 1, "result": {"sessionId": session}}))
                .await;
            assert_eq!(wired.client.next().await["result"]["sessionId"], session);

            wired
                .client
                .send(request(2, "session/prompt", json!({"sessionId": session})))
                .await;
            wired
                .client
                .send(request(3, "session/prompt", json!({"sessionId": other})))
                .await;
            assert_eq!(holder.next().await["id"], 2);
            assert_eq!(wired.local.next().await["id"], 3);
        });
        assert_eq!(*placer.asked.lock().unwrap(), [None]);
    }

    #[test_case(Ok(None) ; "an_unmanaged_session_stays_local")]
    #[test_case(Err(eyre!(HOLDER_FAILED)) ; "a_failed_placement_is_refused")]
    fn a_load_without_a_host(placed: Result<Option<StdUnixStream>>) {
        let placer = Fake::default();
        let refused = placed.is_err();
        placer.channels.lock().unwrap().push_back(placed);
        let mut wired = wire(placer.clone());
        let session = SessionId::generate();
        smol::block_on(async {
            initialized(&mut wired).await;
            let load = request(1, SESSION_LOAD, json!({"sessionId": session.to_string()}));
            wired.client.send(load).await;
            if refused {
                let answer = wired.client.next().await;
                assert_eq!(answer["error"]["code"], INVALID_REQUEST);
                assert_eq!(answer["error"]["message"], HOLDER_FAILED);
            } else {
                assert_eq!(wired.local.next().await["method"], SESSION_LOAD);
            }
        });
        assert_eq!(*placer.asked.lock().unwrap(), [Some(session)]);
    }

    #[test_case(false ; "a_sleeping_host_is_not_woken")]
    #[test_case(true ; "a_running_host_is_reached")]
    fn an_observer_reaches_only_a_running_host(running: bool) {
        let placer = Fake {
            running,
            ..Fake::default()
        };
        let mut holder = placer.holder();
        let mut wired = wire(placer.clone());
        let session = SessionId::generate();
        smol::block_on(async {
            initialized(&mut wired).await;
            let observe = request(
                1,
                SESSION_OBSERVE,
                json!({"sessionId": session.to_string()}),
            );
            wired.client.send(observe).await;
            let reached = if running {
                &mut holder
            } else {
                &mut wired.local
            };
            if running {
                assert_eq!(reached.next().await["method"], INITIALIZE);
            }
            assert_eq!(reached.next().await["method"], SESSION_OBSERVE);
        });
        let asked = placer.asked.lock().unwrap().clone();
        assert_eq!(asked, if running { vec![Some(session)] } else { vec![] });
    }

    #[test]
    fn a_hosts_requests_are_numbered_apart_from_the_local_ones() {
        let placer = Fake::default();
        let mut holder = placer.holder();
        let mut wired = wire(placer);
        let session = SessionId::generate().to_string();
        smol::block_on(async {
            initialized(&mut wired).await;
            wired
                .client
                .send(request(1, SESSION_LOAD, json!({"sessionId": session})))
                .await;
            holder.next().await;
            holder.next().await;

            let permission = json!({"sessionId": session});
            holder
                .send(request(
                    HOST_ASK_ID,
                    "session/request_permission",
                    permission,
                ))
                .await;
            let asked = wired.client.next().await;
            let proxy = asked["id"].as_i64().unwrap();
            assert_ne!(proxy, HOST_ASK_ID);
            wired
                .local
                .send(request(
                    HOST_ASK_ID,
                    "session/request_permission",
                    json!({}),
                ))
                .await;
            assert_eq!(wired.client.next().await["id"], HOST_ASK_ID);

            holder
                .send(json!({"jsonrpc": "2.0", "method": REQUEST_REFUSED,
                "params": {"sessionId": session, "requestId": HOST_ASK_ID}}))
                .await;
            assert_eq!(wired.client.next().await["params"]["requestId"], proxy);
            wired
                .client
                .send(json!({"jsonrpc": "2.0", "id": proxy, "result": {}}))
                .await;
            assert_eq!(holder.next().await["id"], HOST_ASK_ID);
            wired
                .client
                .send(json!({"jsonrpc": "2.0", "id": HOST_ASK_ID, "result": {}}))
                .await;
            assert_eq!(wired.local.next().await["id"], HOST_ASK_ID);
        });
    }

    #[test]
    fn an_oversized_request_is_refused_by_its_id() {
        let placer = Fake::default();
        let mut wired = wire(placer);
        smol::block_on(async {
            let padding = "x".repeat(LIMIT * 2);
            wired
                .client
                .send(request(7, "session/prompt", json!({"text": padding})))
                .await;
            let answer = wired.client.next().await;
            assert_eq!(answer["id"], 7);
            assert_eq!(answer["error"]["message"], LINE_TOO_LONG);
        });
    }

    #[test]
    fn a_host_ending_ends_the_client() {
        let placer = Fake::default();
        let holder = placer.holder();
        let mut wired = wire(placer);
        smol::block_on(async {
            initialized(&mut wired).await;
            wired.client.send(request(1, SESSION_NEW, json!({}))).await;
            drop(holder);
            let mut rest = String::new();
            let read = wired.client.reader.read_line(&mut rest);
            let ended = future::or(async { Some(read.await) }, async {
                Timer::after(WAIT).await;
                None
            });
            assert_eq!(ended.await.expect(QUIET).unwrap(), 0);
        });
    }
}
