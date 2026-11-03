use std::path::PathBuf;
use std::sync::Arc;

use agent_client_protocol_schema::v1::{ContentBlock, Error as AcpError, Meta, SessionId};
use caudra_agent::headless::RewindError;
use caudra_agent::session::control::{
    ControlError, ControlReply, QueuePrompt, QueueRequest, SessionCommand,
};
use caudra_agent::session_fork::BeforePrompt;
use caudra_agent::{AgentInput, PromptAdmission};
use caudra_storage::id::CaudraId;
use caudra_storage::media::MediaStore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::dispatch::ext_response;
use crate::errors::{
    control_error, internal, invalid_params, invalid_request, parse_params, session_ended,
};
use crate::locked;
use crate::outbound::{Caller, Outbound, PendingState};
use crate::server::Server;
use crate::session::{PumpSource, SessionState, Submission, mentions_in};
use crate::translate::{prompt_blocks, prompt_echo, user_blocks};
use crate::turn::{Echo, Prompt, PromptDirective};

/// Takes a running session back to before one of its prompts, as the TUI's
/// rewind does.
pub(crate) const SESSION_REWIND: &str = "_caudra/session/rewind";
/// Tells every connection attached to a session that it was rewound.
pub(crate) const SESSION_REWOUND: &str = "_caudra/session/rewound";
/// `session/fork` that keeps only what came before one prompt.
pub(crate) const SESSION_FORK_BEFORE: &str = "_caudra/session/fork";
pub(crate) const REWIND_BUSY: &str =
    "the session is running a turn or waiting on an answer, so it cannot rewind";
/// Reruns the last prompt, or runs another in its place.
pub(crate) const SESSION_RETRY: &str = "_caudra/session/retry";
pub(crate) const RETRY_BUSY: &str =
    "the session is running a turn or waiting on an answer, so it cannot retry";
pub(crate) const RETRY_COMPACT: &str = "a retry runs a turn, so it cannot compact";

/// The prompt a rewind or a fork goes back to before, named by the
/// `messageId` its updates carry.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BeforeMessage {
    message_id: CaudraId,
}

/// What a rewind names, and what every attached connection hears it did.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct RewindTarget {
    session_id: SessionId,
    message_id: CaudraId,
}

/// What a rewind answers: the prompt it took back, for the client to edit.
#[derive(Serialize)]
struct Rewound {
    prompt: Vec<ContentBlock>,
}

/// A retry: of the session's last prompt, or of `prompt` in its place.
/// `_meta` reads as a `session/prompt`'s does.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct RetryRequest {
    session_id: SessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prompt: Option<Vec<ContentBlock>>,
    #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
    meta: Option<Meta>,
}

impl Server {
    pub(crate) fn fork_before(&mut self, caller: Caller, raw: Value) {
        match parse_params::<BeforeMessage>(&raw) {
            Ok(before) => self.fork_session(caller, raw, Some(before.message_id)),
            Err(error) => self.respond(caller, Err(error)),
        }
    }

    /// Answered once the session's agent rewound between runs. Every
    /// connection attached to the session hears of it first.
    pub(crate) fn rewind(&self, caller: Caller, raw: &Value) {
        let target = match parse_params::<RewindTarget>(raw) {
            Ok(target) => target,
            Err(error) => return self.respond(caller, Err(error)),
        };
        let state = match self.attached(&target.session_id, caller.connection) {
            Ok(state) => state,
            Err(error) => return self.respond(caller, Err(error)),
        };
        if state.busy() {
            return self.respond(caller, Err(invalid_request(REWIND_BUSY)));
        }
        let rewinding = state.owner.rewind(Some(target.message_id));
        let outbound = state.outbound.clone();
        let media = MediaStore::new(state.owner.storage());
        let root = (!state.remote).then(|| state.cwd.clone());
        let rewound = json!(target);
        state.owner.dispatch(async move {
            let result = match rewinding.await {
                Ok(before) => {
                    outbound.notify_ext(SESSION_REWOUND, rewound);
                    let prompt = smol::unblock(move || {
                        let root = root.and_then(|root| root.canonicalize().ok());
                        prompt_blocks(
                            &before.text,
                            &before.images,
                            &before.documents,
                            &media,
                            root.as_deref(),
                        )
                    })
                    .await;
                    ext_response(&Rewound { prompt })
                }
                Err(error) => Err(error),
            };
            outbound.reply(caller, result);
        });
    }

