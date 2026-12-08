//! An ACP channel the hub opened for one session. The hub's messages that
//! name another session, or start one, never reach the host: a request
//! among them gets a JSON-RPC error, which goes to the hub between the
//! host's own lines, and a notification is dropped. The host reads each
//! line as this does, so what passes here is what it sees.

use std::io;

use caudra_storage::id::{SessionId, SessionRef};
use futures_lite::future;
use futures_lite::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
};
use serde_json::{Value, json};
use tokio::sync::mpsc;

const NEWLINE: u8 = b'\n';
const METHOD_FIELD: &str = "method";
const PARAMS_FIELD: &str = "params";
const SESSION_FIELD: &str = "sessionId";
const ID_FIELD: &str = "id";
/// Methods that start a session, which is never the one the channel reaches.
const STARTS_SESSIONS: [&str; 1] = ["session/new"];
/// JSON-RPC's code for a request the server will not run, as the host
/// answers what its link limits refuse.
const INVALID_REQUEST: i64 = -32600;
const POLICY_DENIED_KIND: &str = "policy_denied";
pub(super) const OTHER_SESSION: &str =
    "this connection reaches only the session the hub opened it for";
/// Answers waiting for a line boundary in the host's output, past which
/// the hub's next message waits for them.
const QUEUED_ANSWERS: usize = 1;

#[derive(Debug, PartialEq)]
enum Verdict {
    Pass,
    Drop,
    Answer(Vec<u8>),
}

/// Relays the hub's messages from `from_hub` to `to_host`, keeping each to
/// `session`, and the host's lines from `from_host` to `to_hub` with the
/// answers to the requests it kept back, until the host's side ends.
/// `to_host` drops once the hub's side ends, which the host reads as its
/// client leaving.
pub(super) async fn relay(
    session: SessionId,
    max_line: usize,
    from_hub: impl AsyncRead + Unpin,
    to_host: impl AsyncWrite + Unpin,
    from_host: impl AsyncRead + Unpin,
    to_hub: &mut (impl AsyncWrite + Unpin),
) -> io::Result<()> {
    let (answers, answered) = mpsc::channel(QUEUED_ANSWERS);
    let upstream = async {
        if let Err(error) = keep_to(session, max_line, from_hub, to_host, answers).await {
            tracing::debug!(%error, "the hub's side of a session's ACP channel ended");
        }
        future::pending().await
    };
    future::or(merge(from_host, to_hub, answered), upstream).await
}

/// Passes each line of `from_hub` to `to_host` unless it reaches past
/// `session`, sending the answer to a request that does on `answers`. A
/// line longer than `max_line` passes unread, as the host refuses it
/// unread.
async fn keep_to(
    session: SessionId,
    max_line: usize,
    from_hub: impl AsyncRead + Unpin,
    mut to_host: impl AsyncWrite + Unpin,
    answers: mpsc::Sender<Vec<u8>>,
) -> io::Result<()> {
    let mut from_hub = BufReader::new(from_hub);
    let limit = u64::try_from(max_line)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    let mut line = Vec::new();
    loop {
        line.clear();
        if (&mut from_hub)
            .take(limit)
            .read_until(NEWLINE, &mut line)
            .await?
            == 0
        {
            return Ok(());
        }
        if line.last() != Some(&NEWLINE) && line.len() > max_line {
            to_host.write_all(&line).await?;
            pass_rest_of_line(&mut from_hub, &mut to_host).await?;
            continue;
        }
        match judge(&line, session) {
            Verdict::Pass => to_host.write_all(&line).await?,
            Verdict::Drop => {}
            Verdict::Answer(answer) => {
                if answers.send(answer).await.is_err() {
                    return Ok(());
                }
            }
        }
    }
}

async fn pass_rest_of_line(
    from: &mut (impl AsyncBufRead + Unpin),
    to: &mut (impl AsyncWrite + Unpin),
) -> io::Result<()> {
    loop {
        let available = from.fill_buf().await?;
        if available.is_empty() {
            return Ok(());
        }
        let (length, ended) = match memchr::memchr(NEWLINE, available) {
            Some(end) => (end + 1, true),
            None => (available.len(), false),
        };
        to.write_all(&available[..length]).await?;
        from.consume(length);
        if ended {
            return Ok(());
        }
    }
}

