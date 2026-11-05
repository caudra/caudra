use std::path::PathBuf;
use std::sync::Arc;

use agent_client_protocol_schema::v1::{
    AgentResponse, Error as AcpError, ForkSessionRequest, ForkSessionResponse, SessionId,
};
use caudra_agent::session::control::{ForkedSession, SessionCommand};
use caudra_storage::id::CaudraId;
use caudra_storage::media::MediaStore;
use flume::{Sender, WeakSender};
use serde_json::{Value, json};

use crate::errors::{control_error, internal, invalid_params, invalid_request, request_cancelled};
use crate::methods;
use crate::outbound::{Caller, Outbound};
use crate::owner::{AdoptError, AdoptedSession, Adoption, Owner};
use crate::policy::{ConnectionPolicy, NEW_SESSIONS_OFF, capped_mode};
use crate::server::{Incoming, Server, SessionSlot};
use crate::session::SessionState;
use crate::translate::{META_NAMESPACE, prompt_blocks};

const NO_HANDOFF: &str = "the session owner has not enabled fork handoff";
const OWNER_CONTEXT: &str = "an adopted fork keeps its owner's workspace and MCP servers";
const FORKED: &str = "_caudra/session/forked";

pub(crate) struct Forked {
    caller: Caller,
    parent: SessionId,
    outbound: Outbound,
    result: Result<(AdoptedSession, Value), AcpError>,
    adopted: Sender<Adoption>,
}

/// A fork a session's runtime wrote, which the server starts.
pub(crate) struct ForkWritten {
    pub(crate) caller: Caller,
    pub(crate) request: ForkSessionRequest,
    pub(crate) forked: ForkedSession,
}

/// A fork of a session this server runs, which the connection's policy
/// admitted or refused off the loop before the runtime writes anything.
pub(crate) struct ForkAdmitted {
    pub(crate) caller: Caller,
    pub(crate) raw: Value,
    pub(crate) before: Option<CaudraId>,
    pub(crate) admitted: Result<(), AcpError>,
}

/// Asks `policy` whether the connection may make a session in `cwd`, and
/// hands the answer back to the server.
pub(crate) fn admit_live_fork(
    policy: Arc<ConnectionPolicy>,
    cwd: PathBuf,
    caller: Caller,
    raw: Value,
    before: Option<CaudraId>,
    events: WeakSender<Incoming>,
) {
    smol::spawn(async move {
        let admitted = smol::unblock(move || policy.admit_new(&cwd)).await;
        if let Some(events) = events.upgrade() {
            let _ = events.send(Incoming::ForkAdmitted(Box::new(ForkAdmitted {
                caller,
                raw,
                before,
                admitted,
            })));
        }
    })
    .detach();
}

/// Forks a session this server runs through its runtime, which writes the
/// fork from the conversation as it holds it. The server then starts it as
/// any fork.
pub(crate) fn fork_live(
    state: &SessionState,
    caller: Caller,
    request: ForkSessionRequest,
    before: Option<CaudraId>,
    events: WeakSender<Incoming>,
) {
    let forking = state.owner.command(move |reply| SessionCommand::Fork {
        item_id: before,
        reply,
    });
    let outbound = state.outbound.clone();
    state.owner.dispatch(async move {
        let forked = match forking.await {
            Ok(forked) => forked,
            Err(error) => return outbound.reply(caller, Err(control_error(error))),
        };
        let written = ForkWritten {
            caller,
            request,
            forked,
        };
        if let Some(events) = events.upgrade() {
            let _ = events.send(Incoming::ForkWritten(Box::new(written)));
        }
    });
}

