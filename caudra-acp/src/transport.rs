use std::fmt;
use std::future::poll_fn;
use std::io;
use std::mem;
use std::pin::Pin;
use std::task::{Poll, ready};

use agent_client_protocol_schema::v1::RequestId;
use serde::Deserializer;
use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, Visitor};
use serde_json::Value;
use smol::future;
use smol::io::{AsyncBufRead, AsyncWrite, AsyncWriteExt};
use tracing::warn;

use crate::outbound::{Frame, Frames, Written};

pub(crate) const MAX_LINE_BYTES: usize = 64 * 1024 * 1024;
/// Stdio writes every line whole, however long.
pub(crate) const UNLIMITED_LINE_BYTES: usize = usize::MAX;
pub(crate) const FELL_BEHIND: &str = "the client fell too far behind reading";
/// Enough of an oversized line to find the id of a request that leads with it.
pub(crate) const OVERSIZED_HEAD_BYTES: usize = 64 * 1024;
/// What the line being read keeps room for between lines, so one long line
/// does not hold its length for the connection's life.
const READ_LINE_BYTES: usize = 64 * 1024;
/// Batches many small frames into one write, while a writer holds no more
/// than this between writes however much its client is sent.
const BATCH_BYTES: usize = 1024 * 1024;
const NEWLINE: u8 = b'\n';
const ID_FIELD: &str = "id";
const METHOD_FIELD: &str = "method";
const RESULT_FIELD: &str = "result";
const ERROR_FIELD: &str = "error";

pub(crate) enum Inbound {
    Message(Value),
    /// A request too large to read, answered so its caller does not wait forever.
    Oversized(RequestId),
}