/// Copies `from_host` to `to_hub` as it comes, and each answer `answered`
/// brings between two of its lines, ahead of the host's next.
async fn merge(
    from_host: impl AsyncRead + Unpin,
    to_hub: &mut (impl AsyncWrite + Unpin),
    mut answered: mpsc::Receiver<Vec<u8>>,
) -> io::Result<()> {
    let mut from_host = BufReader::new(from_host);
    let mut mid_line = false;
    let mut answering = true;
    loop {
        tokio::select! {
            biased;
            answer = answered.recv(), if answering && !mid_line => match answer {
                Some(answer) => to_hub.write_all(&answer).await?,
                None => answering = false,
            },
            available = from_host.fill_buf() => {
                let available = available?;
                if available.is_empty() {
                    return to_hub.flush().await;
                }
                let (length, ended) = match memchr::memchr(NEWLINE, available) {
                    Some(end) => (end + 1, true),
                    None => (available.len(), false),
                };
                to_hub.write_all(&available[..length]).await?;
                from_host.consume(length);
                mid_line = !ended;
            }
        }
    }
}

/// What becomes of the message on `line` on a channel kept to `session`.
fn judge(line: &[u8], session: SessionId) -> Verdict {
    let Ok(message) = serde_json::from_slice::<Value>(line) else {
        return Verdict::Pass;
    };
    let Some(method) = message.get(METHOD_FIELD).and_then(Value::as_str) else {
        return Verdict::Pass;
    };
    let elsewhere = message
        .get(PARAMS_FIELD)
        .and_then(|params| params.get(SESSION_FIELD))
        .is_some_and(|named| {
            named
                .as_str()
                .and_then(|named| named.parse::<SessionRef>().ok())
                .is_none_or(|named| named.id() != session)
        });
    if !elsewhere && !STARTS_SESSIONS.contains(&method) {
        return Verdict::Pass;
    }
    match message.get(ID_FIELD) {
        Some(id) => Verdict::Answer(refusal(id)),
        None => Verdict::Drop,
    }
}

fn refusal(id: &Value) -> Vec<u8> {
    let mut line = json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": INVALID_REQUEST,
            "message": OTHER_SESSION,
            "data": { "details": OTHER_SESSION, "kind": POLICY_DENIED_KIND },
        },
    })
    .to_string()
    .into_bytes();
    line.push(NEWLINE);
    line
}

#[cfg(test)]
mod tests {
    use caudra_storage::id::SessionId;
    use futures_lite::future::{self, block_on};
    use futures_lite::io::{AsyncReadExt, AsyncWriteExt};
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{
        ID_FIELD, INVALID_REQUEST, NEWLINE, OTHER_SESSION, PARAMS_FIELD, SESSION_FIELD, Verdict,
        judge, refusal, relay,
    };

    const REQUEST_ID: u64 = 7;
    const PROMPT: &str = "session/prompt";
    const LOAD: &str = "session/load";
    const NEW: &str = "session/new";
    const LIST: &str = "session/list";
    const HOST_LINE: &str = "{\"jsonrpc\":\"2.0\",\"method\":\"session/update\"}\n";
    const MAX_LINE: usize = 1024;
    const PIPE_BYTES: usize = 4096;

    #[derive(Clone, Copy)]
    enum Named {
        Bound,
        BoundLegacy,
        Other,
        Garbage,
        Nothing,
    }

