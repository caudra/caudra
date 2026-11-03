//! `_caudra/btw/*`: a side question beside a session's conversation, as the
//! TUI's `/btw` asks it. It reads the conversation as it stands, answers with
//! read-only tools, and never enters the transcript or waits on a turn.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, Weak};

use agent_client_protocol_schema::v1::{AgentResponse, Error as AcpError, SessionId};
use caudra_agent::agent::aside::{
    AsideQuestion, AsideReply, AsideSource, AsideThread, final_answer,
};
use caudra_agent::context::RequestPrefix;
use caudra_agent::permissions::PermissionManager;
use caudra_agent::session::control::{AsideAdmission, AsidePrompt, AsideRequest, SessionCommand};
use caudra_agent::{AgentEvent, CancelToken, CancelTrigger, DoneReason, Envelope, EventSender};
use caudra_providers::Message;
use caudra_storage::id::CaudraId;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use smol::future;

use crate::asks::{
    PermissionAsker, ask_permission, present_permission_update, resolve_presented_permission,
};
use crate::dispatch::ext_response;
use crate::errors::{control_error, internal, invalid_params, invalid_request, parse_params};
use crate::locked;
use crate::outbound::{Caller, Outbound, PendingState};
use crate::owner::Owner;
use crate::server::Server;
use crate::session::SessionState;

pub(crate) const BTW_ASK: &str = "_caudra/btw/ask";
pub(crate) const BTW_CANCEL: &str = "_caudra/btw/cancel";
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
/// The run id a side question's events carry, which nothing else reads.
const ASIDE_RUN_ID: u64 = 0;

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

/// One step of an answer as `_caudra/btw/update` carries it.
#[derive(Debug, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub(crate) enum Delta {
    Text {
        text: String,
    },
    Thinking {
        text: String,
    },
    #[serde(rename_all = "camelCase")]
    Tool {
        tool_call_id: String,
        tool: String,
        status: ToolStatus,
        #[serde(skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
    },
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum ToolStatus {
    Running,
    Completed,
    Failed,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Outcome {
    Answered,
    Cancelled,
    Failed,
}

/// How a side question ended, as `_caudra/btw/ended` carries it.
#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct Ended {
    outcome: Outcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    answer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

impl Ended {
    /// What `reply` says of the run, and what the thread keeps of it.
    pub(crate) fn of(reply: AsideReply) -> (Self, Option<Vec<Message>>) {
        let (messages, done) = reply;
        match done {
            Ok(DoneReason::Cancelled) => (Self::bare(Outcome::Cancelled, None), None),
            Ok(_) => (
                Self {
                    outcome: Outcome::Answered,
                    answer: Some(final_answer(&messages)),
                    error: None,
                },
                Some(messages),
            ),
            Err(error) => (Self::bare(Outcome::Failed, Some(error)), None),
        }
    }

    fn bare(outcome: Outcome, error: Option<String>) -> Self {
        Self {
            outcome,
            answer: None,
            error,
        }
    }
}

/// A session's side conversation: the thread it keeps between questions and
/// the run answering one now. One run at a time, as in the TUI.
#[derive(Clone, Default)]
pub(crate) struct Btw(Arc<Mutex<BtwSlot>>);

#[derive(Default)]
struct BtwSlot {
    thread: Option<AsideThread>,
    run: Option<Running>,
}

/// Dropping it stops the run, so a closed session stops its side question.
struct Running {
    id: String,
    _stop: CancelTrigger,
}

/// What the client is told of `event`, `None` for what it never sees.
pub(crate) fn delta(event: &AgentEvent) -> Option<Delta> {
    Some(match event {
        AgentEvent::TextDelta { text } => Delta::Text { text: text.clone() },
        AgentEvent::ThinkingDelta { text } => Delta::Thinking { text: text.clone() },
        AgentEvent::ToolStart(start) => Delta::Tool {
            tool_call_id: start.id.clone(),
            tool: start.tool.to_string(),
            status: ToolStatus::Running,
            summary: Some(start.summary.clone()).filter(|summary| !summary.is_empty()),
        },
        AgentEvent::ToolDone(done) => Delta::Tool {
            tool_call_id: done.id.clone(),
            tool: done.tool.to_string(),
            status: match done.is_error {
                true => ToolStatus::Failed,
                false => ToolStatus::Completed,
            },
            summary: None,
        },
        _ => return None,
    })
}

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
    if let (Some(params), Ok(Value::Object(body))) =
        (params.as_object_mut(), serde_json::to_value(body))
    {
        params.extend(body);
    }
    params
}

/// Where a run reports: the session's clients, and its permission asks.
struct Relay {
    sid: SessionId,
    aside_id: String,
    outbound: Outbound,
    pending: PendingState,
    source: AsideSource,
    permissions: Arc<PermissionManager>,
    asked: HashSet<String>,
}

