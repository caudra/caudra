use std::path::PathBuf;
use std::sync::Arc;

use agent_client_protocol_schema::v1::{ContentBlock, Error as AcpError, Meta, SessionId};
use caudra_agent::headless::RewindError;
use caudra_agent::session::session_queue::SessionQueue;
use caudra_agent::session_fork::BeforePrompt;
use caudra_agent::{AgentInput, PromptAdmission};
use caudra_storage::id::MessageId;
use caudra_storage::media::MediaStore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tracing::info;

use crate::anchor::{At, fork_anchor};
use crate::dispatch::ext_response;
use crate::errors::{
    control_error, internal, invalid_params, invalid_request, parse_params, session_ended,
};
use crate::locked;
use crate::outbound::{Caller, Outbound, PendingState};
use crate::prompt_queue::{OUTCOME_REFUSED, OUTCOME_SUBMITTED};
use crate::server::Server;
use crate::session::{SessionState, Submission, mentions_in};
use crate::translate::prompt_blocks;
use crate::turn::{Prompt, PromptDirective, fresh_message};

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
const RETRY_CONTINUE: &str = "a retry runs a prompt again, so it cannot continue";

/// Where a fork ends: before the prompt its updates name by `messageId`, or as far as `at`
/// reaches.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ForkPoint {
    message_id: Option<MessageId>,
    at: Option<At>,
}

