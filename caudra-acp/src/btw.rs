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
pub(crate) const CONTEXT_TOO_LARGE: &str = "the side question's form context is over 64 KiB";
pub(crate) const CONTEXT_EMPTY: &str = "the side question's form context is empty";
pub(crate) const CLARIFY_UNSUPPORTED: &str =
    "this session does not take side questions about a question form";
const MAX_QUESTION_BYTES: usize = 64 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Ask {
    session_id: SessionId,
    question: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    task_id: Option<String>,
    #[serde(default)]
    new_thread: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    clarify: Option<Clarify>,
}

/// The question form waiting on an answer that a side question is about, as the client shows
/// it.
#[derive(Deserialize, Serialize)]
struct Clarify {
    context: String,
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

/// What an ACP client asks: a question, a new thread, or a question about the form `clarify`
/// names, asked in the thread of its own a clarification keeps.
fn asked(question: String, new_thread: bool, clarify: Option<Clarify>) -> AsidePrompt {
    match (clarify, new_thread) {
        (Some(Clarify { context }), _) => AsidePrompt::Clarify {
            ask: question.into(),
            context,
        },
        (None, true) => AsidePrompt::NewThread(question.into()),
        (None, false) => AsidePrompt::Question(question.into()),
    }
}

fn validated(ask: &Ask) -> Result<(), AcpError> {
    if ask.question.trim().is_empty() {
        return Err(invalid_params(EMPTY_QUESTION));
    }
    if ask.question.len() > MAX_QUESTION_BYTES {
        return Err(invalid_params(QUESTION_TOO_LARGE));
    }
    match ask.clarify.as_ref().map(|clarify| clarify.context.as_str()) {
        Some(context) if context.trim().is_empty() => Err(invalid_params(CONTEXT_EMPTY)),
        Some(context) if context.len() > MAX_QUESTION_BYTES => {
            Err(invalid_params(CONTEXT_TOO_LARGE))
        }
        _ => Ok(()),
    }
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
            validated(&ask)?;
            let state = self.attached(&ask.session_id, caller.connection)?;
            if ask.clarify.is_some() && !state.asks_natively() {
                return Err(invalid_params(CLARIFY_UNSUPPORTED));
            }
            Ok((state, ask))
        });
        let (state, ask) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => return self.respond(caller, Err(error)),
        };
        let controller = state.outbound.controller(caller.connection);
        let prompt = asked(ask.question, ask.new_thread, ask.clarify);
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
        let run_id = match target.run_id.or(*locked(&state.btw.0)) {
            Some(run_id) => run_id,
            None => return self.respond(caller, ext_response(&Cancelled { cancelled: false })),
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

    use flume::Receiver;
    use test_case::test_case;

    use super::*;
    use crate::outbound::Frame;
    use crate::session::EventPump;
    use crate::test_support::{PROMPT_ID, TestServer, chat_fixture, no_server, settled};

    const SID: &str = "ses_0vkjvr2phecyyz4a0pmkzqbyq8";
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
    const CONTROLLER_ID: &str = "ctl_01j3st3cp3fn78z6gb3gpkwktg";
    const BTW_FRAME: &str = "a side question notification";
    const FORM: &str = "About: 1/1 · Region\nWhich region?\n(single answer)\n- eu\n- us";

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

    fn ask_in(mut test: TestServer, mut params: Value) -> Value {
        params["sessionId"] = json!(test.sid);
        test.server.handle_message(json!({
            "jsonrpc": "2.0", "id": PROMPT_ID, "method": BTW_ASK, "params": params,
        }));
        test.awaited_message()
    }

    fn ask(params: Value) -> Value {
        ask_in(TestServer::with_session(), params)
    }

    #[test_case(json!({"question": "  \n"}), EMPTY_QUESTION ; "empty")]
    #[test_case(json!({"question": "x".repeat(MAX_QUESTION_BYTES + 1)}), QUESTION_TOO_LARGE ; "too_large")]
    #[test_case(json!({"question": QUESTION, "clarify": {"context": "x".repeat(MAX_QUESTION_BYTES + 1)}}), CONTEXT_TOO_LARGE ; "form_too_large")]
    #[test_case(json!({"question": QUESTION, "clarify": {"context": " \n"}}), CONTEXT_EMPTY ; "empty_form")]
    fn a_question_the_server_cannot_put_is_refused(params: Value, reason: &str) {
        assert_eq!(ask(params)["error"]["data"], json!(reason));
    }

    /// Only a session that asks its questions as `_caudra/question` takes a side question about
    /// one of its forms; the other goes on to the owner, which here keeps no side conversation.
    #[test_case(false, CLARIFY_UNSUPPORTED ; "a_session_asking_through_client_forms")]
    #[test_case(true, NO_ASIDES ; "a_session_whose_client_answers_native_questions")]
    fn a_side_question_about_a_form_needs_a_session_that_asks_natively(
        native_questions: bool,
        refusal: &str,
    ) {
        let mut test = TestServer::with_session();
        test.session_mut().native_questions = native_questions;
        let error = &ask_in(
            test,
            json!({"question": QUESTION, "clarify": {"context": FORM}}),
        )["error"];
        assert!(
            [&error["message"], &error["data"]].contains(&&json!(refusal)),
            "{error}"
        );
    }

    /// Only `clarify` makes a question a clarification, whatever else it names; the form it
    /// names keeps it in the clarification's thread even when it asks for a new one.
    #[test_case(json!({}), None ; "question")]
    #[test_case(json!({"newThread": true}), None ; "new_thread")]
    #[test_case(json!({"context": FORM, "kind": "clarify"}), None ; "stray_form_fields")]
    #[test_case(json!({"clarify": {"context": FORM}}), Some(FORM) ; "clarification")]
    #[test_case(json!({"clarify": {"context": FORM}, "newThread": true}), Some(FORM) ; "clarification_over_new_thread")]
    fn an_acp_question_clarifies_only_the_form_it_names(extra: Value, clarifies: Option<&str>) {
        let mut params = json!({"sessionId": SID, "question": QUESTION});
        extend(&mut params, &extra);
        let ask: Ask = serde_json::from_value(params).unwrap();
        let new_thread = ask.new_thread;
        match (asked(ask.question, new_thread, ask.clarify), clarifies) {
            (AsidePrompt::Clarify { ask, context }, Some(form)) => {
                assert_eq!(context, form);
                assert_eq!(ask.question.text, QUESTION);
            }
            (AsidePrompt::NewThread(_), None) => assert!(new_thread),
            (AsidePrompt::Question(_), None) => assert!(!new_thread),
            (_, clarifies) => panic!("the wrong kind of side question for {clarifies:?}"),
        }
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
            clarify: None,
        };
        let clarify = Ask {
            session_id: sid.clone(),
            question: QUESTION.into(),
            task_id: None,
            new_thread: false,
            clarify: Some(Clarify {
                context: FORM.into(),
            }),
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
        chat_fixture("btw-clarify", &serde_json::to_value(clarify).unwrap());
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