impl Relay {
    async fn take(&mut self, envelope: Envelope) {
        if let Some(delta) = delta(&envelope.event) {
            self.outbound
                .notify_ext(BTW_UPDATE, notice(&self.sid, &self.aside_id, &delta));
            return;
        }
        match envelope.event {
            AgentEvent::TurnComplete(turn) => self.source.bill(&turn).await,
            AgentEvent::PermissionRequest(request) => {
                self.asked.insert(request.id.clone());
                let asker = PermissionAsker {
                    outbound: &self.outbound,
                    pending: &self.pending,
                    permissions: &self.permissions,
                };
                ask_permission(&asker, &self.sid, request.id.clone(), *request, None);
            }
            AgentEvent::PermissionRequestUpdated(request) => {
                present_permission_update(&self.outbound, &self.pending, &self.sid, &request, None);
            }
            AgentEvent::PermissionRequestResolved { request_id, .. } => {
                self.asked.remove(&request_id);
                resolve_presented_permission(&self.outbound, &self.pending, &request_id);
            }
            _ => {}
        }
    }

    /// Takes the cards of asks a stopped run left off every client.
    fn withdraw(&mut self) {
        for request_id in self.asked.drain() {
            resolve_presented_permission(&self.outbound, &self.pending, &request_id);
        }
    }
}

impl Server {
    /// Answers at admission. Spawned sessions stream updates; both owners
    /// finish with `_caudra/btw/ended`.
    pub(crate) fn ask_btw(&self, caller: Caller, raw: &Value) {
        let prepared = parse_params::<Ask>(raw).and_then(|ask| {
            validated(&ask.question)?;
            Ok((self.attached(&ask.session_id, caller.connection)?, ask))
        });
        let (state, ask) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => return self.respond(caller, Err(error)),
        };
        if matches!(state.owner, Owner::Adopted { .. }) {
            return ask_owner(state, caller, ask);
        }
        let result = (|| {
            if ask.task_id.is_some() {
                return Err(invalid_request(NO_ASIDES));
            }
            let source = state
                .owner
                .aside()
                .cloned()
                .ok_or_else(|| invalid_request(NO_ASIDES))?;
            let relay = Relay {
                sid: state.id(),
                aside_id: CaudraId::generate().to_string(),
                outbound: state.outbound.clone(),
                pending: Arc::clone(&state.pending),
                source,
                permissions: Arc::clone(state.owner.permissions()),
                asked: HashSet::new(),
            };
            start(&state.btw, relay, ask)
        })();
        self.respond(caller, result);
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
        if matches!(state.owner, Owner::Adopted { .. }) {
            let Some(run_id) = target.run_id else {
                return self.respond(caller, Err(invalid_params(RUN_ID_REQUIRED)));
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
            return;
        }
        let mut slot = locked(&state.btw.0);
        let cancelled = slot.run.take().is_some();
        if let Some(thread) = slot.thread.as_mut().filter(|_| cancelled) {
            thread.settle(None);
        }
        drop(slot);
        self.respond(caller, ext_response(&Cancelled { cancelled }));
    }
}

fn ask_owner(state: &SessionState, caller: Caller, ask: Ask) {
    if ask.new_thread {
        return state
            .outbound
            .reply(caller, Err(invalid_params(RETAINED_THREAD)));
    }
    let controller = match &state.owner {
        Owner::Adopted { turns, .. } => Some(locked(turns).controller(caller.connection)),
        Owner::Spawned { .. } => None,
    };
    let starting = state.owner.command(|reply| {
        SessionCommand::Aside(AsideRequest::Start {
            task_id: ask.task_id,
            prompt: AsidePrompt::Question(ask.question),
            controller,
            reply,
        })
    });
    let outbound = state.outbound.clone();
    let sid = state.id();
    state.owner.dispatch(async move {
        let (run_id, completion) = match starting.await {
            Ok(AsideAdmission::Started { run_id, completion }) => (run_id, completion),
            Ok(AsideAdmission::Refused) => {
                return outbound.reply(caller, Err(invalid_request(NO_ASIDES)));
            }
            Err(error) => return outbound.reply(caller, Err(control_error(error))),
        };
        outbound.reply(
            caller,
            ext_response(&json!({"asideId": run_id.to_string(), "runId": run_id})),
        );
        smol::spawn(async move {
            let ended = match completion.recv_async().await {
                Ok(reply) => Ended::of(reply).0,
                Err(_) => Ended::bare(Outcome::Cancelled, None),
            };
            outbound.notify_ext(BTW_ENDED, notice(&sid, &run_id.to_string(), &ended));
        })
        .detach();
    });
}

