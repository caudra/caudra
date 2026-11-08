//! `_caudra/btw/*`: a side question beside a session's conversation, as the
//! TUI's `/btw` asks it. It reads the conversation as it stands, answers with
//! read-only tools, and never enters the transcript or waits on a turn. The
//! session's owner runs it and tells every attached client.

use std::ops::Not;
use std::sync::{Arc, Mutex};

use agent_client_protocol_schema::v1::{Error as AcpError, SessionId};
use caudra_agent::agent::aside::{AsideChange, AsideEvent};
use caudra_agent::session::control::{
    AsideAdmission, AsidePrompt, AsideRequest, ControlError, Controller, SessionCommand,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::dispatch::ext_response;
use crate::errors::{control_error, invalid_params, invalid_request, parse_params};
use crate::locked;
use crate::outbound::Caller;
use crate::owner::Owner;
use crate::server::Server;

pub(crate) const BTW_ASK: &str = "_caudra/btw/ask";
pub(crate) const BTW_CANCEL: &str = "_caudra/btw/cancel";
pub(crate) const BTW_STARTED: &str = "_caudra/btw/started";
pub(crate) const BTW_UPDATE: &str = "_caudra/btw/update";
pub(crate) const BTW_ENDED: &str = "_caudra/btw/ended";
pub(crate) const STILL_ANSWERING: &str = "a side question is still being answered";
pub(crate) const SEND_A_PROMPT_FIRST: &str =
    "this session has sent no request since it opened here: send a prompt first, then ask";
pub(crate) const NO_ASIDES: &str = "this session cannot answer side questions";
pub(crate) const EMPTY_QUESTION: &str = "the side question is empty";
pub(crate) const QUESTION_TOO_LARGE: &str = "the side question is over 64 KiB";
const MAX_QUESTION_BYTES: usize = 64 * 1024;
const RUN_ID_REQUIRED: &str = "cancelling an adopted side question requires its runId";
const RETAINED_THREAD: &str =
    "the session owner retains side threads; newThread is not supported here";

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Ask {
    session_id: SessionId,
    question: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    task_id: Option<String>,
    #[serde(default)]
    new_thread: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Asked {
    aside_id: String,
    run_id: u64,
}

impl Asked {
    fn run(run_id: u64) -> Self {
        Self {
            aside_id: run_id.to_string(),
            run_id,
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Target {
    session_id: SessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    run_id: Option<u64>,
}

#[derive(Serialize)]
struct Cancelled {
    cancelled: bool,
}

/// Which thread a published side question asks in, beside its change.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Origin<'a> {
    run_id: u64,
    thread_id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    task_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    controller: Option<&'a Controller>,
    #[serde(skip_serializing_if = "Not::not")]
    clarifying: bool,
}

#[derive(Serialize)]
struct Started<'a> {
    question: &'a str,
}

/// The side question this server last started in a session it runs, which a
/// cancel that names no run stops.
#[derive(Clone, Default)]
pub(crate) struct Btw(Arc<Mutex<Option<u64>>>);

fn validated(question: &str) -> Result<(), AcpError> {
    if question.trim().is_empty() {
        return Err(invalid_params(EMPTY_QUESTION));
    }
    if question.len() > MAX_QUESTION_BYTES {
        return Err(invalid_params(QUESTION_TOO_LARGE));
    }
    Ok(())
}

/// A notification's params for `aside_id`: `body`'s fields beside the ids.
pub(crate) fn notice(sid: &SessionId, aside_id: &str, body: &impl Serialize) -> Value {
    let mut params = json!({ "sessionId": sid, "asideId": aside_id });
    extend(&mut params, body);
    params
}

fn extend(params: &mut Value, body: &impl Serialize) {
    if let (Some(params), Ok(Value::Object(body))) =
        (params.as_object_mut(), serde_json::to_value(body))
    {
        params.extend(body);
    }
}

/// The notification every client of `sid` gets of `event`, a side question
/// the session's owner runs.
pub(crate) fn published(sid: &SessionId, event: &AsideEvent) -> (&'static str, Value) {
    let origin = Origin {
        run_id: event.aside_id,
        thread_id: event.thread_id,
        task_id: event.task_id.as_deref(),
        controller: event.controller.as_ref(),
        clarifying: event.clarifying,
    };
    let mut params = notice(sid, &origin.run_id.to_string(), &origin);
    let method = match &event.change {
        AsideChange::Started { question } => {
            extend(&mut params, &Started { question });
            BTW_STARTED
        }
        AsideChange::Update { delta } => {
            extend(&mut params, delta);
            BTW_UPDATE
        }
        AsideChange::Ended { end } => {
            extend(&mut params, end);
            BTW_ENDED
        }
    };
    (method, params)
}

impl Server {
    /// Puts the question to the session's owner, which answers at admission
    /// and tells every attached client of the run on the session's stream.
    pub(crate) fn ask_btw(&self, caller: Caller, raw: &Value) {
        let prepared = parse_params::<Ask>(raw).and_then(|ask| {
            validated(&ask.question)?;
            Ok((self.attached(&ask.session_id, caller.connection)?, ask))
        });
        let (state, ask) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => return self.respond(caller, Err(error)),
        };
        if ask.new_thread && matches!(state.owner, Owner::Adopted { .. }) {
            return self.respond(caller, Err(invalid_params(RETAINED_THREAD)));
        }
        let controller = match &state.owner {
            Owner::Adopted { .. } => locked(&state.pending)
                .turns
                .controller(caller.connection, &state.outbound),
            Owner::Spawned { .. } => state.outbound.controller(caller.connection),
        };
        let prompt = match ask.new_thread {
            true => AsidePrompt::NewThread(ask.question.into()),
            false => AsidePrompt::Question(ask.question.into()),
        };
        let starting = state.owner.command(|reply| {
            SessionCommand::Aside(AsideRequest::Start {
                task_id: ask.task_id,
                prompt,
                controller: Some(controller),
                reply,
            })
        });
        let (outbound, last) = (state.outbound.clone(), state.btw.clone());
        state.owner.dispatch(async move {
            let result = match starting.await {
                Ok(AsideAdmission::Started { run_id, .. }) => {
                    *locked(&last.0) = Some(run_id);
                    ext_response(&Asked::run(run_id))
                }
                Ok(AsideAdmission::Busy) => Err(invalid_request(STILL_ANSWERING)),
                Ok(AsideAdmission::Unready) => Err(invalid_request(SEND_A_PROMPT_FIRST)),
                Ok(AsideAdmission::Refused(_)) | Err(ControlError::Unsupported(_)) => {
                    Err(invalid_request(NO_ASIDES))
                }
                Err(error) => Err(control_error(error)),
            };
            outbound.reply(caller, result);
        });
    }

    pub(crate) fn cancel_btw(&self, caller: Caller, raw: &Value) {
        let prepared = parse_params::<Target>(raw).and_then(|target| {
            Ok((
                self.attached(&target.session_id, caller.connection)?,
                target,
            ))
        });
        let (state, target) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => return self.respond(caller, Err(error)),
        };
        let run_id = match (&state.owner, target.run_id) {
            (_, Some(run_id)) => run_id,
            (Owner::Adopted { .. }, None) => {
                return self.respond(caller, Err(invalid_params(RUN_ID_REQUIRED)));
            }
            (Owner::Spawned { .. }, None) => match *locked(&state.btw.0) {
                Some(run_id) => run_id,
                None => return self.respond(caller, ext_response(&Cancelled { cancelled: false })),
            },
        };
        let stopping = state
            .owner
            .command(move |reply| SessionCommand::Aside(AsideRequest::Stop { run_id, reply }));
        let outbound = state.outbound.clone();
        state.owner.dispatch(async move {
            let result = stopping
                .await
                .map_err(control_error)
                .and_then(|cancelled| ext_response(&Cancelled { cancelled }));
            outbound.reply(caller, result);
        });
    }
}

#[cfg(test)]
mod tests {
    use caudra_agent::agent::aside::{AsideDelta, AsideEnd, AsideOutcome, AsideToolStatus};
    use caudra_agent::session::SessionEvents;
    use caudra_agent::session::control::{AsideRefusal, SessionRequest};
    use flume::Receiver;
    use test_case::test_case;

    use super::*;
    use crate::outbound::{ConnectionId, Frame};
    use crate::session::EventPump;
    use crate::test_support::{
        PROMPT_ID, TestServer, chat_fixture, control_request, no_server, settled,
    };

    const SID: &str = "4Qm8Mfo2VLLqDxkCzGtGv3";
    const QUESTION: &str = "what does the retry loop back off to?";
    const ANSWER: &str = "Thirty seconds, doubling from one.";
    const TOOL_CALL_ID: &str = "toolu_01";
    const TOOL: &str = "file_read";
    const SUMMARY: &str = "src/retry.rs";
    const PROVIDER_DOWN: &str = "the provider is unavailable";
    const TASK_ID: &str = "native-task";
    const RUN_ID: u64 = 17;
    const THREAD_ID: u64 = 3;
    const ASKER: &str = "Firefox on macOS";
    const CONTROLLER_ID: &str = "CDcHjQuzqZTiHXXc2Xiib";
    const BTW_FRAME: &str = "a side question notification";

    #[test]
    fn an_adopted_aside_names_its_asker_and_leaves_its_end_to_the_session_stream() {
        let mut test = TestServer::with_session();
        let requests = test.adopt_session_control();
        test.server
            .handle_message(json!({"id": PROMPT_ID, "method": BTW_ASK, "params": {
                "sessionId": test.sid, "taskId": TASK_ID, "question": QUESTION,
            }}));
        let SessionRequest::Command(SessionCommand::Aside(AsideRequest::Start {
            task_id,
            prompt,
            controller,
            reply,
        })) = control_request(&requests)
        else {
            panic!("expected native aside request")
        };
        assert_eq!(task_id.as_deref(), Some(TASK_ID));
        assert!(matches!(
            prompt,
            AsidePrompt::Question(ask) if ask.header == QUESTION && ask.question.text == QUESTION
        ));
        assert_eq!(
            controller.map(|controller| controller.label),
            Some(format!("ACP {}", ConnectionId::TEST))
        );
        let (_finished, completion) = flume::bounded(1);
        reply.send(Ok(AsideAdmission::Started {
            run_id: RUN_ID,
            completion,
        }));
        assert_eq!(
            test.awaited_message()["result"],
            json!({"asideId": RUN_ID.to_string(), "runId": RUN_ID})
        );
        assert!(test.frames.is_empty());
    }

    #[test_case(AsideAdmission::Busy, STILL_ANSWERING; "busy")]
    #[test_case(AsideAdmission::Refused(AsideRefusal::NoConversation), NO_ASIDES; "no_conversation")]
    #[test_case(AsideAdmission::Refused(AsideRefusal::Unreadable(String::new())), NO_ASIDES; "unreadable")]
    #[test_case(AsideAdmission::Refused(AsideRefusal::NothingToCatchUp), NO_ASIDES; "nothing_to_catch_up")]
    #[test_case(AsideAdmission::Refused(AsideRefusal::FrontEndOnly), NO_ASIDES; "front_end_only")]
    fn an_adopted_refusal_says_why(admission: AsideAdmission, reason: &str) {
        let mut test = TestServer::with_session();
        let requests = test.adopt_session_control();
        test.server
            .handle_message(json!({"id": PROMPT_ID, "method": BTW_ASK, "params": {
                "sessionId": test.sid, "question": QUESTION,
            }}));
        let SessionRequest::Command(SessionCommand::Aside(AsideRequest::Start { reply, .. })) =
            control_request(&requests)
        else {
            panic!("expected native aside request")
        };
        reply.send(Ok(admission));
        assert_eq!(test.awaited_message()["error"]["message"], json!(reason));
    }

    #[test_case(BTW_ASK, json!({"question": QUESTION, "newThread": true}), RETAINED_THREAD; "no_silent_new_thread")]
    #[test_case(BTW_CANCEL, json!({}), RUN_ID_REQUIRED; "no_unfenced_native_stop")]
    fn adopted_aside_requests_do_not_silently_change_meaning(
        method: &str,
        mut params: Value,
        error: &str,
    ) {
        let mut test = TestServer::with_session();
        let requests = test.adopt_session_control();
        params["sessionId"] = json!(test.sid);
        test.server
            .handle_message(json!({"id": PROMPT_ID, "method": method, "params": params}));
        assert_eq!(test.next_message()["error"]["data"], error);
        assert!(requests.is_empty());
    }

    fn running(summary: Option<&str>) -> AsideDelta {
        AsideDelta::Tool {
            tool_call_id: TOOL_CALL_ID.into(),
            tool: TOOL.into(),
            status: AsideToolStatus::Running,
            summary: summary.map(Into::into),
        }
    }

    fn answered() -> AsideEnd {
        AsideEnd {
            outcome: AsideOutcome::Answered,
            answer: Some(ANSWER.into()),
            error: None,
        }
    }

    fn asker() -> Controller {
        Controller {
            id: CONTROLLER_ID.parse().unwrap(),
            label: ASKER.into(),
        }
    }

    fn shared(change: AsideChange, controller: Option<Controller>) -> AsideEvent {
        AsideEvent {
            aside_id: RUN_ID,
            thread_id: THREAD_ID,
            task_id: Some(TASK_ID.into()),
            controller,
            clarifying: false,
            change,
        }
    }

    async fn btw_frame(frames: &Receiver<Frame>) -> Value {
        loop {
            let frame = settled(BTW_FRAME, frames.recv_async())
                .await
                .unwrap()
                .message();
            if frame["method"]
                .as_str()
                .is_some_and(|method| method.starts_with("_caudra/btw/"))
            {
                return frame;
            }
        }
    }

    /// A side question the owner runs reaches every client attached to the
    /// session, whoever asked it, under the run, thread, task and asker.
    #[test_case(Some(asker()); "asked_remotely")]
    #[test_case(None; "asked_on_the_owner")]
    fn an_owner_aside_reaches_every_attached_client(controller: Option<Controller>) {
        smol::block_on(Box::pin(async {
            let mut test = Box::new(TestServer::with_session());
            let _requests = test.adopt_session_control();
            let (other, other_frames) = test.connect();
            assert!(
                test.session()
                    .outbound
                    .join(&test.server.connections[&other].outbound)
                    .is_empty()
            );
            let (publisher, _, events) = SessionEvents::channel(Default::default());
            EventPump {
                events,
                ..test.session_mut().event_pump(no_server(), None)
            }
            .spawn();
            let changes = [
                AsideChange::Started {
                    question: QUESTION.into(),
                },
                AsideChange::Update {
                    delta: AsideDelta::Text {
                        text: ANSWER.into(),
                    },
                },
                AsideChange::Ended { end: answered() },
            ];
            for change in changes.clone() {
                publisher
                    .send(shared(change, controller.clone()).envelope())
                    .unwrap();
            }
            for frames in [&test.frames, &other_frames] {
                for change in &changes {
                    let frame = btw_frame(frames).await;
                    let (method, params) =
                        published(&test.sid, &shared(change.clone(), controller.clone()));
                    assert_eq!(frame["method"], method);
                    assert_eq!(frame["params"], params);
                    assert_eq!(frame["params"]["runId"], RUN_ID);
                    assert_eq!(frame["params"]["threadId"], THREAD_ID);
                    assert_eq!(frame["params"]["taskId"], TASK_ID);
                    assert_eq!(
                        frame["params"]["controller"]["label"].as_str(),
                        controller
                            .as_ref()
                            .map(|controller| controller.label.as_str())
                    );
                }
            }
        }));
    }

    fn ask(params: Value) -> Value {
        let mut test = TestServer::with_session();
        let mut params = params;
        params["sessionId"] = json!(test.sid);
        test.server.handle_message(json!({
            "jsonrpc": "2.0", "id": PROMPT_ID, "method": BTW_ASK, "params": params,
        }));
        test.awaited_message()
    }

    #[test_case(json!({"question": "  \n"}), EMPTY_QUESTION ; "empty")]
    #[test_case(json!({"question": "x".repeat(MAX_QUESTION_BYTES + 1)}), QUESTION_TOO_LARGE ; "too_large")]
    fn a_question_the_server_cannot_put_is_refused(params: Value, reason: &str) {
        assert_eq!(ask(params)["error"]["data"], json!(reason));
    }

    #[test]
    fn a_session_without_a_side_conversation_refuses_a_question() {
        assert_eq!(
            ask(json!({"question": QUESTION}))["error"]["message"],
            json!(NO_ASIDES)
        );
    }

    #[test]
    fn a_cancel_with_nothing_running_cancels_nothing() {
        let mut test = TestServer::with_session();
        test.server.handle_message(json!({
            "jsonrpc": "2.0", "id": PROMPT_ID, "method": BTW_CANCEL,
            "params": {"sessionId": test.sid},
        }));
        assert_eq!(test.next_message()["result"], json!({"cancelled": false}));
    }

    /// What a client hears of a server-held session's side question, which
    /// takes no task target.
    fn spawned_params(sid: &SessionId, change: AsideChange) -> Value {
        let event = AsideEvent {
            task_id: None,
            ..shared(change, Some(asker()))
        };
        published(sid, &event).1
    }

    #[test]
    fn the_payloads_match_the_web_fixtures() {
        let sid = SessionId::new(SID);
        let ask = Ask {
            session_id: sid.clone(),
            question: QUESTION.into(),
            task_id: None,
            new_thread: false,
        };
        let updates = [
            AsideDelta::Thinking {
                text: "Looking for the loop".into(),
            },
            running(Some(SUMMARY)),
            AsideDelta::Tool {
                tool_call_id: TOOL_CALL_ID.into(),
                tool: TOOL.into(),
                status: AsideToolStatus::Completed,
                summary: None,
            },
            AsideDelta::Text {
                text: ANSWER.into(),
            },
        ]
        .map(|delta| spawned_params(&sid, AsideChange::Update { delta }));
        let endings = [
            answered(),
            AsideEnd::cancelled(),
            AsideEnd {
                outcome: AsideOutcome::Failed,
                answer: None,
                error: Some(PROVIDER_DOWN.into()),
            },
        ]
        .map(|end| spawned_params(&sid, AsideChange::Ended { end }));
        let clarifying = AsideEvent {
            task_id: None,
            controller: None,
            clarifying: true,
            ..shared(
                AsideChange::Started {
                    question: QUESTION.into(),
                },
                None,
            )
        };
        let shared = [
            shared(
                AsideChange::Started {
                    question: QUESTION.into(),
                },
                Some(asker()),
            ),
            shared(
                AsideChange::Update {
                    delta: running(Some(SUMMARY)),
                },
                Some(asker()),
            ),
            shared(AsideChange::Ended { end: answered() }, Some(asker())),
            clarifying,
        ]
        .map(|event| {
            let (method, params) = published(&sid, &event);
            json!({"method": method, "params": params})
        });

        chat_fixture("btw-ask", &serde_json::to_value(ask).unwrap());
        chat_fixture(
            "btw-asked",
            &serde_json::to_value(Asked::run(RUN_ID)).unwrap(),
        );
        chat_fixture(
            "btw-started",
            &spawned_params(
                &sid,
                AsideChange::Started {
                    question: QUESTION.into(),
                },
            ),
        );
        chat_fixture("btw-update", &json!(updates));
        chat_fixture("btw-ended", &json!(endings));
        chat_fixture("btw-shared", &json!(shared));
    }
}