/// What a rewind names, and what every attached connection hears it did.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct RewindTarget {
    session_id: SessionId,
    message_id: MessageId,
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
        let at = parse_params::<ForkPoint>(&raw)
            .and_then(|point| fork_anchor(point.message_id, point.at).map_err(invalid_params));
        match at {
            Ok(at) => self.fork_session(caller, raw, Some(at)),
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
        let root = state.cwd.clone();
        let rewound = json!(target);
        state.owner.dispatch(async move {
            let result = match rewinding.await {
                Ok(before) => {
                    outbound.notify_ext(SESSION_REWOUND, rewound);
                    let prompt = smol::unblock(move || {
                        let root = root.canonicalize().ok();
                        prompt_blocks(
                            &before.text,
                            &[],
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
            info!(
                source = SESSION_RETRY,
                session_id = %request.session_id,
                connection = ?caller.connection,
                request_id = ?caller.request,
                outcome = OUTCOME_REFUSED,
                error = %error.message,
                "a retry was refused"
            );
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
        let handle = self.owner.handle();
        fresh_message(handle, directive.message, handle.last_prompt())?;
        let mut rerun = match edited {
            None => Rerun::Same(Box::new(self.input(
                String::new(),
                Vec::new(),
                directive.message,
            ))),
            Some(blocks) => match self.submission(blocks, directive.message)? {
                Submission::Turn(input) => Rerun::Edited(input),
                Submission::Compact => return Err(invalid_request(RETRY_COMPACT)),
                Submission::Continue(_) => return Err(invalid_request(RETRY_CONTINUE)),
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
        let message_id = rerun.message_id();
        info!(
            source = SESSION_RETRY,
            session_id = %self.owner.session(),
            %message_id,
            client_message_id = directive.message.is_some(),
            prompt_id = %directive.identity.id,
            connection = ?caller.connection,
            request_id = ?caller.request,
            edited = edited.is_some(),
            outcome = OUTCOME_SUBMITTED,
            "a retry runs the session's last prompt again"
        );
        let controller = pending.turns.controller(caller.connection, &self.outbound);
        pending.turns.wait_for_rewind(Prompt::new(
            message_id,
            caller.clone(),
            directive,
            controller,
            false,
        ));
        drop(pending);
        let retry = Retry {
            caller,
            sid: self.id(),
            outbound: self.outbound.clone(),
            pending: Arc::clone(&self.pending),
            queue: self.owner.handle().queue.clone(),
            cwd: self.cwd.clone(),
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
    fn message_id(&mut self) -> MessageId {
        let (Self::Same(input) | Self::Edited(input)) = self;
        *input.message_id.get_or_insert_with(MessageId::generate)
    }
}

/// What a retry holds while the agent rewinds.
struct Retry {
    caller: Caller,
    sid: SessionId,
    outbound: Outbound,
    pending: PendingState,
    queue: SessionQueue,
    cwd: PathBuf,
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
        let cwd = self.cwd.clone();
        let input = smol::unblock(move || match rerun {
            Rerun::Edited(input) => *input,
            Rerun::Same(template) => AgentInput {
                mentions: mentions_in(&before.text, &cwd),
                message: before.text,
                images: before.images,
                documents: before.documents,
                ..*template
            },
        })
        .await;
        let Some((group, controller)) = locked(&self.pending).turns.rewound(&self.caller) else {
            return;
        };
        let queued = self
            .queue
            .submit(input, PromptAdmission::Queue, Some(controller));
        let mut pending = locked(&self.pending);
        match queued {
            Ok(item) => pending.turns.queued(group, item),
            Err(error) => {
                let error = control_error(error);
                self.outbound.turn_ended(&Err(error.clone()));
                pending.turns.refuse(group, error, &self.outbound);
            }
        }
    }
}

pub(crate) fn refusal(error: &RewindError) -> AcpError {
    match error {
        RewindError::UnknownPrompt(_) | RewindError::UnknownAnchor(_) => invalid_params(error),
        RewindError::NoPrompt | RewindError::PromptsWaiting => invalid_request(&error.to_string()),
        RewindError::Busy => invalid_request(REWIND_BUSY),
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
    use caudra_agent::session::changes::RestoreReport;

    use caudra_agent::{History, HistorySnapshot, ImageMediaType, ImageSource, StoredSession};
    use caudra_providers::{DocumentSource, Message};
    use caudra_storage::id::SessionRef;
    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;
    use url::Url;

    use super::*;
    use crate::commands::{COMPACT_COMMAND, CONTINUE_COMMAND};
    use crate::dispatch::SESSION_CANCEL_FENCED;
    use crate::errors::SESSION_ENDED;
    use crate::outbound::TURN_STARTED_METHOD;
    use caudra_storage::id::ItemId;

    use crate::test_support::{
        AgentQueue, FIXTURE_MESSAGE_ID, FIXTURE_SESSION_ID, OFFLINE_SPEC, PDF_DATA, PDF_URI,
        PROMPT_ID, TestServer, project_dir, settled, state_dir, web_fixture,
    };
    use crate::translate::META_NAMESPACE;
    use crate::turn::{DELIVERY_QUEUE, META_DELIVERY, STORED_MESSAGE};

    const SESSION_PROMPT: &str = "session/prompt";
    const PROMPT_TEXT: &str = "rename foo to bar";
    const EDITED_TEXT: &str = "rename foo to baz instead";
    const IMAGE_DATA: &str = "aGVsbG8=";
    const FIXTURE_CWD: &str = "/work/project";
    const LINKED_DIR: &str = "src";
    const LINKED_FILE: &str = "src/lib.rs";
    const CANCEL_ID: i64 = 82;
    const RETRY_REWIND: &str = "the retry's rewind";
    const CANCELLED: &str = "cancelled";
    const END_TURN: &str = "end_turn";

    fn before_prompt() -> BeforePrompt {
        BeforePrompt {
            message: MessageId::generate(),
            first: ItemId::generate(),
            head: None,
            text: PROMPT_TEXT.into(),
            images: Vec::new(),
            documents: Vec::new(),
        }
    }

    fn no_report() -> RestoreReport {
        RestoreReport {
            notice: None,
            files_moved: false,
            history_head: None,
            pending_revert: None,
            conversation: None,
        }
    }

    #[test]
    fn a_retry_cancelled_while_rewinding_never_submits_a_replacement() {
        let (mut test, rewinds) = TestServer::with_held_rewinds();
        test.server
            .handle_message(request(SESSION_RETRY, json!({"sessionId": test.sid})));
        let (_, reply) = smol::block_on(settled(RETRY_REWIND, rewinds.next()));
        test.server.handle_message(json!({"id": CANCEL_ID, "method": SESSION_CANCEL_FENCED, "params": {"sessionId": test.sid}}));
        assert_started(&test);
        assert_eq!(test.awaited_message()["result"]["stopReason"], CANCELLED);
        assert!(!test.session().busy());

        reply.send(Ok((before_prompt(), no_report()))).unwrap();

        while test.awaited_message()["method"] != SESSION_REWOUND {}
        assert!(!test.session().busy());
        assert!(test.session().owner.handle().queue.sender().is_empty());
    }

    #[test]
    fn a_retry_keeps_the_rewind_refusal_and_lets_go() {
        let (mut test, rewinds) = TestServer::with_held_rewinds();
        test.server
            .handle_message(request(SESSION_RETRY, json!({"sessionId": test.sid})));
        let (message, reply) = smol::block_on(settled(RETRY_REWIND, rewinds.next()));
        assert!(message.is_none());

        reply.send(Err(RewindError::NoPrompt)).unwrap();

        assert_started(&test);
        let response = test.awaited_message();
        assert_eq!(
            response["error"]["message"],
            RewindError::NoPrompt.to_string()
        );
        assert!(!test.session().busy());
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
    fn a_rewind_of_a_session_that_ended_is_refused_as_ended() {
        let mut test = TestServer::with_session();
        test.server.handle_message(request(
            SESSION_REWIND,
            json!({"sessionId": test.sid, "messageId": MessageId::generate()}),
        ));

        let refused = test.awaited_message();
        assert_eq!(refused["error"]["code"], code(ErrorCode::InternalError));
        assert_eq!(refused["error"]["message"], SESSION_ENDED);
    }

    #[test]
    fn a_rewind_while_the_session_waits_on_its_client_is_refused() {
        let mut test = TestServer::with_ask(crate::test_support::elicitation_ask());
        let target = json!({"sessionId": test.sid, "messageId": MessageId::generate()});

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

    #[test_case(COMPACT_COMMAND, RETRY_COMPACT ; "compaction")]
    #[test_case(CONTINUE_COMMAND, RETRY_CONTINUE ; "continuation")]
    fn a_retry_in_place_of_a_session_command_is_refused(command: &str, refusal: &str) {
        let mut test = TestServer::with_session();
        let text = format!("/{command}");
        let retry = json!({"sessionId": test.sid, "prompt": [{"type": "text", "text": text}]});

        test.server.handle_message(request(SESSION_RETRY, retry));

        let refused = test.next_message();
        assert_eq!(refused["error"]["message"], refusal);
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

        let blocks = prompt_blocks(
            &text,
            &[],
            &[],
            &[],
            &MediaStore::new(&state_dir()),
            Some(&root),
        );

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
            "messageId": MessageId::generate(),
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
        let prompt = prompt_blocks(PROMPT_TEXT, &[], &[image], &[document], &media, None);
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
            parse_params::<ForkPoint>(&wrapped).unwrap().message_id,
            Some(message_id)
        );
        assert!(parse_params::<ForkSessionRequest>(&wrapped).is_ok());
    }

    #[test]
    fn a_prompt_is_stored_under_the_message_id_its_client_names() {
        let mut test = TestServer::with_session();
        let inputs = AgentQueue::attach(test.session_mut().headless_mut());
        let message = MessageId::generate();
        let prompt = json!({
            "sessionId": test.sid,
            "prompt": [{"type": "text", "text": PROMPT_TEXT}],
            "_meta": {"caudra": {"messageId": message}},
        });

        test.server.handle_message(request(SESSION_PROMPT, prompt));

        assert_eq!(inputs.next_prompt().unwrap().message_id, Some(message));
    }

    /// Two prompts in the session's conversation, the earlier first.
    fn hold_two_prompts(test: &TestServer) -> [MessageId; 2] {
        let items = History::new(vec![
            Message::user(PROMPT_TEXT.into()),
            Message::user(EDITED_TEXT.into()),
        ])
        .into_items();
        let prompts = [items[0].group_id, items[items.len() - 1].group_id];
        test.session()
            .owner
            .handle()
            .shares()
            .history
            .store(Arc::new(HistorySnapshot::new(items)));
        prompts
    }

    #[test_case(None, PROMPT_TEXT.into() ; "sent_to_start_a_turn")]
    #[test_case(Some(DELIVERY_QUEUE), PROMPT_TEXT.into() ; "sent_to_the_queue")]
    #[test_case(None, format!("/{COMPACT_COMMAND}") ; "a_compaction")]
    fn a_prompt_under_a_stored_message_id_is_acknowledged_without_running(
        delivery: Option<&str>,
        text: String,
    ) {
        let mut test = TestServer::with_session();
        let [earlier, _] = hold_two_prompts(&test);
        let prompt = json!({
            "sessionId": test.sid,
            "prompt": [{"type": "text", "text": text}],
            "_meta": {"caudra": {"messageId": earlier, META_DELIVERY: delivery}},
        });

        test.server.handle_message(request(SESSION_PROMPT, prompt));

        assert_eq!(
            test.next_message()["result"],
            json!({"stopReason": END_TURN})
        );
        assert!(!test.session().busy());
    }

    #[test_case(false, false => true ; "a_retry_under_the_id_of_the_prompt_it_rewinds")]
    #[test_case(false, true => true ; "an_edit_under_the_id_of_the_prompt_it_rewinds")]
    #[test_case(true, false => false ; "a_retry_under_the_id_of_an_earlier_prompt")]
    #[test_case(true, true => false ; "an_edit_under_the_id_of_an_earlier_prompt")]
    fn a_retry_may_reuse_only_the_id_of_the_prompt_it_rewinds(earlier: bool, edited: bool) -> bool {
        let (mut test, rewinds) = TestServer::with_held_rewinds();
        let [first, last] = hold_two_prompts(&test);
        let message = if earlier { first } else { last };
        let mut retry = json!({"sessionId": test.sid, "_meta": {"caudra": {"messageId": message}}});
        if edited {
            retry["prompt"] = json!([{"type": "text", "text": EDITED_TEXT}]);
        }

        test.server.handle_message(request(SESSION_RETRY, retry));

        let answer = test.awaited_message();
        if answer["method"] != TURN_STARTED_METHOD {
            assert_eq!(answer["error"]["code"], code(ErrorCode::InvalidParams));
            assert_eq!(
                answer["error"]["message"],
                format!("{STORED_MESSAGE}: {message}")
            );
            assert!(!test.session().busy());
            return false;
        }
        let (rewound, _reply) = smol::block_on(settled(RETRY_REWIND, rewinds.next()));
        rewound.is_none()
    }
}