/// Puts `ask` to the session's thread, caught up with the conversation or
/// begun anew, and starts the run that answers it.
fn start(btw: &Btw, relay: Relay, ask: Ask) -> Result<AgentResponse, AcpError> {
    let mut slot = locked(&btw.0);
    if slot.run.is_some() {
        return Err(invalid_request(STILL_ANSWERING));
    }
    let prefix = relay
        .source
        .prefix()
        .ok_or_else(|| invalid_request(SEND_A_PROMPT_FIRST))?;
    let current = slot
        .thread
        .as_ref()
        .is_some_and(|thread| !ask.new_thread && thread.mark() == relay.source.mark());
    if !current {
        let (messages, mark) = relay
            .source
            .conversation()
            .map_err(|error| internal(&error))?;
        match slot.thread.as_mut().filter(|_| !ask.new_thread) {
            Some(thread) => thread.rebase(prefix, messages, mark),
            None => slot.thread = Some(AsideThread::new(prefix, messages, mark)),
        }
    }
    let Some(thread) = slot.thread.as_mut() else {
        return Err(internal(NO_ASIDES));
    };
    thread.ask(AsideQuestion::text(ask.question));
    let (stop, cancel) = CancelToken::new();
    let asked = thread.asked();
    let prefix = Arc::clone(thread.prefix());
    let messages = thread.messages().to_vec();
    let aside_id = relay.aside_id.clone();
    slot.run = Some(Running {
        id: aside_id.clone(),
        _stop: stop,
    });
    let weak = Arc::downgrade(&btw.0);
    smol::spawn(answer(relay, weak, prefix, messages, cancel, asked)).detach();
    ext_response(&Asked { aside_id })
}

async fn answer(
    mut relay: Relay,
    btw: Weak<Mutex<BtwSlot>>,
    prefix: Arc<RequestPrefix>,
    messages: Vec<Message>,
    cancel: CancelToken,
    question: AsideQuestion,
) {
    let (events_tx, events) = flume::unbounded();
    let source = relay.source.clone();
    let run = source.ask(
        &prefix,
        messages,
        EventSender::new(events_tx, ASIDE_RUN_ID),
        cancel,
        question,
    );
    let reply = future::or(run, async {
        while let Ok(envelope) = events.recv_async().await {
            relay.take(envelope).await;
        }
        future::pending().await
    })
    .await;
    while let Ok(envelope) = events.try_recv() {
        relay.take(envelope).await;
    }
    relay.withdraw();
    let (ended, answered) = Ended::of(reply);
    if let Some(btw) = btw.upgrade() {
        let mut slot = locked(&btw);
        if slot
            .run
            .as_ref()
            .is_some_and(|run| run.id == relay.aside_id)
        {
            slot.run = None;
            if let Some(thread) = slot.thread.as_mut() {
                thread.settle(answered);
            }
        }
    }
    relay
        .outbound
        .notify_ext(BTW_ENDED, notice(&relay.sid, &relay.aside_id, &ended));
}

#[cfg(test)]
mod tests {
    use caudra_agent::ToolStartEvent;
    use caudra_agent::session::control::SessionRequest;
    use caudra_agent::tools::ToolEffect;
    use caudra_providers::{ContentBlock, Role};
    use test_case::test_case;

    use super::*;
    use crate::test_support::{PROMPT_ID, TestServer, chat_fixture, control_request};

    const SID: &str = "4Qm8Mfo2VLLqDxkCzGtGv3";
    const ASIDE_ID: &str = "CUhBfhm2csHNXtpwnyEjF";
    const QUESTION: &str = "what does the retry loop back off to?";
    const ANSWER: &str = "Thirty seconds, doubling from one.";
    const TOOL_CALL_ID: &str = "toolu_01";
    const TOOL: &str = "file_read";
    const SUMMARY: &str = "src/retry.rs";
    const PROVIDER_DOWN: &str = "the provider is unavailable";
    const TASK_ID: &str = "native-task";
    const RUN_ID: u64 = 17;

