//! Sessions the host spawns for a native client, beside the ACP clients attached to them.

use caudra_agent::session::NativeSubscription;
use caudra_agent::session::control::{ControlError, ControlReply, QueueRequest, SessionCommand};
use caudra_agent::types::AgentEvent;
use serde_json::{Value, json};
use smol::{Timer, future};

use super::{Host, Reply, is_response, methods, update_kind, updates};
use crate::server::{ALREADY_OPEN, Open, TabParams};
use crate::test_support::FRAME_TIMEOUT;

const PROJECT: &str = "project";
const PROMPT: &str = "rename foo to bar";
const REPLY: &str = "Renamed.";
const NO_EVENT: &str = "the native client hears the session's events";

/// The text of every event `events` hears up to and including `REPLY`, after checking each
/// follows the one before it, from the first event the session published.
fn texts_until_reply(events: &NativeSubscription) -> Vec<String> {
    let mut sequence = events.snapshot.sequence;
    let mut texts = Vec::new();
    loop {
        let event = smol::block_on(future::or(
            async { events.recv_sequenced_async().await.expect(NO_EVENT) },
            async {
                Timer::after(FRAME_TIMEOUT).await;
                panic!("{NO_EVENT}");
            },
        ));
        assert_eq!(
            event.sequence,
            sequence + 1,
            "the native client missed an event"
        );
        sequence = event.sequence;
        if let AgentEvent::TextDelta { text } = &event.envelope.event {
            texts.push(text.clone());
            if text == REPLY {
                return texts;
            }
        }
    }
}

/// A session opened for a native client runs a turn an attached ACP client prompted, and both
/// hear it; once the host stopped, the native control is refused as closed.
#[test]
fn a_natively_opened_session_runs_a_turn_both_its_clients_hear() {
    super::isolated(|| {
        let host = Host::start();
        let mut client = host.connect();
        let (cwd, script) = client.project(PROJECT);
        let attachment = smol::block_on(
            host.host
                .open_native(Open::New { cwd: cwd.clone() }, TabParams::default()),
        )
        .unwrap();
        let id = attachment.events.snapshot.session_id.unwrap();
        let sid = json!(id.to_string());

        let resumed = client.reopen(methods::SESSION_RESUME, &sid, &cwd);
        let prompt = client.prompt(&sid, PROMPT);
        script.reply(Reply::Text(REPLY));
        let frames = client.until_response(prompt);
        let native = texts_until_reply(&attachment.events);
        host.shutdown();
        let (reply, _) = ControlReply::channel();
        let after_stop = attachment
            .control
            .request(SessionCommand::Queue(QueueRequest::List { reply }).into());

        assert!(
            resumed.last().unwrap().get("result").is_some(),
            "{resumed:?}"
        );
        let heard: Vec<&Value> = frames
            .iter()
            .filter(|frame| update_kind(frame) == Some(updates::AGENT_MESSAGE_CHUNK))
            .map(|frame| &frame["params"]["update"]["content"]["text"])
            .collect();
        assert_eq!(heard, [REPLY]);
        assert!(is_response(frames.last().unwrap(), prompt));
        assert_eq!(native, [REPLY]);
        assert!(matches!(after_stop, Err(ControlError::Closed)));
    });
}

/// A native client loads a stored session, but not one the host already runs.
#[test]
fn a_native_client_loads_a_stored_session_the_host_does_not_run() {
    super::isolated(|| {
        let host = Host::start();
        let mut client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let (sid, _) = client.open(&cwd);
        let close = client.request(methods::SESSION_CLOSE, json!({"sessionId": sid}));
        client.response(close);
        let id = sid.as_str().unwrap().parse().unwrap();
        let load = || {
            smol::block_on(host.host.open_native(
                Open::Load {
                    session: id,
                    cwd: cwd.clone(),
                },
                TabParams::default(),
            ))
        };

        let loaded = load().unwrap();
        let again = load().err().unwrap();
        host.shutdown();

        assert_eq!(loaded.events.snapshot.session_id, Some(id));
        assert_eq!(again.message, ALREADY_OPEN);
    });
}