/// Delivers each line until `deliver` declines one or input ends. A line that
/// is not JSON, or too long to hold, is skipped so one bad line cannot end the
/// session for everyone.
pub(crate) async fn read_messages(
    mut reader: impl AsyncBufRead + Unpin,
    max_line: usize,
    mut deliver: impl FnMut(Inbound) -> bool,
) -> io::Result<()> {
    let mut line = Vec::new();
    while let Some(overflowed) = read_capped_line(&mut reader, max_line, &mut line).await? {
        let inbound = if overflowed {
            oversized_request(&line)
        } else {
            parse_line(&line)
        };
        if let Some(inbound) = inbound
            && !deliver(inbound)
        {
            break;
        }
        line.clear();
        line.shrink_to(READ_LINE_BYTES);
    }
    Ok(())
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
        // One poll per fill: `fill_buf` polls twice and panics when the second
        // poll is pending, which `Unblock` is once it has reported end of input.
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
                    let wanted = head.saturating_sub(line.len());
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

fn parse_line(line: &[u8]) -> Option<Inbound> {
    let trimmed = line.trim_ascii();
    if trimmed.is_empty() {
        return None;
    }
    match serde_json::from_slice(trimmed) {
        Ok(message) => Some(Inbound::Message(message)),
        Err(error) => {
            warn!(%error, bytes = trimmed.len(), "skipped a stdin line that is not JSON");
            None
        }
    }
}

fn oversized_request(head: &[u8]) -> Option<Inbound> {
    match head_of(head) {
        RequestHead {
            id: Some(id),
            method: true,
            ..
        } => {
            warn!(?id, "rejected a request over the stdin line limit");
            Some(Inbound::Oversized(id))
        }
        _ => {
            warn!("skipped a stdin line over the limit without a readable request id");
            None
        }
    }
}

/// What the fields leading a message say of it, read from its `head`. The
/// head may be cut mid-value or nest past what serde reads, so the parse
/// fails once past the fields it could read; those it did read are all that
/// matter.
pub(crate) fn head_of(head: &[u8]) -> RequestHead {
    let mut found = RequestHead::default();
    let _ = (&mut found).deserialize(&mut serde_json::Deserializer::from_slice(head));
    found
}

/// The fields leading a JSON-RPC message, as far as they could be read.
#[derive(Default)]
pub(crate) struct RequestHead {
    pub(crate) id: Option<RequestId>,
    /// It names a method: a request or notification.
    pub(crate) method: bool,
    /// It holds a result or an error: an answer.
    pub(crate) answers: bool,
}

impl<'de> DeserializeSeed<'de> for &mut RequestHead {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for &mut RequestHead {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("a JSON-RPC message")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                ID_FIELD => self.id = Some(map.next_value()?),
                METHOD_FIELD => {
                    map.next_value::<IgnoredAny>()?;
                    self.method = true;
                }
                RESULT_FIELD | ERROR_FIELD => {
                    self.answers = true;
                    map.next_value::<IgnoredAny>()?;
                }
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(())
    }
}

/// Writes what is queued until an `End` frame. Ends with the first failed
/// write, since a client that stopped reading is gone, or once the client
/// fell further behind than its queue's budget.
pub(crate) async fn write_frames(
    frames: Frames,
    mut out: impl AsyncWrite + Unpin,
) -> io::Result<()> {
    let mut batch = Vec::new();
    let write = write_batches(&frames, &mut out, &mut batch);
    let cut = async {
        frames.cut().await;
        Err(io::Error::other(FELL_BEHIND))
    };
    future::or(write, cut).await
}

/// Writes queued lines in batches of at most [`BATCH_BYTES`] through `batch`,
/// each handed over once the next line would not fit or nothing more is
/// queued, so `batch` never grows past that. A line that alone fills a batch
/// is written as it is. Each write retires what it handed the client.
async fn write_batches(
    frames: &Frames,
    out: &mut (impl AsyncWrite + Unpin),
    batch: &mut Vec<u8>,
) -> io::Result<()> {
    let mut written = Written::default();
    loop {
        let frame = match frames.queue.try_recv() {
            Ok(frame) => frame,
            Err(_) if !batch.is_empty() => {
                hand_over(frames, out, batch, &mut written).await?;
                continue;
            }
            Err(_) => match frames.queue.recv_async().await {
                Ok(frame) => frame,
                Err(_) => return Ok(()),
            },
        };
        let (line, flush, replayed) = match frame {
            Frame::Line { line, flush } => (line, flush, false),
            Frame::Replay(line) => (line, false, true),
            Frame::End => return hand_over(frames, out, batch, &mut written).await,
        };
        let alone = line.len() >= BATCH_BYTES;
        if !batch.is_empty() && (alone || batch.len() + line.len() >= BATCH_BYTES) {
            hand_over(frames, out, batch, &mut written).await?;
        }
        if replayed {
            written.replay += line.len();
        } else {
            written.live += line.len();
        }
        if alone {
            out.write_all(line.as_bytes()).await?;
            out.write_all(&[NEWLINE]).await?;
            hand_over(frames, out, batch, &mut written).await?;
            continue;
        }
        let needed = batch.len() + line.len() + 1;
        if needed > batch.capacity() {
            batch.reserve_exact(needed.next_power_of_two().min(BATCH_BYTES) - batch.len());
        }
        batch.extend_from_slice(line.as_bytes());
        batch.push(NEWLINE);
        if flush {
            hand_over(frames, out, batch, &mut written).await?;
        }
    }
}

/// Writes `batch` and retires `written`, the lines it and the writes since
/// the last hand-over held.
async fn hand_over(
    frames: &Frames,
    out: &mut (impl AsyncWrite + Unpin),
    batch: &mut Vec<u8>,
    written: &mut Written,
) -> io::Result<()> {
    out.write_all(batch).await?;
    out.flush().await?;
    frames.wrote(&mem::take(written));
    batch.clear();
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::task::Context;

    use agent_client_protocol_schema::v1::{
        AgentResponse, ContentBlock, ContentChunk, Error as AcpError, SessionId, SessionUpdate,
        SetSessionModeResponse, TextContent,
    };
    use serde_json::json;
    use smol::io::{AsyncRead, Cursor};
    use test_case::test_case;

    use super::*;
    use crate::outbound::shape::NOT_SHOWN_IN_THE_BROWSER;
    use crate::outbound::{ConnectionId, Outbound};

    const SMALL_LIMIT: usize = 64;
    const OVERSIZED_ID: i64 = 7;
    const KEPT_LINES: usize = 3;
    const SENT_LINES: i64 = 10;
    const REPLAYED_BUDGETS: usize = 10;
    const BATCHED_LINES: usize = 40;
    const BATCHED_LINE_BYTES: usize = 100 * 1024;
    const OVERSIZED_LINE_BYTES: usize = 3 * BATCH_BYTES;
    const HALF_BATCH_PLUS_LINE_BYTES: usize = 600 * 1024;
    const FED_LINES: usize = 10;
    const BROWSER_LINE_BYTES: usize = 64 * 1024;
    const BROWSER_BUDGET_BYTES: usize = 4 * BROWSER_LINE_BYTES;
    /// A tool's output, which its card holds twice, past the budget alone.
    const TOOL_OUTPUT_BYTES: usize = 2 * BROWSER_BUDGET_BYTES;

    fn read(input: &[u8], max_line: usize) -> Vec<Inbound> {
        let mut delivered = Vec::new();
        smol::block_on(read_messages(Cursor::new(input), max_line, |inbound| {
            delivered.push(inbound);
            true
        }))
        .unwrap();
        delivered
    }

    fn messages(delivered: &[Inbound]) -> Vec<Value> {
        delivered
            .iter()
            .filter_map(|inbound| match inbound {
                Inbound::Message(message) => Some(message.clone()),
                Inbound::Oversized(_) => None,
            })
            .collect()
    }

    fn padding() -> String {
        "x".repeat(SMALL_LIMIT * 2)
    }

    #[test]
    fn stray_lines_are_skipped_and_reading_goes_on() {
        let input = b"not json\n\n   \n{\"id\":1}\n\xff\xfe\n{\"id\":2}";
        let delivered = read(input, MAX_LINE_BYTES);
        assert_eq!(messages(&delivered), [json!({"id": 1}), json!({"id": 2})]);
    }

    #[test_case(format!(r#"{{"jsonrpc":"2.0","id":{OVERSIZED_ID},"method":"session/prompt","params":{{"pad":"{}"}}}}"#, padding()), Some(OVERSIZED_ID) ; "request_leading_with_its_id")]
    #[test_case(format!(r#"{{"jsonrpc":"2.0","method":"session/prompt","params":{{"pad":"{}"}},"id":{OVERSIZED_ID}}}"#, padding()), None ; "id_beyond_the_head")]
    #[test_case(format!(r#"{{"jsonrpc":"2.0","id":{OVERSIZED_ID},"result":{{"pad":"{}"}}}}"#, padding()), None ; "client_response")]
    fn an_oversized_line_is_answered_only_when_its_request_id_is_readable(
        message: String,
        answered: Option<i64>,
    ) {
        let mut input = message.into_bytes();
        input.extend_from_slice(b"\n{\"id\":3}\n");
        let delivered = read(&input, SMALL_LIMIT);
        let oversized: Vec<_> = delivered
            .iter()
            .filter_map(|inbound| match inbound {
                Inbound::Oversized(id) => Some(id.clone()),
                Inbound::Message(_) => None,
            })
            .collect();
        assert_eq!(oversized, Vec::from_iter(answered.map(RequestId::Number)));
        assert_eq!(messages(&delivered), [json!({"id": 3})]);
    }

    /// Reports end of input once, then goes pending on the next poll, as
    /// `Unblock` does while it starts another read.
    struct PendingAfterEnd {
        input: Cursor<Vec<u8>>,
        ended: bool,
    }

    impl AsyncRead for PendingAfterEnd {
        fn poll_read(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            _: &mut [u8],
        ) -> Poll<io::Result<usize>> {
            unreachable!("read through the buffer")
        }
    }

    impl AsyncBufRead for PendingAfterEnd {
        fn poll_fill_buf(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<&[u8]>> {
            let this = self.get_mut();
            if this.ended {
                return Poll::Pending;
            }
            let available = ready!(Pin::new(&mut this.input).poll_fill_buf(cx))?;
            this.ended = available.is_empty();
            Poll::Ready(Ok(available))
        }

        fn consume(mut self: Pin<&mut Self>, amount: usize) {
            Pin::new(&mut self.input).consume(amount);
        }
    }

    #[test]
    fn end_of_input_ends_reading_when_polling_again_would_wait() {
        let reader = PendingAfterEnd {
            input: Cursor::new(b"{\"id\":1}\n".to_vec()),
            ended: false,
        };
        let mut delivered = Vec::new();
        smol::block_on(read_messages(reader, MAX_LINE_BYTES, |inbound| {
            delivered.push(inbound);
            true
        }))
        .unwrap();
        assert_eq!(messages(&delivered), [json!({"id": 1})]);
    }

    #[test]
    fn a_line_at_the_limit_is_read_whole() {
        let overhead = json!({"pad": ""}).to_string().len();
        let message = json!({"pad": "y".repeat(SMALL_LIMIT - overhead)}).to_string();
        assert_eq!(message.len(), SMALL_LIMIT);
        let delivered = read(format!("{message}\n").as_bytes(), SMALL_LIMIT);
        assert_eq!(messages(&delivered).len(), 1);
    }

    /// Each write the client was handed, as it was handed.
    #[derive(Default)]
    struct Writes(Vec<Vec<u8>>);

    impl AsyncWrite for Writes {
        fn poll_write(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            bytes: &[u8],
        ) -> Poll<io::Result<usize>> {
            self.0.push(bytes.to_vec());
            Poll::Ready(Ok(bytes.len()))
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    fn connection(budget: usize) -> (Outbound, Frames) {
        Outbound::connection(ConnectionId::TEST, budget, UNLIMITED_LINE_BYTES)
    }

    fn mode_set() -> Result<AgentResponse, AcpError> {
        Ok(AgentResponse::SetSessionModeResponse(
            SetSessionModeResponse::new(),
        ))
    }

    /// A flushed answer reaches the client in a write of its own, and what
    /// was queued after it in one batch, up to where the writer was ended.
    #[test]
    fn a_flushed_line_is_written_alone_and_the_rest_in_one_batch() {
        let (outbound, frames) = connection(usize::MAX);
        outbound.respond_flushed(RequestId::Number(1), mode_set());
        outbound.respond(RequestId::Number(2), mode_set());
        outbound.respond(RequestId::Number(3), mode_set());
        outbound.end();
        outbound.respond(RequestId::Number(4), mode_set());
        let mut writes = Writes::default();

        smol::block_on(write_frames(frames, &mut writes)).unwrap();

        let ids: Vec<Vec<Value>> = writes
            .0
            .iter()
            .map(|write| {
                write
                    .split(|&byte| byte == NEWLINE)
                    .filter(|line| !line.is_empty())
                    .map(|line| serde_json::from_slice::<Value>(line).unwrap()["id"].clone())
                    .collect()
            })
            .collect();
        assert_eq!(ids, [vec![json!(1)], vec![json!(2), json!(3)]]);
    }

    /// Never takes a byte, as a client that stopped reading.
    struct Frozen;

    impl AsyncWrite for Frozen {
        fn poll_write(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            _: &[u8],
        ) -> Poll<io::Result<usize>> {
            Poll::Pending
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Pending
        }

        fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Pending
        }
    }

    /// A client that stops reading costs at most its budget: what is sent
    /// past it is dropped, and its writer ends so the host can let it go.
    #[test]
    fn a_client_that_stops_reading_is_cut_off_at_its_budget() {
        let (measured, measuring) = connection(usize::MAX);
        measured.respond(RequestId::Number(0), mode_set());
        let budget = measuring.queued() * KEPT_LINES;
        let (outbound, frames) = connection(budget);
        for id in 0..SENT_LINES {
            outbound.respond(RequestId::Number(id), mode_set());
        }

        assert_eq!(frames.queued(), budget);
        assert_eq!(frames.queue.len(), KEPT_LINES);
        let error = smol::block_on(write_frames(frames, Frozen)).unwrap_err();
        assert_eq!(error.to_string(), FELL_BEHIND);
    }

    fn chunk(bytes: usize) -> SessionUpdate {
        SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(TextContent::new(
            "x".repeat(bytes),
        ))))
    }

    fn sid() -> SessionId {
        SessionId::from(String::new())
    }

    fn replay(outbound: &Outbound, updates: Vec<SessionUpdate>) {
        let mut replay = outbound.reserve_load().unwrap();
        replay.hold(&sid(), updates);
        replay.send();
    }

    /// Once its client read a replay past the budget, a connection that
    /// stalls is cut off at its plain budget again.
    #[test]
    fn a_client_that_read_its_replay_is_cut_off_at_its_plain_budget() {
        let (measured, measuring) = connection(usize::MAX);
        measured.respond(RequestId::Number(0), mode_set());
        let budget = measuring.queued() * KEPT_LINES;
        let (outbound, frames) = connection(budget);
        replay(&outbound, vec![chunk(budget * REPLAYED_BUDGETS)]);
        outbound.end();
        smol::block_on(write_batches(
            &frames,
            &mut Writes::default(),
            &mut Vec::new(),
        ))
        .unwrap();

        for id in 0..SENT_LINES {
            outbound.respond(RequestId::Number(id), mode_set());
        }

        assert_eq!(frames.queued(), budget);
        assert!(future::block_on(future::poll_once(frames.cut())).is_some());
    }

    /// A replay many batches long reaches the client whole, in writes of
    /// about a batch each, with a line that alone fills a batch handed over
    /// as it is, and leaves the writer holding no more than a batch.
    #[test]
    fn a_large_replay_leaves_the_writer_holding_one_batch_at_most() {
        let (outbound, frames) = connection(usize::MAX);
        let updates = (0..BATCHED_LINES)
            .map(|_| chunk(BATCHED_LINE_BYTES))
            .chain([chunk(OVERSIZED_LINE_BYTES)])
            .collect();
        replay(&outbound, updates);
        outbound.end();
        let mut writes = Writes::default();
        let mut batch = Vec::new();

        smol::block_on(write_batches(&frames, &mut writes, &mut batch)).unwrap();

        let (whole, batched): (Vec<&Vec<u8>>, Vec<&Vec<u8>>) =
            writes.0.iter().partition(|write| !write.contains(&NEWLINE));
        let lines = writes.0.concat();
        assert_eq!(
            lines.split(|&byte| byte == NEWLINE).count(),
            BATCHED_LINES + 2
        );
        assert!(matches!(whole[..], [line] if line.len() > OVERSIZED_LINE_BYTES));
        assert!(batched.iter().all(|write| write.len() < 2 * BATCH_BYTES));
        assert!(batch.capacity() <= BATCH_BYTES, "{}", batch.capacity());
    }

    /// Lines that each fill more than half a batch go one per write, so no
    /// write and no batch ever holds more than [`BATCH_BYTES`].
    #[test]
    fn lines_past_half_a_batch_never_grow_the_batch_past_its_bound() {
        let (outbound, frames) = connection(usize::MAX);
        replay(
            &outbound,
            vec![chunk(HALF_BATCH_PLUS_LINE_BYTES); BATCHED_LINES],
        );
        outbound.end();
        let mut writes = Writes::default();
        let mut batch = Vec::new();

        smol::block_on(write_batches(&frames, &mut writes, &mut batch)).unwrap();

        assert_eq!(writes.0.len(), BATCHED_LINES);
        assert!(writes.0.iter().all(|write| write.len() <= BATCH_BYTES));
        assert!(batch.capacity() <= BATCH_BYTES, "{}", batch.capacity());
    }

    /// Queues another line that alone fills a batch each time the client
    /// takes one whole, `left` more times or until the connection is cut
    /// off, then ends the writer.
    struct FeedsWholeLines {
        outbound: Outbound,
        left: usize,
    }

    impl AsyncWrite for FeedsWholeLines {
        fn poll_write(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            bytes: &[u8],
        ) -> Poll<io::Result<usize>> {
            if bytes.contains(&NEWLINE) && self.left > 0 {
                self.outbound.send(whole_line());
                self.left = match self.outbound.fell_behind() {
                    Some(_) => 0,
                    None => self.left - 1,
                };
                if self.left == 0 {
                    self.outbound.end();
                }
            }
            Poll::Ready(Ok(bytes.len()))
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    fn whole_line() -> Value {
        json!({"pad": "x".repeat(OVERSIZED_LINE_BYTES)})
    }

    /// Lines that each alone fill a batch, queued one behind another for as
    /// long as the client reads, are each retired once written, so a client
    /// that keeps reading is never cut off.
    #[test]
    fn whole_lines_queued_back_to_back_are_retired_as_each_is_written() {
        let (measured, measuring) = connection(usize::MAX);
        measured.send(whole_line());
        let budget = 2 * measuring.queued();
        let (outbound, frames) = connection(budget);
        outbound.send(whole_line());
        let mut client = FeedsWholeLines {
            outbound,
            left: FED_LINES,
        };

        smol::block_on(write_batches(&frames, &mut client, &mut Vec::new())).unwrap();

        assert!(future::block_on(future::poll_once(frames.cut())).is_none());
        assert_eq!(frames.queued(), 0);
    }

    fn tool_result() -> Value {
        let output = "x".repeat(TOOL_OUTPUT_BYTES);
        json!({
            "method": "session/update",
            "params": {
                "sessionId": "s",
                "update": {
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "t",
                    "status": "completed",
                    "content": [{ "type": "content", "content": { "type": "text", "text": output } }],
                    "rawOutput": output,
                },
            },
        })
    }

    fn written_lines(writes: &Writes) -> Vec<Vec<u8>> {
        writes
            .0
            .concat()
            .split(|&byte| byte == NEWLINE)
            .filter(|line| !line.is_empty())
            .map(<[u8]>::to_vec)
            .collect()
    }

    /// A tool result longer than the budget before it is shaped reaches a
    /// browser shaped, counted as what it is sent, so the browser stays
    /// connected.
    #[test]
    fn a_tool_result_past_the_budget_reaches_a_browser_shaped_and_keeps_it_connected() {
        let (outbound, frames) =
            Outbound::connection(ConnectionId::TEST, BROWSER_BUDGET_BYTES, BROWSER_LINE_BYTES);
        outbound.send(tool_result());
        outbound.end();

        assert!(outbound.fell_behind().is_none());
        let mut writes = Writes::default();
        smol::block_on(write_frames(frames, &mut writes)).unwrap();

        let lines = written_lines(&writes);
        let [line] = lines.as_slice() else {
            panic!("one line: {}", lines.len());
        };
        assert!(line.len() <= BROWSER_LINE_BYTES, "{}", line.len());
        let shown = String::from_utf8_lossy(line);
        assert!(shown.contains(NOT_SHOWN_IN_THE_BROWSER));
    }

    /// Stdio queues a line whole, counted as it is.
    #[test]
    fn an_unlimited_connection_queues_a_line_whole() {
        let (outbound, frames) = connection(usize::MAX);
        outbound.send(tool_result());
        let queued = frames.queued();
        outbound.end();
        let mut writes = Writes::default();

        smol::block_on(write_frames(frames, &mut writes)).unwrap();

        let lines = written_lines(&writes);
        let [line] = lines.as_slice() else {
            panic!("one line: {}", lines.len());
        };
        assert!(line.len() > 2 * TOOL_OUTPUT_BYTES, "{}", line.len());
        assert_eq!(queued, line.len());
    }

    struct BrokenPipe;

    impl AsyncWrite for BrokenPipe {
        fn poll_write(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            _: &[u8],
        ) -> Poll<io::Result<usize>> {
            Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()))
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    #[test]
    fn a_failed_write_ends_the_writer() {
        let (outbound, frames) = connection(usize::MAX);
        outbound.send(json!({}));
        let error = smol::block_on(write_frames(frames, BrokenPipe)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    }
}