    #[test]
    fn an_adopted_task_aside_preserves_its_target_and_final_answer() {
        let mut test = TestServer::with_session();
        let requests = test.adopt_session_control();
        test.server
            .handle_message(json!({"id": PROMPT_ID, "method": BTW_ASK, "params": {
                "sessionId": test.sid, "taskId": TASK_ID, "question": QUESTION,
            }}));
        let SessionRequest::Command(SessionCommand::Aside(AsideRequest::Start {
            task_id,
            prompt,
            reply,
            ..
        })) = control_request(&requests)
        else {
            panic!("expected native aside request")
        };
        assert_eq!(task_id.as_deref(), Some(TASK_ID));
        assert!(matches!(prompt, AsidePrompt::Question(question) if question == QUESTION));
        let (finished, completion) = flume::bounded(1);
        reply.send(Ok(AsideAdmission::Started {
            run_id: RUN_ID,
            completion,
        }));
        assert_eq!(
            test.awaited_message()["result"],
            json!({"asideId": RUN_ID.to_string(), "runId": RUN_ID})
        );
        finished.send(answered()).unwrap();
        let ended = test.awaited_message();
        assert_eq!(ended["method"], BTW_ENDED);
        assert_eq!(ended["params"]["answer"], ANSWER);
        assert_eq!(ended["params"]["asideId"], RUN_ID.to_string());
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

    fn tool_start(summary: &str) -> AgentEvent {
        AgentEvent::ToolStart(Box::new(ToolStartEvent {
            id: TOOL_CALL_ID.into(),
            tool: Arc::from(TOOL),
            effect: ToolEffect::Unknown,
            summary: summary.into(),
            render_header: None,
            annotation: None,
            input: None,
            raw_input: None,
            output: None,
        }))
    }

    fn running(summary: Option<&str>) -> Delta {
        Delta::Tool {
            tool_call_id: TOOL_CALL_ID.into(),
            tool: TOOL.into(),
            status: ToolStatus::Running,
            summary: summary.map(Into::into),
        }
    }

    fn answered() -> AsideReply {
        let answer = Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text {
                text: ANSWER.into(),
            }],
            ..Default::default()
        };
        (vec![answer], Ok(DoneReason::EndTurn))
    }

    #[test_case(AgentEvent::TextDelta { text: ANSWER.into() }, Some(Delta::Text { text: ANSWER.into() }) ; "text")]
    #[test_case(AgentEvent::ThinkingDelta { text: ANSWER.into() }, Some(Delta::Thinking { text: ANSWER.into() }) ; "thinking")]
    #[test_case(tool_start(SUMMARY), Some(running(Some(SUMMARY))) ; "tool_start")]
    #[test_case(tool_start(""), Some(running(None)) ; "tool_start_without_summary")]
    #[test_case(AgentEvent::Compacting, None ; "hidden")]
    fn an_event_reaches_the_client_as_its_delta(event: AgentEvent, expected: Option<Delta>) {
        assert_eq!(delta(&event), expected);
    }

    #[test]
    fn an_answered_run_hands_its_history_to_the_thread() {
        let (ended, kept) = Ended::of(answered());
        assert_eq!(ended.outcome, Outcome::Answered);
        assert_eq!(ended.answer.as_deref(), Some(ANSWER));
        assert!(kept.is_some());
    }

    #[test_case(Ok(DoneReason::Cancelled), Outcome::Cancelled, None ; "cancelled")]
    #[test_case(Err(PROVIDER_DOWN.into()), Outcome::Failed, Some(PROVIDER_DOWN) ; "failed")]
    fn an_unanswered_run_leaves_the_thread_as_it_was(
        done: Result<DoneReason, String>,
        outcome: Outcome,
        error: Option<&str>,
    ) {
        let (ended, kept) = Ended::of((answered().0, done));
        assert_eq!(ended.outcome, outcome);
        assert_eq!(ended.error.as_deref(), error);
        assert_eq!(ended.answer, None);
        assert!(kept.is_none());
    }

    fn ask(params: Value) -> Value {
        let mut test = TestServer::with_session();
        let mut params = params;
        params["sessionId"] = json!(test.sid);
        test.server.handle_message(json!({
            "jsonrpc": "2.0", "id": PROMPT_ID, "method": BTW_ASK, "params": params,
        }));
        test.next_message()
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
            Delta::Thinking {
                text: "Looking for the loop".into(),
            },
            running(Some(SUMMARY)),
            Delta::Tool {
                tool_call_id: TOOL_CALL_ID.into(),
                tool: TOOL.into(),
                status: ToolStatus::Completed,
                summary: None,
            },
            Delta::Text {
                text: ANSWER.into(),
            },
        ]
        .map(|delta| notice(&sid, ASIDE_ID, &delta));
        let endings = [
            Ended::of(answered()).0,
            Ended::of((Vec::new(), Ok(DoneReason::Cancelled))).0,
            Ended::of((Vec::new(), Err(PROVIDER_DOWN.into()))).0,
        ]
        .map(|ended| notice(&sid, ASIDE_ID, &ended));

        chat_fixture("btw-ask", &serde_json::to_value(ask).unwrap());
        chat_fixture(
            "btw-asked",
            &serde_json::to_value(Asked {
                aside_id: ASIDE_ID.into(),
            })
            .unwrap(),
        );
        chat_fixture("btw-update", &json!(updates));
        chat_fixture("btw-ended", &json!(endings));
    }
}
