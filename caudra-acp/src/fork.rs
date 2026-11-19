use std::sync::Arc;

use agent_client_protocol_schema::v1::{
    AgentResponse, Error as AcpError, ForkSessionRequest, ForkSessionResponse, SessionId,
};
use caudra_agent::session::anchor::HistoryAnchor;
use caudra_agent::session::control::{ForkInto, ForkedSession, SessionCommand};
use caudra_providers::provider::BoxFuture;
use caudra_storage::media::MediaStore;
use flume::Sender;
use serde_json::{Value, json};

use crate::asks::ClientProfile;
use crate::errors::{control_error, invalid_params, invalid_request, unknown_session};
use crate::methods;
use crate::outbound::{Caller, Outbound};
use crate::policy::{ConnectionPolicy, NEW_SESSIONS_OFF, capped_mode};
use crate::server::{Incoming, Server, SessionSlot};
use crate::session::SessionState;
use crate::translate::{META_NAMESPACE, prompt_blocks};

pub(crate) const NO_HANDOFF: &str = "the session owner has not enabled fork handoff";
const OWNER_CONTEXT: &str = "an adopted fork keeps its owner's workspace and MCP servers";
const FORKED: &str = "_caudra/session/forked";

/// How a fork its owner opened went: what the owner opened, and the offer the fork's caller and
/// the parent's clients hear.
pub(crate) type OwnerFork<T> = Result<(T, Value), AcpError>;

/// A fork a start asks the running source's runtime to write into the
/// session it starts, answered on `reply`.
pub(crate) struct WriteFork {
    pub(crate) source: SessionId,
    pub(crate) at: Option<HistoryAnchor>,
    pub(crate) into: ForkInto,
    pub(crate) reply: Sender<Result<(), AcpError>>,
}

impl Server {
    /// Has the running source write the fork a start asked for, as the
    /// source holds its conversation, or says it no longer runs.
    pub(crate) fn write_fork(&self, write: WriteFork) {
        let WriteFork {
            source,
            at,
            into,
            reply,
        } = write;
        let Some(SessionSlot::Active(state)) = self.sessions.get(&source) else {
            let _ = reply.send(Err(unknown_session(&source)));
            return;
        };
        let forking = state.owner.command(move |reply| SessionCommand::Fork {
            at,
            into: Some(Box::new(into)),
            reply,
        });
        state.owner.dispatch(async move {
            let _ = reply.send(forking.await.map(drop).map_err(control_error));
        });
    }

    /// Refuses a fork its owner would open where the caller may not start sessions, or in
    /// another directory or with servers or directories of its own, which the owner's fork keeps.
    pub(crate) fn admit_owner_fork(
        &self,
        caller: &Caller,
        request: &ForkSessionRequest,
        state: &SessionState,
    ) -> Result<(), AcpError> {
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
        Ok(())
    }

    /// Has `state`, the attached source of `request`, fork capped to the caller's policy, and its owner
    /// `open` the fork, telling the loop how it went through what `settled` makes of it.
    pub(crate) fn fork_to_owner<T: Send + 'static>(
        &self,
        state: &SessionState,
        caller: Caller,
        request: ForkSessionRequest,
        at: Option<HistoryAnchor>,
        open: impl FnOnce(
            ForkedSession,
            Option<Arc<ConnectionPolicy>>,
        ) -> BoxFuture<'static, Result<T, AcpError>>
        + Send
        + 'static,
        settled: impl FnOnce(Caller, SessionId, Outbound, OwnerFork<T>) -> Incoming + Send + 'static,
    ) {
        let forking = state.owner.command(move |reply| SessionCommand::Fork {
            at,
            into: None,
            reply,
        });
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
                let draft = receipt.draft.as_ref().map(|draft| {
                    prompt_blocks(
                        &draft.text,
                        &[],
                        &draft.images,
                        &[],
                        &media,
                        root.as_deref(),
                    )
                });
                let offer =
                    json!({"draft": draft, "warning": receipt.warning, "loadRequired": true});
                let result = open(receipt, policy).await.map(|opened| (opened, offer));
                if let Some(events) = events.upgrade() {
                    let _ = events.send(settled(caller, parent, outbound, result));
                }
            })
            .detach();
        });
    }

    /// Whether `parent` still runs as the session a fork was asked of, whose clients hear of it.
    pub(crate) fn forks_from(&self, parent: &SessionId, outbound: &Outbound) -> bool {
        matches!(self.sessions.get(parent), Some(SessionSlot::Active(state)) if state.outbound.same_as(outbound))
    }
}

/// Answers a fork with the session `state` its owner opened, offering what the caller needs to
/// carry on there, and tells the parent's clients of it.
pub(crate) fn fork_response(
    state: &SessionState,
    parent: &SessionId,
    outbound: &Outbound,
    offer: Value,
    client: &ClientProfile,
) -> AgentResponse {
    let sid = state.id();
    let mut meta = methods::session_meta(state, None, client);
    meta.entry(META_NAMESPACE.to_owned())
        .or_insert_with(|| json!({}))["fork"] = offer.clone();
    outbound.notify_ext(
        FORKED,
        json!({"sessionId": parent, "forkSessionId": sid, "fork": offer}),
    );
    AgentResponse::ForkSessionResponse(ForkSessionResponse::new(sid).meta(meta))
}