    /// Answered as `session/prompt` is, once the rerun turn ends.
    pub(crate) fn retry(&self, caller: Caller, raw: &Value) {
        let request = match parse_params::<RetryRequest>(raw) {
            Ok(request) => request,
            Err(error) => return self.respond(caller, Err(error)),
        };
        let started = self
            .attached(&request.session_id, caller.connection)
            .and_then(|state| {
                state.retry(
                    caller.clone(),
                    request.prompt.as_deref(),
                    request.meta.as_ref(),
                )
            });
        if let Err(error) = started {
            self.respond(caller, Err(error));
        }
    }
}

impl SessionState {
    /// Takes the conversation back to before the last prompt the user wrote
    /// and runs that prompt again, or `edited` in its place, with no prompt
    /// let in between. `caller` is owed the turn's answer from the start, so
    /// another prompt meanwhile steers, queues or is refused as one sent
    /// during a turn is. Every connection is told the turn started, `caller`
    /// too, since each is shown the rerun prompt.
    fn retry(
        &self,
        caller: Caller,
        edited: Option<&[ContentBlock]>,
        meta: Option<&Meta>,
    ) -> Result<(), AcpError> {
        let directive = PromptDirective::of(meta)?;
        let mut rerun = match edited {
            None => Rerun::Same(Box::new(self.input(
                String::new(),
                Vec::new(),
                directive.message,
            ))),
            Some(blocks) => match self.submission(blocks, directive.message)? {
                Submission::Turn(input) => Rerun::Edited(input),
                Submission::Compact => return Err(invalid_request(RETRY_COMPACT)),
            },
        };
        let mut pending = locked(&self.pending);
        if pending.agent_gone {
            return Err(session_ended());
        }
        if pending.turns.busy() || !pending.asks.is_empty() {
            return Err(invalid_request(RETRY_BUSY));
        }
        self.outbound
            .turn_started(&self.id(), None, &directive.identity.id);
        let controller = pending.turns.controller(caller.connection, &self.outbound);
        pending.turns.wait_for_rewind(Prompt::new(
            rerun.message_id(),
            caller.clone(),
            directive,
            controller,
            Echo::default(),
            false,
        ));
        drop(pending);
        let retry = Retry {
            caller,
            sid: self.id(),
            outbound: self.outbound.clone(),
            pending: Arc::clone(&self.pending),
            source: self.pump_source(),
            media: MediaStore::new(self.owner.storage()),
            cwd: self.cwd.clone(),
            remote: self.remote,
        };
        self.owner
            .dispatch(retry.run(self.owner.rewind(None), rerun));
        Ok(())
    }
}

/// The turn a retry runs once the conversation is back before its prompt.
enum Rerun {
    /// That prompt again, with the session's settings this input carries.
    Same(Box<AgentInput>),
    Edited(Box<AgentInput>),
}

impl Rerun {
    /// The id the rerun prompt is stored under.
    fn message_id(&mut self) -> CaudraId {
        let (Self::Same(input) | Self::Edited(input)) = self;
        *input.message_id.get_or_insert_with(CaudraId::generate)
    }
}

/// What a retry holds while the agent rewinds.
struct Retry {
    caller: Caller,
    sid: SessionId,
    outbound: Outbound,
    pending: PendingState,
    source: PumpSource,
    media: MediaStore,
    cwd: PathBuf,
    remote: bool,
}

