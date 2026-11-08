use agent_client_protocol_schema::v1::{Error as AcpError, SessionId};
use caudra_agent::headless::TitleError;
use caudra_storage::sessions::normalize_title;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::dispatch::ext_response;
use crate::errors::{internal, invalid_params, parse_params, session_ended};
use crate::outbound::Caller;
use crate::server::Server;
use crate::translate;

/// Names a running session, as the TUI's rename does. A closed one is renamed
/// over REST.
pub(crate) const SESSION_RENAME: &str = "_caudra/session/rename";
/// Tells every connection attached to a session its new name.
pub(crate) const SESSION_RENAMED: &str = "_caudra/session/renamed";
pub(crate) const BLANK_TITLE: &str = "title must have a word in it";

/// A rename as sent, and as every attached connection hears it, its title
/// as the session stores it.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Rename {
    session_id: SessionId,
    title: String,
}

/// What a rename answers: the title as the session stores it.
#[derive(Serialize)]
struct Renamed<'a> {
    title: &'a str,
}

impl Server {
    /// Answered once the session saved its new title. Every connection
    /// attached to it hears of it first, as `_caudra/session/renamed` and as
    /// a `session_info_update`.
    pub(crate) fn rename(&self, caller: Caller, raw: &Value) {
        let mut rename = match parse_params::<Rename>(raw) {
            Ok(rename) => rename,
            Err(error) => return self.respond(caller, Err(error)),
        };
        rename.title = normalize_title(&rename.title);
        if rename.title.is_empty() {
            return self.respond(caller, Err(invalid_params(BLANK_TITLE)));
        }
        let state = match self.attached(&rename.session_id, caller.connection) {
            Ok(state) => state,
            Err(error) => return self.respond(caller, Err(error)),
        };
        let naming = state.owner.set_title(rename.title.clone());
        let outbound = state.outbound.clone();
        state.owner.dispatch(async move {
            let result = match naming.await {
                Ok(()) => {
                    outbound.notify_ext(SESSION_RENAMED, json!(rename));
                    let info = translate::session_info(rename.title.clone(), None);
                    outbound.session_info(&rename.session_id, info, None);
                    ext_response(&Renamed {
                        title: &rename.title,
                    })
                }
                Err(error) => Err(error),
            };
            outbound.reply(caller, result);
        });
    }
}

pub(crate) fn refusal(error: &TitleError) -> AcpError {
    match error {
        TitleError::Ended => session_ended(),
        TitleError::TooLong => invalid_params(error),
        TitleError::Unstored | TitleError::Save(_) => internal(error),
    }
}

#[cfg(test)]
mod tests {
    use agent_client_protocol_schema::v1::ErrorCode;
    use caudra_agent::session::control::{ControlError, SessionCommand, SessionRequest};
    use caudra_storage::sessions::MAX_TITLE_BYTES;
    use test_case::test_case;

    use super::*;
    use crate::errors::SESSION_ENDED;
    use crate::test_support::{
        FIXTURE_SESSION_ID, PROMPT_ID, TestServer, control_request, web_fixture,
    };

    const TITLE: &str = "Renaming foo across the tree";
    const BLANK: &str = " \n\t ";

    fn rename(sid: &SessionId, title: &str) -> Value {
        json!({
            "jsonrpc": "2.0",
            "id": PROMPT_ID,
            "method": SESSION_RENAME,
            "params": {"sessionId": sid, "title": title},
        })
    }

    /// A title too long to store is refused before the session takes it, so
    /// its later saves still fit.
    #[test_case(BLANK.to_owned(), BLANK_TITLE.to_owned() ; "blank")]
    #[test_case("t".repeat(MAX_TITLE_BYTES + 1), TitleError::TooLong.to_string() ; "too_long")]
    fn an_unstorable_title_is_refused(title: String, reason: String) {
        let mut test = TestServer::with_session();
        let sid = test.sid.clone();

        test.server.handle_message(rename(&sid, &title));

        let refused = test.awaited_message();
        assert_eq!(
            refused["error"]["code"],
            json!(i32::from(ErrorCode::InvalidParams))
        );
        assert_eq!(refused["error"]["data"], reason);
    }

    /// A session whose agent stopped has nothing to save its name, so the
    /// rename is refused.
    #[test]
    fn a_rename_the_agent_cannot_store_is_refused() {
        let mut test = TestServer::with_session();
        let sid = test.sid.clone();

        test.server.handle_message(rename(&sid, TITLE));

        let refused = test.awaited_message();
        assert_eq!(refused["id"], PROMPT_ID);
        assert_eq!(refused["error"]["message"], SESSION_ENDED);
    }

    #[test]
    fn title_refusal_is_identical_for_spawned_and_adopted_owners() {
        let mut spawned = TestServer::with_session();
        let mut adopted = TestServer::with_session();
        let requests = adopted.adopt_session_control();
        let title = TITLE.repeat(MAX_TITLE_BYTES + 1);
        spawned.server.handle_message(rename(&spawned.sid, &title));
        adopted.server.handle_message(rename(&adopted.sid, &title));
        let request = control_request(&requests);
        assert!(
            matches!(&request, SessionRequest::Command(SessionCommand::SetTitle { title: received, .. }) if received == &title)
        );
        request.reject(ControlError::Title(TitleError::TooLong));

        let expected = spawned.awaited_message();
        let actual = adopted.awaited_message();
        assert_eq!(actual["error"], expected["error"]);
        assert_eq!(actual["error"]["code"], i32::from(ErrorCode::InvalidParams));
        assert_eq!(actual["error"]["data"], TitleError::TooLong.to_string());
    }

    /// What the web client parses: the rename it sends, which the session's
    /// connections hear back, and the title it answers.
    #[test]
    fn rename_speaks_what_the_web_client_reads() {
        let rename = Rename {
            session_id: SessionId::from(FIXTURE_SESSION_ID),
            title: TITLE.to_owned(),
        };
        web_fixture("session-rename", &json!(rename));
        web_fixture("session-rename-result", &json!(Renamed { title: TITLE }));
    }
}
