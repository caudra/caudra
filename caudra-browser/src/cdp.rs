//! A Chrome DevTools Protocol client: one connection to the browser, flattened sessions, replies
//! matched by id, events routed by session, and a raw passthrough for the DevTools frontend.

use std::collections::{HashMap, VecDeque};
#[cfg(unix)]
use std::io::{Read, Write};
use std::ops::RangeInclusive;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
#[cfg(unix)]
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio::time;
use tokio_util::sync::CancellationToken;

const CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// Messages kept for the log when the pipe closes: a crash usually follows what was sent last.
const RECENT_SENT: usize = 40;
const RECENT_CHARS: usize = 200;
/// Events and replies without a `sessionId` belong to the browser target.
pub(crate) const BROWSER_SESSION: &str = "";
#[cfg(unix)]
const READ_CHUNK: usize = 64 * 1024;
#[cfg(unix)]
const MESSAGE_END: u8 = 0;
const UNKNOWN_ERROR: &str = "unknown CDP error";
const UNICODE_ESCAPE: &[u8] = b"\\u";
const UNICODE_ESCAPE_LEN: usize = 6;
const SHORT_ESCAPE_LEN: usize = 2;
const REPLACEMENT_ESCAPE: &[u8] = b"\\uFFFD";
const SURROGATES: RangeInclusive<u16> = 0xD800..=0xDFFF;
const HIGH_SURROGATES: RangeInclusive<u16> = 0xD800..=0xDBFF;
const LOW_SURROGATES: RangeInclusive<u16> = 0xDC00..=0xDFFF;
/// A call every session answers, which [`Cdp::mark`] sends for its reply's place in the stream.
const PROBE: &str = "Target.getTargetInfo";

/// One CDP event as Chromium sent it, `sessionId` included.
pub type Event = Arc<Value>;
/// What Chromium answers to a call [`Cdp::ask`] sent.
pub(crate) type Reply = oneshot::Receiver<Result<Value, CdpError>>;

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum CdpError {
    #[error("the browser connection closed")]
    Closed,
    #[error("{0} timed out")]
    Timeout(String),
    #[error("{0}")]
    Protocol(String),
}

enum Pending {
    Ours(oneshot::Sender<Result<Value, CdpError>>),
    /// A foreign client's call: its reply goes back on `reply` under the client's own `id`.
    Foreign {
        reply: mpsc::UnboundedSender<Event>,
        id: Value,
    },
    /// [`Cdp::mark`]'s probe: its reply hands `event` to `session`'s subscribers.
    Mark {
        session: String,
        event: Value,
    },
}

pub(crate) struct Cdp {
    outgoing: mpsc::UnboundedSender<String>,
    next_id: AtomicU64,
    pending: Mutex<HashMap<u64, Pending>>,
    subscribers: Mutex<HashMap<String, Vec<mpsc::UnboundedSender<Event>>>>,
    recent: Mutex<VecDeque<String>>,
    closed: CancellationToken,
}

/// Forgets call `id` once its caller stops waiting, whether it timed out or was dropped, as when
/// a busy page ends the agent's call: Chromium may still answer it, long after.
struct Unanswered<'a> {
    pending: &'a Mutex<HashMap<u64, Pending>>,
    id: u64,
}