impl Retry {
    /// Every connection hears of the rewind before the rerun prompt, which
    /// each is shown, its sender too, since the session wrote it.
    async fn run(
        self,
        rewinding: impl Future<Output = Result<BeforePrompt, AcpError>>,
        rerun: Rerun,
    ) {
        let before = match rewinding.await {
            Ok(before) => before,
            Err(error) => {
                return locked(&self.pending).turns.end_retry(
                    |retry| *retry == self.caller,
                    &self.outbound,
                    &Err(error),
                );
            }
        };
        let rewound = RewindTarget {
            session_id: self.sid.clone(),
            message_id: before.message,
        };
        self.outbound.notify_ext(SESSION_REWOUND, json!(rewound));
        let (media, cwd, remote) = (self.media.clone(), self.cwd.clone(), self.remote);
        let (input, updates) = smol::unblock(move || match rerun {
            Rerun::Edited(input) => {
                let echo = prompt_echo(&input, &media);
                (*input, echo)
            }
            Rerun::Same(template) => {
                let blocks = prompt_blocks(&before.text, &before.images, &[], &media, None);
                let input = AgentInput {
                    mentions: mentions_in(&before.text, &cwd, remote),
                    message: before.text,
                    images: before.images,
                    documents: before.documents,
                    ..*template
                };
                let id = input
                    .message_id
                    .unwrap_or_else(CaudraId::generate)
                    .to_string();
                (input, user_blocks(blocks, &id))
            }
        })
        .await;
        let echo = Echo {
            updates,
            skips: None,
        };
        let Some((group, controller)) = locked(&self.pending).turns.rewound(&self.caller, echo)
        else {
            return;
        };
        let admitting = match &self.source {
            PumpSource::Spawned { queue, .. } => {
                let queued = queue.submit(input, PromptAdmission::Queue, Some(controller));
                let mut pending = locked(&self.pending);
                match queued {
                    Ok(item) => {
                        pending.turns.queued(group, item);
                    }
                    Err(error) => {
                        let error = control_error(error);
                        self.outbound.turn_ended(&Err(error.clone()));
                        pending.turns.refuse(group, error, &self.outbound);
                    }
                }
                return;
            }
            PumpSource::Adopted { control, .. } => {
                let (reply, response) = ControlReply::channel();
                let sent = control.request(
                    SessionCommand::Queue(QueueRequest::Submit {
                        prompt: QueuePrompt::Prepared(Box::new(input)),
                        admission: PromptAdmission::Queue,
                        controller: Some(controller),
                        reply,
                    })
                    .into(),
                );
                async move {
                    sent?;
                    response
                        .recv_async()
                        .await
                        .unwrap_or(Err(ControlError::Closed))
                }
            }
        };
        let outcome = admitting.await.map_err(control_error);
        locked(&self.pending)
            .turns
            .receipt(group, outcome, &self.outbound);
    }
}