impl Server {
    pub(crate) fn fork_adopted(
        &self,
        caller: Caller,
        request: ForkSessionRequest,
        item_id: Option<CaudraId>,
    ) {
        let prepared = (|| {
            let state = self.attached(&request.session_id, caller.connection)?;
            let Owner::Adopted {
                fork: Some(handoff),
                ..
            } = &state.owner
            else {
                return Err(invalid_request(NO_HANDOFF));
            };
            if self
                .connections
                .get(&caller.connection)
                .and_then(|connection| connection.policy.as_ref())
                .is_some_and(|policy| !policy.allow_new_sessions)
            {
                return Err(invalid_request(NEW_SESSIONS_OFF));
            }
            if request.cwd != state.cwd
                || !request.mcp_servers.is_empty()
                || !request.additional_directories.is_empty()
            {
                return Err(invalid_params(OWNER_CONTEXT));
            }
            Ok((state, handoff.clone()))
        })();
        let (state, handoff) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => return self.respond(caller, Err(error)),
        };
        let forking = state
            .owner
            .command(move |reply| SessionCommand::Fork { item_id, reply });
        let outbound = state.outbound.clone();
        let parent = state.id();
        let events = self.events.clone();
        let media = MediaStore::new(state.owner.storage());
        let root = (!state.remote).then(|| state.cwd.clone());
        let parent_mode = state.owner.permissions().mode();
        let policy = self
            .connections
            .get(&caller.connection)
            .and_then(|connection| connection.policy.clone());
        state.owner.dispatch(async move {
            if let Some(policy) = policy.clone()
                && let Err(error) = smol::unblock(move || policy.admit_new(&request.cwd)).await
            {
                return outbound.reply(caller, Err(error));
            }
            let mut receipt = match forking.await {
                Ok(receipt) => receipt,
                Err(error) => return outbound.reply(caller, Err(control_error(error))),
            };
            if let Some(policy) = &policy {
                let mode = receipt
                    .session
                    .meta
                    .permission_mode
                    .take()
                    .unwrap_or(parent_mode);
                receipt.session.meta.permission_mode =
                    Some(capped_mode(mode, &policy.max_permission_mode));
            }
            smol::spawn(async move {
                let expected = receipt.session.id;
                let draft = receipt.draft.as_ref().map(|draft| {
                    prompt_blocks(&draft.text, &draft.images, &[], &media, root.as_deref())
                });
                let offer =
                    json!({"draft": draft, "warning": receipt.warning, "loadRequired": true});
                let (adopted, adoption) = flume::bounded(1);
                let result = handoff(receipt, adoption)
                    .await
                    .map_err(|error| internal(&error))
                    .and_then(|session| {
                        if session.resources.session.id() != expected {
                            return Err(internal(&AdoptError::WrongSession));
                        }
                        if let Some(policy) = &policy {
                            policy.admit_mode(&session.resources.permissions.mode())?;
                        }
                        Ok((session, offer))
                    });
                if let Some(events) = events.upgrade() {
                    let _ = events.send(Incoming::Forked(Box::new(Forked {
                        caller,
                        parent,
                        outbound,
                        result,
                        adopted,
                    })));
                }
            })
            .detach();
        });
    }

    pub(crate) fn settle_fork(&mut self, forked: Forked) {
        let Forked {
            caller,
            parent,
            outbound,
            result,
            adopted,
        } = forked;
        let result = result.and_then(|(session, offer)| {
            if !matches!(self.sessions.get(&parent), Some(SessionSlot::Active(state)) if state.outbound.same_as(&outbound)) {
                return Err(request_cancelled());
            }
            let adoption = self.adopt(session).map_err(|error| internal(&error))?;
            let sid = adoption.session.clone();
            let Some(SessionSlot::Active(state)) = self.sessions.get(&sid) else {
                return Err(request_cancelled());
            };
            let mut meta = methods::session_meta(state, None);
            meta.entry(META_NAMESPACE.to_owned()).or_insert_with(|| json!({}))["fork"] = offer.clone();
            adopted.send(adoption).map_err(|_| internal(&AdoptError::Closed))?;
            outbound.notify_ext(FORKED, json!({"sessionId": parent, "forkSessionId": sid, "fork": offer}));
            Ok(AgentResponse::ForkSessionResponse(ForkSessionResponse::new(sid).meta(meta)))
        });
        self.respond(caller, result);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use test_case::test_case;

    use super::NO_HANDOFF;
    use crate::test_support::{FIXTURE_MESSAGE_ID, PROMPT_ID, TestServer, project_dir};

    #[test_case("session/fork"; "whole_conversation")]
    #[test_case("_caudra/session/fork"; "before_message")]
    fn adopted_fork_without_handoff_never_falls_back_to_storage(method: &str) {
        let mut test = TestServer::with_session();
        let requests = test.adopt_session_control();
        test.server.handle_message(json!({"id": PROMPT_ID, "method": method, "params": {
            "sessionId": test.sid, "cwd": project_dir(), "mcpServers": [], "messageId": FIXTURE_MESSAGE_ID,
        }}));
        assert_eq!(test.next_message()["error"]["message"], NO_HANDOFF);
        assert!(requests.is_empty());
        assert_eq!(test.server.sessions.len(), 1);
    }
}