impl Drop for Unanswered<'_> {
    fn drop(&mut self) {
        locked(self.pending).remove(&self.id);
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Cdp {
    fn new() -> (Arc<Self>, mpsc::UnboundedReceiver<String>) {
        let (outgoing, receiver) = mpsc::unbounded_channel();
        let cdp = Arc::new(Self {
            outgoing,
            next_id: AtomicU64::new(1),
            pending: Mutex::default(),
            subscribers: Mutex::default(),
            recent: Mutex::default(),
            closed: CancellationToken::new(),
        });
        (cdp, receiver)
    }

    /// Chromium started with `--remote-debugging-pipe` reads NUL-terminated JSON on its fd 3 and
    /// writes it on fd 4.
    #[cfg(unix)]
    pub(crate) fn over_pipe(
        mut to_browser: impl Write + Send + 'static,
        mut from_browser: impl Read + Send + 'static,
    ) -> Arc<Self> {
        let (cdp, mut outgoing) = Self::new();
        thread::spawn(move || {
            while let Some(message) = outgoing.blocking_recv() {
                if to_browser.write_all(message.as_bytes()).is_err()
                    || to_browser.write_all(&[MESSAGE_END]).is_err()
                {
                    break;
                }
            }
        });
        let reader = Arc::clone(&cdp);
        thread::spawn(move || {
            let mut buffer = Vec::new();
            let mut chunk = vec![0; READ_CHUNK];
            while let Ok(read @ 1..) = from_browser.read(&mut chunk) {
                buffer.extend_from_slice(&chunk[..read]);
                let mut start = 0;
                while let Some(end) = buffer[start..].iter().position(|byte| *byte == MESSAGE_END) {
                    reader.dispatch(&buffer[start..start + end]);
                    start += end + 1;
                }
                buffer.drain(..start);
            }
            reader.close();
        });
        cdp
    }

    /// The fallback where no pipe can be handed over: a WebSocket to the port Chromium wrote into
    /// `DevToolsActivePort`. Any local process can reach that port while the browser runs.
    #[cfg(windows)]
    pub(crate) async fn over_websocket(url: &str) -> Result<Arc<Self>, CdpError> {
        use futures_util::{SinkExt, StreamExt};
        use tokio::net::TcpStream;
        use tokio_tungstenite::tungstenite::Message;
        use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

        const MAX_MESSAGE: usize = 256 << 20;
        let address = url
            .strip_prefix("ws://")
            .and_then(|rest| rest.split_once('/'))
            .map(|(address, _)| address.to_owned())
            .ok_or_else(|| CdpError::Protocol(format!("not a ws:// URL: {url}")))?;
        let stream = TcpStream::connect(address)
            .await
            .map_err(|error| CdpError::Protocol(error.to_string()))?;
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_MESSAGE))
            .max_frame_size(Some(MAX_MESSAGE));
        let (socket, _) = tokio_tungstenite::client_async_with_config(url, stream, Some(config))
            .await
            .map_err(|error| CdpError::Protocol(error.to_string()))?;
        let (mut sink, mut stream) = socket.split();
        let (cdp, mut outgoing) = Self::new();
        tokio::spawn(async move {
            while let Some(message) = outgoing.recv().await {
                if sink.send(Message::text(message)).await.is_err() {
                    break;
                }
            }
        });
        let reader = Arc::clone(&cdp);
        tokio::spawn(async move {
            while let Some(Ok(message)) = stream.next().await {
                if let Message::Text(text) = message {
                    reader.dispatch(text.as_bytes());
                }
            }
            reader.close();
        });
        Ok(cdp)
    }

    pub(crate) fn closed(&self) -> &CancellationToken {
        &self.closed
    }

    fn close(&self) {
        self.closed.cancel();
        for (_, pending) in locked(&self.pending).drain() {
            if let Pending::Ours(reply) = pending {
                let _ = reply.send(Err(CdpError::Closed));
            }
        }
        locked(&self.subscribers).clear();
        let recent: Vec<String> = locked(&self.recent).drain(..).collect();
        tracing::warn!(
            last_sent = %recent.join("\n"),
            "browser pipe closed"
        );
    }

    /// Sends `message`, keeping only its id and `method` for the log: parameters can hold what a
    /// user typed or a cookie's value.
    fn send(&self, id: u64, method: &str, message: String) {
        {
            let mut recent = locked(&self.recent);
            if recent.len() == RECENT_SENT {
                recent.pop_front();
            }
            recent.push_back(format!(
                "{id} {}",
                method.chars().take(RECENT_CHARS).collect::<String>()
            ));
        }
        let _ = self.outgoing.send(message);
    }

    fn id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    pub(crate) async fn call(
        &self,
        method: &str,
        params: Value,
        session: Option<&str>,
    ) -> Result<Value, CdpError> {
        self.call_within(method, params, session, CALL_TIMEOUT)
            .await
    }

    /// [`Cdp::call`] with a deadline of its own, for a call Chromium may leave unanswered.
    pub(crate) async fn call_within(
        &self,
        method: &str,
        params: Value,
        session: Option<&str>,
        deadline: Duration,
    ) -> Result<Value, CdpError> {
        let id = self.id();
        let (reply, answer) = oneshot::channel();
        locked(&self.pending).insert(id, Pending::Ours(reply));
        let _unanswered = Unanswered {
            pending: &self.pending,
            id,
        };
        if self.closed.is_cancelled() {
            return Err(CdpError::Closed);
        }
        self.send(id, method, message(id, method, params, session));
        match time::timeout(deadline, answer).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(CdpError::Closed),
            Err(_) => Err(CdpError::Timeout(method.to_owned())),
        }
    }

    /// Sends without waiting for the reply, for input and frame acks on the hot path.
    pub(crate) fn notify(&self, method: &str, params: Value, session: Option<&str>) {
        let id = self.id();
        self.send(id, method, message(id, method, params, session));
    }

    /// Sends at once, as [`Cdp::notify`] does, and leaves the answer to whoever waits for it.
    pub(crate) fn ask(&self, method: &str, params: Value, session: Option<&str>) -> Reply {
        let id = self.id();
        let (reply, answer) = oneshot::channel();
        locked(&self.pending).insert(id, Pending::Ours(reply));
        if self.closed.is_cancelled() {
            locked(&self.pending).remove(&id);
        }
        self.send(id, method, message(id, method, params, session));
        answer
    }

    /// Hands `event` to `session`'s subscribers, as one of its own, once they got every event of
    /// it that Chromium sent before now: Chromium answers a call after the events it sent first.
    pub(crate) fn mark(&self, session: &str, event: Value) {
        let id = self.id();
        let session = session.to_owned();
        let sent = message(id, PROBE, json!({}), Some(&session));
        locked(&self.pending).insert(id, Pending::Mark { session, event });
        self.send(id, PROBE, sent);
    }

    /// Passes a foreign client's message on under an id of ours.
    pub(crate) fn forward(&self, mut message: Value, reply: mpsc::UnboundedSender<Event>) {
        let id = self.id();
        let original = message.get("id").cloned().unwrap_or(Value::Null);
        locked(&self.pending).insert(
            id,
            Pending::Foreign {
                reply,
                id: original,
            },
        );
        message["id"] = json!(id);
        let sent = message.to_string();
        self.send(id, message["method"].as_str().unwrap_or_default(), sent);
    }

    pub(crate) fn subscribe(&self, session: &str) -> mpsc::UnboundedReceiver<Event> {
        let (sender, receiver) = mpsc::unbounded_channel();
        self.subscribe_with(session, sender);
        receiver
    }

    pub(crate) fn subscribe_with(&self, session: &str, sender: mpsc::UnboundedSender<Event>) {
        if !self.closed.is_cancelled() {
            locked(&self.subscribers)
                .entry(session.to_owned())
                .or_default()
                .push(sender);
        }
    }

    pub(crate) fn unsubscribe(&self, session: &str) {
        locked(&self.subscribers).remove(session);
    }

    fn dispatch(&self, raw: &[u8]) {
        let mut message = match parse(raw) {
            Ok(message) => message,
            Err(error) => {
                tracing::warn!(bytes = raw.len(), %error, "unreadable CDP message");
                return;
            }
        };
        if let Some(id) = message.get("id").and_then(Value::as_u64) {
            match locked(&self.pending).remove(&id) {
                Some(Pending::Ours(reply)) => {
                    let _ = reply.send(reply_of(&mut message));
                }
                Some(Pending::Foreign { reply, id }) => {
                    message["id"] = id;
                    let _ = reply.send(Arc::new(message));
                }
                Some(Pending::Mark { session, event }) => self.deliver(&session, event),
                None => {}
            }
            return;
        }
        let session = message
            .get("sessionId")
            .and_then(Value::as_str)
            .unwrap_or(BROWSER_SESSION)
            .to_owned();
        self.deliver(&session, message);
    }

    fn deliver(&self, session: &str, event: Value) {
        let event = Arc::new(event);
        if let Some(subscribers) = locked(&self.subscribers).get_mut(session) {
            subscribers.retain(|subscriber| subscriber.send(Arc::clone(&event)).is_ok());
        }
    }
}