    fn line(method: &str, session: SessionId, named: Named, id: bool) -> Vec<u8> {
        let mut message = json!({ "jsonrpc": "2.0", "method": method, PARAMS_FIELD: {} });
        let value = match named {
            Named::Bound => Some(Value::from(session.to_string())),
            Named::BoundLegacy => Some(Value::from(session.legacy_base58())),
            Named::Other => Some(Value::from(SessionId::generate().to_string())),
            Named::Garbage => Some(Value::from(REQUEST_ID)),
            Named::Nothing => None,
        };
        if let Some(value) = value {
            message[PARAMS_FIELD][SESSION_FIELD] = value;
        }
        if id {
            message[ID_FIELD] = REQUEST_ID.into();
        }
        let mut line = message.to_string().into_bytes();
        line.push(NEWLINE);
        line
    }

    #[test_case(PROMPT, Named::Bound, true; "a_prompt_to_its_session")]
    #[test_case(LOAD, Named::BoundLegacy, true; "a_load_of_its_session_by_its_legacy_id")]
    #[test_case(LIST, Named::Nothing, true; "a_list")]
    #[test_case(PROMPT, Named::Other, false; "a_prompt_to_another_session")]
    #[test_case(LOAD, Named::Other, false; "a_load_of_another_session")]
    #[test_case(LOAD, Named::Garbage, false; "a_load_naming_no_session_id")]
    #[test_case(NEW, Named::Nothing, false; "a_new_session")]
    fn a_kept_channel_passes_only_what_stays_in_its_session(
        method: &str,
        named: Named,
        passes: bool,
    ) {
        let session = SessionId::generate();

        let request = judge(&line(method, session, named, true), session);
        let notification = judge(&line(method, session, named, false), session);

        if passes {
            assert_eq!([request, notification], [Verdict::Pass, Verdict::Pass]);
        } else {
            let id = Value::from(REQUEST_ID);
            assert_eq!(request, Verdict::Answer(refusal(&id)));
            assert_eq!(notification, Verdict::Drop);
        }
    }

    #[test]
    fn what_is_not_a_request_passes_for_the_host_to_judge() {
        let session = SessionId::generate();
        let answer = json!({ "jsonrpc": "2.0", "id": REQUEST_ID, "result": {} }).to_string();

        assert_eq!(judge(b"not json\n", session), Verdict::Pass);
        assert_eq!(judge(answer.as_bytes(), session), Verdict::Pass);
    }

    /// The host sees what it may, and the hub gets the host's lines whole
    /// with the refusal before them, until the host's end ends the relay.
    #[test]
    fn a_kept_channel_answers_a_stray_request_between_the_hosts_lines() {
        let session = SessionId::generate();
        let stray = line(LOAD, session, Named::Other, true);
        let kept = line(PROMPT, session, Named::Bound, true);
        let long = [vec![b' '; MAX_LINE + 1], vec![NEWLINE]].concat();
        let (from_hub, mut hub) = piper::pipe(PIPE_BYTES);
        let (mut host_input, to_host) = piper::pipe(PIPE_BYTES);
        let (from_host, mut host) = piper::pipe(PIPE_BYTES);
        let (mut hub_output, mut to_hub) = piper::pipe(PIPE_BYTES);
        let peers = async {
            hub.write_all(&[stray, kept.clone(), long.clone()].concat())
                .await
                .unwrap();
            drop(hub);
            let mut seen = vec![0; kept.len() + long.len()];
            host_input.read_exact(&mut seen).await.unwrap();
            host.write_all(HOST_LINE.as_bytes()).await.unwrap();
            drop(host);
            seen
        };
        let relaying = relay(session, MAX_LINE, from_hub, to_host, from_host, &mut to_hub);

        let (relayed, seen) = block_on(future::zip(relaying, peers));
        drop(to_hub);
        let mut told = String::new();
        block_on(hub_output.read_to_string(&mut told)).unwrap();

        relayed.unwrap();
        assert_eq!(seen, [kept, long].concat());
        let id = Value::from(REQUEST_ID);
        let refused = String::from_utf8(refusal(&id)).unwrap();
        assert_eq!(told, format!("{refused}{HOST_LINE}"));
        let refused: Value = serde_json::from_str(&refused).unwrap();
        assert_eq!(refused["error"]["code"], INVALID_REQUEST);
        assert_eq!(refused["error"]["message"], OTHER_SESSION);
    }
}
