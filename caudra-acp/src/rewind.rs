use agent_client_protocol_schema::v1::{ContentBlock, Error as AcpError, SessionId};
use caudra_agent::headless::RewindError;
use caudra_storage::id::CaudraId;
use caudra_storage::media::MediaStore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::dispatch::ext_response;
use crate::errors::{internal, invalid_params, invalid_request, parse_params, session_ended};
use crate::outbound::Caller;
use crate::server::Server;
use crate::translate::prompt_blocks;

/// Takes a running session back to before one of its prompts, as the TUI's
/// rewind does.
pub(crate) const SESSION_REWIND: &str = "_caudra/session/rewind";
/// Tells every connection attached to a session that it was rewound.
pub(crate) const SESSION_REWOUND: &str = "_caudra/session/rewound";
/// `session/fork` that keeps only what came before one prompt.
pub(crate) const SESSION_FORK_BEFORE: &str = "_caudra/session/fork";
pub(crate) const REWIND_BUSY: &str =
    "the session is running a turn or waiting on an answer, so it cannot rewind";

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
        let rewinding = state.handle.rewind(target.message_id);
        let outbound = state.outbound.clone();
        let media = MediaStore::new(&state.handle.state_dir);
        let rewound = json!(target);
        smol::spawn(async move {
            let result = match rewinding.await {
                Ok(before) => {
                    outbound.notify_ext(SESSION_REWOUND, rewound);
                    let prompt =
                        smol::unblock(move || prompt_blocks(&before.text, &before.images, &media))
                            .await;
                    ext_response(&Rewound { prompt })
                }
                Err(error) => Err(refusal(&error)),
            };
            outbound.reply(caller, result);
        })
        .detach();
    }
}

fn refusal(error: &RewindError) -> AcpError {
    match error {
        RewindError::UnknownPrompt(_) => invalid_params(error),
        RewindError::PromptsWaiting => invalid_request(&error.to_string()),
        RewindError::Ended => session_ended(),
        RewindError::Unstored | RewindError::History(_) | RewindError::Save(_) => internal(error),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use agent_client_protocol_schema::v1::{ErrorCode, ForkSessionRequest};
    use caudra_agent::{History, ImageMediaType, ImageSource, StoredSession};
    use caudra_providers::Message;
    use caudra_storage::id::SessionRef;
    use serde_json::json;

    use super::*;
    use crate::outbound::AskKind;
    use crate::test_support::{
        FIXTURE_MESSAGE_ID, FIXTURE_SESSION_ID, OFFLINE_SPEC, PROMPT_ID, TestServer, project_dir,
        state_dir, web_fixture,
    };

    const SESSION_PROMPT: &str = "session/prompt";
    const PROMPT_TEXT: &str = "rename foo to bar";
    const IMAGE_DATA: &str = "aGVsbG8=";
    const FIXTURE_CWD: &str = "/work/project";

    fn request(method: &str, params: Value) -> Value {
        json!({"jsonrpc": "2.0", "id": PROMPT_ID, "method": method, "params": params})
    }

    fn code(error: ErrorCode) -> Value {
        json!(i32::from(error))
    }

    #[test]
    fn a_rewind_while_the_session_waits_on_its_client_is_refused() {
        let mut test = TestServer::with_ask(AskKind::Elicitation);
        let target = json!({"sessionId": test.sid, "messageId": CaudraId::generate()});

        test.server.handle_message(request(SESSION_REWIND, target));

        let refused = test.next_message();
        assert_eq!(refused["error"]["code"], code(ErrorCode::InvalidRequest));
        assert_eq!(refused["error"]["message"], REWIND_BUSY);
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
        let media = MediaStore::new(&state_dir());
        let prompt = prompt_blocks(PROMPT_TEXT, &[image], &media);
        web_fixture("session-rewind-result", &json!(Rewound { prompt }));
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
        let (input_tx, inputs) = flume::unbounded();
        test.session_mut().handle.input_tx = input_tx;
        let message = CaudraId::generate();
        let prompt = json!({
            "sessionId": test.sid,
            "prompt": [{"type": "text", "text": PROMPT_TEXT}],
            "_meta": {"caudra": {"messageId": message}},
        });

        test.server.handle_message(request(SESSION_PROMPT, prompt));

        assert_eq!(inputs.try_recv().unwrap().message_id, Some(message));
    }
}