#[cfg(test)]
impl Cdp {
    /// A connection to no browser: the test reads what it sends, and hands in its replies and
    /// events.
    pub(crate) fn fake() -> (Arc<Self>, mpsc::UnboundedReceiver<String>) {
        Self::new()
    }

    pub(crate) fn receive(&self, message: &Value) {
        self.dispatch(message.to_string().as_bytes());
    }
}

/// Chromium escapes a string it cannot encode as UTF-8, such as the `postData` of a paused
/// request whose body is binary, with lone UTF-16 surrogates. serde_json refuses those, and a
/// dropped `Fetch.requestPaused` would leave its request paused for good, so they read as U+FFFD.
fn parse(raw: &[u8]) -> serde_json::Result<Value> {
    serde_json::from_slice(raw).or_else(|error| match without_lone_surrogates(raw) {
        Some(repaired) => serde_json::from_slice(&repaired),
        None => Err(error),
    })
}

/// `raw` with every escaped surrogate outside a pair swapped for `\uFFFD`, or `None` when it
/// holds none.
fn without_lone_surrogates(raw: &[u8]) -> Option<Vec<u8>> {
    let mut repaired = Vec::with_capacity(raw.len());
    let mut replaced = false;
    let mut rest = raw;
    while let Some(at) = rest.iter().position(|byte| *byte == b'\\') {
        repaired.extend_from_slice(&rest[..at]);
        rest = &rest[at..];
        let kept = match escaped_surrogate(rest) {
            Some(high)
                if HIGH_SURROGATES.contains(&high)
                    && escaped_surrogate(&rest[UNICODE_ESCAPE_LEN..])
                        .is_some_and(|low| LOW_SURROGATES.contains(&low)) =>
            {
                2 * UNICODE_ESCAPE_LEN
            }
            Some(_) => {
                repaired.extend_from_slice(REPLACEMENT_ESCAPE);
                rest = &rest[UNICODE_ESCAPE_LEN..];
                replaced = true;
                continue;
            }
            None => rest.len().min(SHORT_ESCAPE_LEN),
        };
        repaired.extend_from_slice(&rest[..kept]);
        rest = &rest[kept..];
    }
    repaired.extend_from_slice(rest);
    replaced.then_some(repaired)
}