pub(crate) fn refusal(error: &RewindError) -> AcpError {
    match error {
        RewindError::UnknownPrompt(_) => invalid_params(error),
        RewindError::NoPrompt | RewindError::PromptsWaiting => invalid_request(&error.to_string()),
        RewindError::Ended => session_ended(),
        RewindError::Unstored | RewindError::History(_) | RewindError::Save(_) => internal(error),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::Arc;

    use agent_client_protocol_schema::v1::{ErrorCode, ForkSessionRequest};
    use caudra_agent::mentions::Mention;
    use caudra_agent::session::control::{
        CancelOutcome, ControlError, QueueAdmission, QueueOutcome, QueuePrompt, QueueReceipt,
        QueueRequest, RestoreOutcome, SessionCommand, SessionRequest,
    };
    use caudra_agent::{
        AgentEvent, DoneReason, Envelope, History, ImageMediaType, ImageSource, QueueItemId,
        StoredSession,
    };
    use caudra_providers::{DocumentSource, Message};
    use caudra_storage::id::SessionRef;
    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;
    use url::Url;

    use super::*;
    use crate::commands::COMPACT_COMMAND;
    use crate::dispatch::SESSION_CANCEL_FENCED;
    use crate::errors::SESSION_ENDED;
    use crate::outbound::{BOUNDARY_METHOD, ConnectionId, TURN_STARTED_METHOD};
    use crate::server::{Hosting, Incoming};
    use crate::test_support::{
        AgentQueue, FIXTURE_MESSAGE_ID, FIXTURE_SESSION_ID, OFFLINE_SPEC, PDF_DATA, PDF_URI,
        PROMPT_ID, TestServer, control_request, no_server, project_dir, state_dir, web_fixture,
    };
    use crate::translate::META_NAMESPACE;

    const SESSION_PROMPT: &str = "session/prompt";
    const PROMPT_TEXT: &str = "rename foo to bar";
    const EDITED_TEXT: &str = "rename foo to baz instead";
    const IMAGE_DATA: &str = "aGVsbG8=";
    const FIXTURE_CWD: &str = "/work/project";
    const LINKED_DIR: &str = "src";
    const LINKED_FILE: &str = "src/lib.rs";
    const RETRY_RUN: u64 = 11;
    const RETRY_REVISION: u64 = 3;
    const CANCEL_ID: i64 = 82;
    const END_TURN: &str = "end_turn";
    const CANCELLED: &str = "cancelled";

    fn before_prompt() -> BeforePrompt {
        BeforePrompt {
            message: CaudraId::generate(),
            first: CaudraId::generate(),
            head: None,
            text: PROMPT_TEXT.into(),
            images: Vec::new(),
            documents: Vec::new(),
        }
    }

    #[test_case(false; "same_prompt")]
    #[test_case(true; "edited_prompt")]
    fn adopted_retry_survives_a_pump_held_back_across_its_rewind_boundary(edited: bool) {
        let mut test = TestServer::with_session();
        let requests = test.adopt_session_control();
        let pump = test.session_mut().event_pump(no_server(), None);
        let message_id = CaudraId::generate();
        let mut params =
            json!({"sessionId": test.sid, "_meta": {"caudra": {"messageId": message_id}}});
        if edited {
            params["prompt"] = json!([{"type": "text", "text": EDITED_TEXT}]);
        }
        test.server.handle_message(request(SESSION_RETRY, params));
        let SessionRequest::Command(SessionCommand::Rewind { message, reply }) =
            control_request(&requests)
        else {
            panic!("expected owner retry rewind");
        };
        assert!(message.is_none());
        let events = test.session().owner.events().clone();
        events.reset(
            Some(test.session().owner.session().id()),
            RETRY_RUN,
            RETRY_REVISION,
        );
        let before = before_prompt();
        let previous_message = before.message;
        reply.send(Ok(RestoreOutcome::Rewound(Box::new(before))));
        assert_started(&test);
        let rewound = test.awaited_message();
        assert_eq!(rewound["method"], SESSION_REWOUND);
        assert_eq!(rewound["params"]["messageId"], json!(previous_message));
        let SessionRequest::Command(SessionCommand::Queue(QueueRequest::Submit {
            prompt: QueuePrompt::Prepared(input),
            controller: Some(controller),
            reply,
            ..
        })) = control_request(&requests)
        else {
            panic!("expected retry in owner queue");
        };
        assert_eq!(input.message_id, Some(message_id));
        assert_eq!(
            input.message,
            if edited { EDITED_TEXT } else { PROMPT_TEXT }
        );
        assert!(!controller.label.is_empty());
        pump.spawn();
        assert_eq!(test.awaited_message()["method"], BOUNDARY_METHOD);
        assert!(test.frames.drain().next().is_none());
        let id = QueueItemId::new();
        events.with_sequence(|sequence| {
            reply.send(Ok(QueueAdmission {
                outcome: QueueOutcome::Queued(QueueReceipt { id, position: 1 }),
                sequence,
            }))
        });
        for event in [
            AgentEvent::QueueItemConsumed {
                id,
                message_id: Some(message_id),
                text: input.message.clone(),
                images: Vec::new(),
            },
            AgentEvent::Done {
                usage: Default::default(),
                num_turns: 1,
                reason: DoneReason::EndTurn,
            },
        ] {
            events
                .publish(Envelope {
                    event,
                    run_id: RETRY_RUN,
                    subagent: None,
                    workflow: None,
                    task: None,
                })
                .unwrap();
        }
        let response = test.awaited_message();
        assert_eq!(response["id"], PROMPT_ID);
        assert_eq!(response["result"]["stopReason"], END_TURN);
    }

    #[test_case(false; "cancel")]
    #[test_case(true; "detach")]
    fn adopted_retry_withdrawn_while_rewinding_never_submits_a_replacement(detach: bool) {
        let mut test = TestServer::with_session();
        test.server.hosting = Hosting::Shared { budget: usize::MAX };
        let requests = test.adopt_session_control();
        test.server
            .handle_message(request(SESSION_RETRY, json!({"sessionId": test.sid})));
        let SessionRequest::Command(SessionCommand::Rewind { reply, .. }) =
            control_request(&requests)
        else {
            panic!("expected owner retry rewind");
        };
        if detach {
            assert!(
                test.server
                    .handle_incoming(Incoming::Disconnected(ConnectionId::TEST))
                    .is_continue()
            );
        } else {
            test.server.handle_message(json!({"id": CANCEL_ID, "method": SESSION_CANCEL_FENCED, "params": {"sessionId": test.sid}}));
            assert_started(&test);
            assert_eq!(test.awaited_message()["result"]["stopReason"], CANCELLED);
        }
        reply.send(Ok(RestoreOutcome::Rewound(Box::new(before_prompt()))));
        if !detach {
            let SessionRequest::Command(SessionCommand::CancelRun { reply, .. }) =
                control_request(&requests)
            else {
                panic!("expected cancellation, not retry admission");
            };
            reply.send(Ok(CancelOutcome::Idle));
        }
        let (done, arrived) = flume::bounded(1);
        test.session().owner.dispatch(async move {
            done.send(()).unwrap();
        });
        arrived
            .recv_timeout(crate::test_support::FRAME_TIMEOUT)
            .unwrap();
        assert!(requests.is_empty());
        assert!(!test.session().busy());
    }

    #[test]
    fn adopted_retry_preserves_the_owner_rewind_refusal_and_releases_the_reservation() {
        let mut test = TestServer::with_session();
        let requests = test.adopt_session_control();
        test.server
            .handle_message(request(SESSION_RETRY, json!({"sessionId": test.sid})));
        control_request(&requests).reject(ControlError::Rewind(RewindError::NoPrompt));
        assert_started(&test);
        let response = test.awaited_message();
        assert_eq!(
            response["error"]["message"],
            RewindError::NoPrompt.to_string()
        );
        assert!(!test.session().busy());
        assert!(requests.is_empty());
    }

    /// Reads the start of the turn a retry's sender is told of.
    fn assert_started(test: &TestServer) {
        assert_eq!(test.awaited_message()["method"], TURN_STARTED_METHOD);
    }

    fn request(method: &str, params: Value) -> Value {
        json!({"jsonrpc": "2.0", "id": PROMPT_ID, "method": method, "params": params})
    }

    fn code(error: ErrorCode) -> Value {
        json!(i32::from(error))
    }

    #[test]
    fn rewind_refusal_is_identical_for_spawned_and_adopted_owners() {
        let mut spawned = TestServer::with_session();
        let mut adopted = TestServer::with_session();
        let requests = adopted.adopt_session_control();
        let message = CaudraId::generate();
        for test in [&mut spawned, &mut adopted] {
            test.server.handle_message(request(
                SESSION_REWIND,
                json!({"sessionId": test.sid, "messageId": message}),
            ));
        }
        let request = control_request(&requests);
        assert!(
            matches!(&request, SessionRequest::Command(SessionCommand::Rewind { message: received, .. }) if *received == Some(message))
        );
        request.reject(ControlError::Rewind(RewindError::Ended));

        let expected = spawned.awaited_message();
        let actual = adopted.awaited_message();
        assert_eq!(actual["error"], expected["error"]);
        assert_eq!(actual["error"]["code"], code(ErrorCode::InternalError));
        assert_eq!(actual["error"]["message"], SESSION_ENDED);
    }

    #[test]
    fn a_rewind_while_the_session_waits_on_its_client_is_refused() {
        let mut test = TestServer::with_ask(crate::test_support::elicitation_ask());
        let target = json!({"sessionId": test.sid, "messageId": CaudraId::generate()});

        test.server.handle_message(request(SESSION_REWIND, target));

        let refused = test.next_message();
        assert_eq!(refused["error"]["code"], code(ErrorCode::InvalidRequest));
        assert_eq!(refused["error"]["message"], REWIND_BUSY);
    }

    #[test]
    fn a_retry_while_the_session_waits_on_its_client_is_refused() {
        let mut test = TestServer::with_ask(crate::test_support::elicitation_ask());

        test.server
            .handle_message(request(SESSION_RETRY, json!({"sessionId": test.sid})));

        let refused = test.next_message();
        assert_eq!(refused["error"]["code"], code(ErrorCode::InvalidRequest));
        assert_eq!(refused["error"]["message"], RETRY_BUSY);
    }

    #[test]
    fn a_retry_in_place_of_a_compaction_is_refused() {
        let mut test = TestServer::with_session();
        let compact = format!("/{COMPACT_COMMAND}");
        let retry = json!({"sessionId": test.sid, "prompt": [{"type": "text", "text": compact}]});

        test.server.handle_message(request(SESSION_RETRY, retry));

        let refused = test.next_message();
        assert_eq!(refused["error"]["message"], RETRY_COMPACT);
        assert!(!test.session().busy());
    }

    /// A retry the agent cannot rewind for is answered why, and the
    /// session is free for the next prompt.
    #[test]
    fn a_retry_the_agent_cannot_rewind_for_answers_why_and_lets_go() {
        let mut test = TestServer::with_session();

        test.server
            .handle_message(request(SESSION_RETRY, json!({"sessionId": test.sid})));
        assert_started(&test);
        let refused = test.awaited_message();

        assert_eq!(refused["id"], PROMPT_ID);
        assert_eq!(refused["error"]["message"], SESSION_ENDED);
        assert!(!test.session().busy());
    }

    /// A prompt's own links come back as links, so a client can send it
    /// again as it was; a mention inside a sentence, or of some lines, stays
    /// text.
    #[test]
    fn a_rewound_prompt_gives_its_linked_files_back_as_links() {
        let project = TempDir::new().unwrap();
        fs::create_dir_all(project.path().join(LINKED_DIR)).unwrap();
        fs::write(project.path().join(LINKED_FILE), "").unwrap();
        let root = project.path().canonicalize().unwrap();
        let lines = Mention::new(LINKED_FILE, Some(1..=2)).raw;
        let rest = format!("{PROMPT_TEXT} @{LINKED_FILE}\n{lines}");
        let text = format!("{PROMPT_TEXT}\n@{LINKED_FILE}\n{rest}");

        let blocks = prompt_blocks(&text, &[], &[], &MediaStore::new(&state_dir()), Some(&root));

        let uri = Url::from_file_path(root.join(LINKED_FILE)).unwrap();
        assert_eq!(
            json!(blocks),
            json!([
                {"type": "text", "text": PROMPT_TEXT},
                {"type": "resource_link", "name": LINKED_FILE, "uri": uri},
                {"type": "text", "text": rest},
            ])
        );
    }

    #[test]
    fn a_fork_before_no_prompt_of_the_conversation_is_refused() {
        let mut test = TestServer::initialized();
        let mut source = StoredSession::new(OFFLINE_SPEC, project_dir());
        source.replace_messages(History::new(vec![Message::user(PROMPT_TEXT.into())]).into_items());
        source.save(&state_dir()).unwrap();
        let fork = json!({
            "sessionId": SessionRef::from(source.id).to_string(),
            "cwd": project_dir(),
            "mcpServers": [],
            "messageId": CaudraId::generate(),
        });

        test.server
            .handle_message(request(SESSION_FORK_BEFORE, fork));
        test.settle_next();

        let refused = test.next_message();
        assert_eq!(refused["error"]["code"], code(ErrorCode::InvalidParams));
        assert!(test.server.sessions.is_empty());
    }

    /// What the web client parses: the rewind it sends, which the session's
    /// connections hear back, the prompt it answers, and the fork it sends.
    #[test]
    fn rewind_and_fork_speak_what_the_web_client_reads() {
        let message_id = FIXTURE_MESSAGE_ID.parse().unwrap();
        let target = RewindTarget {
            session_id: SessionId::from(FIXTURE_SESSION_ID),
            message_id,
        };
        web_fixture("session-rewind", &json!(target));
        let image = ImageSource::new(ImageMediaType::Png, Arc::from(IMAGE_DATA));
        let document = DocumentSource::attached(PDF_URI, PDF_DATA).unwrap();
        let media = MediaStore::new(&state_dir());
        let prompt = prompt_blocks(PROMPT_TEXT, &[image], &[document], &media, None);
        web_fixture("session-rewind-result", &json!(Rewound { prompt }));
        let retry = RetryRequest {
            session_id: SessionId::from(FIXTURE_SESSION_ID),
            prompt: Some(vec![ContentBlock::from(EDITED_TEXT)]),
            meta: Some(Meta::from_iter([(
                META_NAMESPACE.to_owned(),
                json!({"messageId": FIXTURE_MESSAGE_ID}),
            )])),
        };
        web_fixture("session-retry", &json!(retry));
        let fork = json!({
            "sessionId": FIXTURE_SESSION_ID,
            "cwd": FIXTURE_CWD,
            "mcpServers": [],
            "messageId": FIXTURE_MESSAGE_ID,
        });

        web_fixture("session-fork", &fork);

        let wrapped = json!({ "params": fork });
        assert_eq!(
            parse_params::<BeforeMessage>(&wrapped).unwrap().message_id,
            message_id
        );
        assert!(parse_params::<ForkSessionRequest>(&wrapped).is_ok());
    }

    #[test]
    fn a_prompt_is_stored_under_the_message_id_its_client_names() {
        let mut test = TestServer::with_session();
        let inputs = AgentQueue::attach(test.session_mut().headless_mut());
        let message = CaudraId::generate();
        let prompt = json!({
            "sessionId": test.sid,
            "prompt": [{"type": "text", "text": PROMPT_TEXT}],
            "_meta": {"caudra": {"messageId": message}},
        });

        test.server.handle_message(request(SESSION_PROMPT, prompt));

        assert_eq!(inputs.next_prompt().unwrap().message_id, Some(message));
    }
}