/// The UTF-16 surrogate that a `\uXXXX` escape at the start of `text` names.
fn escaped_surrogate(text: &[u8]) -> Option<u16> {
    let hex = text.strip_prefix(UNICODE_ESCAPE)?.get(..4)?;
    let unit = u16::from_str_radix(str::from_utf8(hex).ok()?, 16).ok()?;
    SURROGATES.contains(&unit).then_some(unit)
}

fn message(id: u64, method: &str, params: Value, session: Option<&str>) -> String {
    let mut message = json!({ "id": id, "method": method, "params": params });
    if let Some(session) = session {
        message["sessionId"] = json!(session);
    }
    message.to_string()
}

/// The result of a reply, or its error's message with the detail Chromium adds in `data`, such as
/// which parameter it refused.
fn reply_of(message: &mut Value) -> Result<Value, CdpError> {
    match message.get("error") {
        Some(error) => {
            let said = error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or(UNKNOWN_ERROR);
            Err(CdpError::Protocol(
                match error.get("data").and_then(Value::as_str) {
                    Some(detail) => format!("{said}: {detail}"),
                    None => said.to_owned(),
                },
            ))
        }
        None => Ok(message
            .get_mut("result")
            .map(Value::take)
            .unwrap_or_default()),
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const SESSION: &str = "S1";
    const CAPTURE: &str = "Page.captureScreenshot";
    const SHORT_DEADLINE: Duration = Duration::from_secs(3);
    const SECRET: &str = "cookie-value";
    const INSERT_TEXT: &str = "Input.insertText";
    const KEY_EVENT: &str = "Input.dispatchKeyEvent";
    const PAUSED_REQUEST: &str = "interception-job-1.0";

    #[tokio::test]
    async fn a_reply_reaches_its_caller_and_an_event_its_session() {
        let (cdp, mut sent) = Cdp::new();
        let mut events = cdp.subscribe(SESSION);
        let caller = Arc::clone(&cdp);
        let call =
            tokio::spawn(
                async move { caller.call("Page.navigate", json!({}), Some(SESSION)).await },
            );
        let request: Value = serde_json::from_str(&sent.recv().await.unwrap()).unwrap();
        assert_eq!(request["sessionId"], SESSION);
        cdp.dispatch(
            json!({"method": "Page.loadEventFired", "sessionId": SESSION})
                .to_string()
                .as_bytes(),
        );
        cdp.dispatch(
            json!({"id": request["id"], "result": {"frameId": "F"}})
                .to_string()
                .as_bytes(),
        );
        assert_eq!(call.await.unwrap(), Ok(json!({"frameId": "F"})));
        assert_eq!(
            events.recv().await.unwrap()["method"],
            "Page.loadEventFired"
        );
    }

    #[tokio::test]
    async fn a_mark_follows_the_events_sent_before_its_probe_was_answered() {
        const EARLIER: &str = "Network.requestWillBeSent";
        const MARK: &str = "Caudra.mark";
        let (cdp, mut sent) = Cdp::new();
        let mut events = cdp.subscribe(SESSION);
        cdp.mark(SESSION, json!({ "method": MARK }));
        let probe: Value = serde_json::from_str(&sent.recv().await.unwrap()).unwrap();
        assert_eq!(probe["sessionId"], SESSION);
        cdp.receive(&json!({ "method": EARLIER, "sessionId": SESSION }));
        assert!(
            events
                .try_recv()
                .is_ok_and(|event| event["method"] == EARLIER)
        );
        assert!(events.try_recv().is_err());

        cdp.receive(&json!({ "id": probe["id"], "error": { "message": "no target" } }));

        assert!(events.try_recv().is_ok_and(|event| event["method"] == MARK));
    }

    #[tokio::test]
    async fn a_foreign_reply_keeps_the_foreign_id() {
        let (cdp, mut sent) = Cdp::new();
        let (reply, mut replies) = mpsc::unbounded_channel();
        cdp.forward(json!({"id": 99, "method": "Runtime.evaluate"}), reply);
        let request: Value = serde_json::from_str(&sent.recv().await.unwrap()).unwrap();
        assert_ne!(request["id"], 99);
        cdp.dispatch(
            json!({"id": request["id"], "result": {}})
                .to_string()
                .as_bytes(),
        );
        assert_eq!(replies.recv().await.unwrap()["id"], 99);
    }

    #[tokio::test(start_paused = true)]
    async fn a_call_chromium_never_answers_gives_up_at_its_deadline() {
        let (cdp, _sent) = Cdp::new();
        let started = time::Instant::now();

        let reply = cdp
            .call_within(CAPTURE, json!({}), Some(SESSION), SHORT_DEADLINE)
            .await;

        assert_eq!(reply, Err(CdpError::Timeout(CAPTURE.to_owned())));
        assert_eq!(started.elapsed(), SHORT_DEADLINE);
        assert!(locked(&cdp.pending).is_empty());
    }

    #[tokio::test]
    async fn a_call_its_caller_drops_is_forgotten() {
        let (cdp, mut sent) = Cdp::new();
        let mut call = Box::pin(cdp.call(CAPTURE, json!({}), Some(SESSION)));

        assert!(time::timeout(Duration::ZERO, &mut call).await.is_err());
        assert!(sent.recv().await.is_some());
        assert_eq!(locked(&cdp.pending).len(), 1);
        drop(call);

        assert!(locked(&cdp.pending).is_empty());
    }

    /// What a run types, what a viewer types and what a DevTools frontend sends, none of which
    /// the log the closed pipe writes may hold.
    #[tokio::test]
    async fn no_parameters_reach_the_log() {
        let (cdp, mut sent) = Cdp::new();
        let caller = Arc::clone(&cdp);
        let call = tokio::spawn(async move {
            caller
                .call(INSERT_TEXT, json!({ "text": SECRET }), Some(SESSION))
                .await
        });
        let request: Value = serde_json::from_str(&sent.recv().await.unwrap()).unwrap();
        cdp.dispatch(
            json!({"id": request["id"], "result": {}})
                .to_string()
                .as_bytes(),
        );
        call.await.unwrap().unwrap();
        cdp.notify(
            KEY_EVENT,
            json!({ "type": "char", "text": SECRET }),
            Some(SESSION),
        );
        let (replies, _) = mpsc::unbounded_channel();
        cdp.forward(
            json!({ "id": 1, "method": INSERT_TEXT, "params": { "text": SECRET } }),
            replies,
        );

        let recorded: Vec<String> = locked(&cdp.recent).iter().cloned().collect();
        assert_eq!(request["params"]["text"], SECRET);
        assert_eq!(recorded.len(), 3);
        assert!(
            recorded.iter().all(|recorded| !recorded.contains(SECRET)),
            "{recorded:?}"
        );
        assert!(
            recorded
                .iter()
                .any(|recorded| recorded.ends_with(KEY_EVENT)),
            "{recorded:?}"
        );
    }

    #[tokio::test]
    async fn a_paused_request_with_a_binary_body_still_reaches_its_session() {
        let (cdp, _sent) = Cdp::new();
        let mut events = cdp.subscribe(SESSION);
        let frame = format!(
            r#"{{"method":"Fetch.requestPaused","sessionId":"{SESSION}","params":{{"requestId":"{PAUSED_REQUEST}","request":{{"method":"POST","postData":"PDF\udcff\ud800x"}}}}}}"#
        );
        assert!(serde_json::from_str::<Value>(&frame).is_err());

        cdp.dispatch(frame.as_bytes());

        let event = events.recv().await.unwrap();
        assert_eq!(event["params"]["requestId"], PAUSED_REQUEST);
        assert_eq!(
            event["params"]["request"]["postData"],
            "PDF\u{FFFD}\u{FFFD}x"
        );
    }

    #[test_case(r#""\udc80""#, Some(r#""\uFFFD""#) ; "lone_low_surrogate")]
    #[test_case(r#""\uD83D!""#, Some(r#""\uFFFD!""#) ; "lone_high_surrogate")]
    #[test_case(r#""\ude00\ud83d""#, Some(r#""\uFFFD\uFFFD""#) ; "pair_in_wrong_order")]
    #[test_case(r#""\ud83d\ude00""#, None ; "pair_kept")]
    #[test_case(r#""\\udc80""#, None ; "escaped_backslash_kept")]
    #[test_case(r#""\\\udc80""#, Some(r#""\\\uFFFD""#) ; "surrogate_after_escaped_backslash")]
    #[test_case(r#""\u00e9\n""#, None ; "other_escapes_kept")]
    fn lone_surrogates_read_as_replacement_characters(raw: &str, repaired: Option<&str>) {
        assert_eq!(
            without_lone_surrogates(raw.as_bytes()),
            repaired.map(|repaired| repaired.as_bytes().to_vec())
        );
    }

    #[tokio::test]
    async fn closing_fails_every_waiting_call() {
        let (cdp, _sent) = Cdp::new();
        let caller = Arc::clone(&cdp);
        let call =
            tokio::spawn(async move { caller.call("Target.getTargets", json!({}), None).await });
        while locked(&cdp.pending).is_empty() {
            tokio::task::yield_now().await;
        }
        cdp.close();
        assert_eq!(call.await.unwrap(), Err(CdpError::Closed));
        assert!(cdp.closed().is_cancelled());
    }

    #[tokio::test]
    async fn no_answer_is_waited_for_on_a_closed_connection() {
        let (cdp, _sent) = Cdp::new();
        let before = cdp.ask(CAPTURE, json!({}), Some(SESSION));

        cdp.close();

        assert_eq!(before.await, Ok(Err(CdpError::Closed)));
        assert!(cdp.ask(CAPTURE, json!({}), Some(SESSION)).await.is_err());
    }
}
