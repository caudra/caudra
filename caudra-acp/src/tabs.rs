use std::path::Path;
use std::sync::{Arc, Weak};

use agent_client_protocol_schema::v1::{
    AgentResponse, Error as AcpError, ForkSessionRequest, NewSessionRequest, SessionId,
};
use caudra_agent::AgentMode;
use caudra_agent::session::anchor::HistoryAnchor;
use caudra_agent::session::control::ForkedSession;
use caudra_providers::provider::BoxFuture;
use caudra_storage::id::{SessionId as CaudraSessionId, SessionRef};
use caudra_storage::sessions::SessionLease;
use flume::WeakSender;
#[cfg(debug_assertions)]
use flume::{Receiver, Sender};
use serde_json::{Value, json};

use crate::claims::ClaimedRoots;
use crate::errors::{internal, invalid_request, request_cancelled};
use crate::fork::{NO_HANDOFF, OwnerFork, fork_response};
use crate::lifecycle::{LeaseRelease, StartContext};
use crate::methods;
use crate::native::HostIntents;
use crate::outbound::{Caller, ConnectionId, Outbound};
use crate::ownership::{NewSession, NewSessionError, OwnerModel, SessionOwnership, admit_new};
use crate::policy::NEW_SESSIONS_OFF;
use crate::server::{Incoming, Server, SessionSlot};
use crate::session::SessionState;

const WITHDRAWN: &str = "withdrawn";
pub(crate) const TAB_SESSION: &str = "a tab runs this session; close the tab to delete it";
const WRONG_SESSION: &str = "the session's event hub names a different session";

pub type TabFuture = BoxFuture<'static, Result<CaudraSessionId, NewSessionError>>;

/// What a host serving tabs asks of the front end whose tabs they are: the model a new session
/// opens on, and a tab for each session a client creates or forks. The front end opens the tab
/// as it opens any, and answers with the session the tab runs once the tab published it.
#[derive(Clone)]
pub struct TabChannel {
    pub model: OwnerModel,
    pub open: Arc<dyn Fn(TabOpen) -> TabFuture + Send + Sync>,
}

/// A tab a client asked the front end to open.
pub enum TabOpen {
    New(Box<NewSession>),
    Fork(Box<ForkedSession>),
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PublishError {
    #[error("the ACP host has stopped")]
    Closed,
    #[error("the ACP host runs no tab with this session")]
    NotHosted,
    #[error("the tab's session is published already")]
    AlreadyPublished,
}

/// Shows a tab's session to the host's clients until it is dropped. Dropping it tells every
/// attached client the session closed, and they hear nothing published after the drop. The
/// session runs on.
pub struct Publication {
    session: SessionId,
    outbound: Outbound,
    events: WeakSender<Incoming>,
    /// The tab's mode the host last heard.
    mode: AgentMode,
}

impl Publication {
    /// Runs the clients' next prompts in `mode`, the tab's own since it switched.
    pub fn follow_mode(&mut self, mode: AgentMode) {
        if mode == self.mode {
            return;
        }
        self.mode = mode.clone();
        if let Some(events) = self.events.upgrade() {
            let _ = events.send(Incoming::TabMode {
                session: self.session.clone(),
                outbound: self.outbound.clone(),
                mode,
            });
        }
    }

    /// Withdraws the session for a removal of `worktree`, which each attached client hears as
    /// the reason the session closed.
    pub fn vacate(self, worktree: &Path) {
        self.outbound.close(json!({
            "sessionId": self.session,
            "worktree": worktree.to_string_lossy(),
        }));
    }
}

impl Drop for Publication {
    fn drop(&mut self) {
        self.outbound.close(withdrawn(&self.session));
        if let Some(events) = self.events.upgrade() {
            let _ = events.send(Incoming::Unpublish {
                session: self.session.clone(),
                outbound: self.outbound.clone(),
            });
        }
    }
}

/// Hides a session the host runs from its clients, or shows it again, for a controller across a
/// link, as the tab that opened a session does with its publication.
#[derive(Clone)]
pub(crate) struct Privacy {
    session: SessionId,
    /// Kept weak, so a link that outlives the session keeps none of it.
    lease: Weak<SessionLease>,
    events: WeakSender<Incoming>,
}

impl Privacy {
    pub(crate) fn of(state: &SessionState, events: WeakSender<Incoming>) -> Self {
        Self {
            session: state.id(),
            lease: Arc::downgrade(&state.owner.lease()),
            events,
        }
    }

    /// Records `private` in the session's lease, then has the host hide the session from its
    /// clients while it is private, else show it again.
    pub(crate) async fn set(self, private: bool) -> Result<(), String> {
        let lease = self
            .lease
            .upgrade()
            .ok_or_else(|| PublishError::NotHosted.to_string())?;
        if lease.is_private() != private {
            smol::unblock(move || lease.set_private(private))
                .await
                .map_err(|error| error.to_string())?;
        }
        let (reply, applied) = flume::bounded(1);
        let sent = self.events.upgrade().is_some_and(|events| {
            events
                .send(Incoming::Privacy {
                    session: self.session,
                    private,
                    reply,
                })
                .is_ok()
        });
        if !sent {
            return Err(PublishError::Closed.to_string());
        }
        applied
            .recv_async()
            .await
            .unwrap_or(Err(PublishError::Closed))
            .map_err(|error| error.to_string())
    }
}

/// Publishes the sessions of a host's tabs without keeping the host alive.
#[derive(Clone)]
pub struct Publisher {
    pub(crate) events: WeakSender<Incoming>,
    pub(crate) claimed: ClaimedRoots,
    /// What holds the answer to each publication until its sender drops.
    #[cfg(debug_assertions)]
    pub(crate) held: Option<Receiver<()>>,
}

impl Publisher {
    /// This publisher, but the answer to each publication it asks for comes only once
    /// `release` drops, so a test sees what a tab does before its host answered.
    #[cfg(debug_assertions)]
    pub fn held(&self) -> (Self, Sender<()>) {
        let (release, held) = flume::bounded(0);
        let publisher = Self {
            held: Some(held),
            ..self.clone()
        };
        (publisher, release)
    }

    /// Whether a removal holds the worktree `cwd` is in, so no session may start there.
    /// Resolves `cwd` on the caller's thread.
    pub fn being_removed(&self, cwd: &Path) -> bool {
        self.claimed.hold(cwd)
    }

    /// Shows the session of the tab the host runs `session` for to the host's clients, whose
    /// prompts run in `mode`, the tab's own, until [`Publication::follow_mode`] says otherwise.
    pub fn publish(
        &self,
        session: CaudraSessionId,
        mode: AgentMode,
    ) -> impl Future<Output = Result<Publication, PublishError>> + Send + use<> {
        let (reply, answer) = flume::bounded(1);
        let session = SessionId::from(session.to_string());
        let sent = self
            .events
            .upgrade()
            .is_some_and(|events| events.send(Incoming::Publish(session, mode, reply)).is_ok());
        #[cfg(debug_assertions)]
        let held = self.held.clone();
        async move {
            if !sent {
                return Err(PublishError::Closed);
            }
            #[cfg(debug_assertions)]
            if let Some(held) = held {
                let _ = held.recv_async().await;
            }
            answer
                .recv_async()
                .await
                .unwrap_or(Err(PublishError::Closed))
        }
    }
}

/// How a tab a client asked for opened.
pub(crate) enum TabOpened {
    New {
        caller: Caller,
        result: Result<SessionId, AcpError>,
    },
    Fork {
        caller: Caller,
        parent: SessionId,
        outbound: Outbound,
        result: OwnerFork<SessionId>,
    },
}

fn withdrawn(session: &SessionId) -> Value {
    json!({ "sessionId": session, "reason": WITHDRAWN })
}

/// Tells `connection` the tab's session closed for it, as a dropped publication tells every
/// client, and detaches it. The session runs on for the tab and its other clients.
pub(crate) fn withdraw_client(state: &SessionState, connection: ConnectionId) {
    state.outbound.close_for(connection, withdrawn(&state.id()));
    state.detach(connection);
}

impl Server {
    /// Whether the host serves tabs, whose sessions its clients see only while published.
    pub(crate) fn serves_tabs(&self) -> bool {
        matches!(self.ownership, SessionOwnership::Tabs(_))
    }

    pub(crate) fn publish(
        &mut self,
        session: &SessionId,
        mode: AgentMode,
    ) -> Result<Publication, PublishError> {
        if self.stopping {
            return Err(PublishError::Closed);
        }
        let serves_tabs = self.serves_tabs();
        let Some(SessionSlot::Active(state)) = self.sessions.get_mut(session) else {
            return Err(PublishError::NotHosted);
        };
        if !serves_tabs || state.stop_fence.is_none() {
            return Err(PublishError::NotHosted);
        }
        if state.published {
            return Err(PublishError::AlreadyPublished);
        }
        state.published = true;
        state.follow_tab_mode(mode.clone());
        if let Some(activity) = &self.activity {
            state
                .outbound
                .report_activity(session, Arc::clone(activity));
        }
        Ok(Publication {
            session: session.clone(),
            outbound: state.outbound.clone(),
            events: self.events.clone(),
            mode,
        })
    }

    /// Runs the clients' next prompts to the tab's session in `mode`, the tab's own.
    pub(crate) fn follow_tab_mode(
        &mut self,
        session: &SessionId,
        outbound: &Outbound,
        mode: AgentMode,
    ) {
        if let Some(SessionSlot::Active(state)) = self.sessions.get_mut(session)
            && state.published
            && state.outbound.same_as(outbound)
        {
            state.follow_tab_mode(mode);
        }
    }

    /// Tells the clients of a tab's session the mode its runtime selected, unless they were
    /// told it already, as a client that picked the mode itself was.
    pub(crate) fn tell_tab_mode(&mut self, session: &SessionId, mode: &'static str) {
        if let Some(SessionSlot::Active(state)) = self.sessions.get_mut(session)
            && state.tab
            && state.told_mode != mode
        {
            state.tell_mode(mode);
        }
    }

    /// Hides `session` from the host's clients while `private`, telling each attached client it
    /// closed as a dropped publication does, else shows it again. The links joined to it keep it.
    pub(crate) fn set_private(
        &mut self,
        session: &SessionId,
        private: bool,
    ) -> Result<(), PublishError> {
        let Some(SessionSlot::Active(state)) = self.sessions.get_mut(session) else {
            return Err(PublishError::NotHosted);
        };
        if state.private == private {
            return Ok(());
        }
        state.private = private;
        if private {
            state.outbound.close(withdrawn(session));
            state.outbound.release();
            state.outbound.end_activity();
        } else if let Some(activity) = &self.activity
            && (state.published || !matches!(self.ownership, SessionOwnership::Tabs(_)))
        {
            state
                .outbound
                .report_activity(session, Arc::clone(activity));
        }
        Ok(())
    }

    /// Hides the session of a dropped publication from the host's clients, which the
    /// publication told it closed.
    pub(crate) fn unpublish(&mut self, session: &SessionId, outbound: &Outbound) {
        let Some(SessionSlot::Active(state)) = self.sessions.get_mut(session) else {
            return;
        };
        if !state.published || !state.outbound.same_as(outbound) {
            return;
        }
        state.published = false;
        state.outbound.release();
        state.outbound.end_activity();
    }

    /// Closes the slot a tab's session runs in, if it still runs `outbound`'s session. `closed`
    /// goes once the close ended.
    pub(crate) fn close_tab(
        &mut self,
        session: SessionId,
        outbound: &Outbound,
        release: LeaseRelease,
        closed: flume::Sender<()>,
    ) {
        let runs = matches!(self.sessions.get(&session), Some(SessionSlot::Active(state)) if state.outbound.same_as(outbound));
        let Some(events) = self.events.upgrade().filter(|_| runs) else {
            return;
        };
        let Some(SessionSlot::Active(state)) = self.sessions.remove(&session) else {
            return;
        };
        self.close_tab_slot(session, *state, events, release, closed);
    }

    /// Asks the front end for a tab running the new session `session` a client asked for, once
    /// the client may open it there.
    pub(crate) fn create_tab(
        &self,
        ctx: StartContext,
        caller: Caller,
        session: SessionRef,
        request: NewSessionRequest,
        channel: Option<TabChannel>,
    ) {
        smol::spawn(async move {
            let events = ctx.events.clone();
            let expected = session.id();
            let model = channel.as_ref().map(|channel| Arc::clone(&channel.model));
            let result = async {
                let admitted = admit_new(ctx, session, request, model).await?;
                let channel = channel.ok_or_else(|| invalid_request(NEW_SESSIONS_OFF))?;
                let opened = (channel.open)(TabOpen::New(Box::new(admitted)))
                    .await
                    .map_err(NewSessionError::into_acp)?;
                if opened != expected {
                    return Err(internal(WRONG_SESSION));
                }
                Ok(SessionId::from(opened.to_string()))
            }
            .await;
            let _ = events.send(Incoming::TabOpened(Box::new(TabOpened::New {
                caller,
                result,
            })));
        })
        .detach();
    }

    /// The owner opens the destination, either as a tab or on a separate host.
    pub(crate) fn fork_with_owner(
        &self,
        caller: Caller,
        request: ForkSessionRequest,
        at: Option<HistoryAnchor>,
    ) {
        let channel = match &self.ownership {
            SessionOwnership::Tabs(Some(channel)) => Some(channel.clone()),
            SessionOwnership::Holder(_) => None,
            _ => return self.respond(caller, Err(invalid_request(NO_HANDOFF))),
        };
        let state = match self
            .attached(&request.session_id, caller.connection)
            .and_then(|state| {
                self.admit_owner_fork(&caller, &request, state)?;
                Ok(state)
            }) {
            Ok(state) => state,
            Err(error) => return self.respond(caller, Err(error)),
        };
        let intents = channel.is_none().then(|| {
            let policy = self
                .connections
                .get(&caller.connection)
                .and_then(|connection| connection.policy_source.clone());
            self.node_intents(state).under(policy)
        });
        self.fork_to_owner(
            state,
            caller,
            request,
            at,
            move |receipt, _policy| {
                let expected = receipt.session.id;
                Box::pin(async move {
                    let opened = if let Some(channel) = channel {
                        (channel.open)(TabOpen::Fork(Box::new(receipt)))
                            .await
                            .map_err(NewSessionError::into_acp)?
                    } else {
                        intents
                            .ok_or_else(|| invalid_request(NO_HANDOFF))?
                            .adopt_fork(receipt)
                            .await
                            .map_err(|error| internal(&error))?
                    };
                    if opened != expected {
                        return Err(internal(WRONG_SESSION));
                    }
                    Ok(SessionId::from(opened.to_string()))
                })
            },
            |caller, parent, outbound, result| {
                Incoming::TabOpened(Box::new(TabOpened::Fork {
                    caller,
                    parent,
                    outbound,
                    result,
                }))
            },
        );
    }

    /// Answers the client a tab was opened for from the published slot it runs in.
    pub(crate) fn settle_tab_opened(&mut self, opened: TabOpened) {
        match opened {
            TabOpened::New { caller, result } => {
                let result = result.and_then(|sid| {
                    let connection = self
                        .connections
                        .get(&caller.connection)
                        .map(|connection| connection.outbound.clone());
                    let specs = self.model_specs.get().to_vec();
                    let client = self.client_profile(caller.connection);
                    let state = self.opened_tab(&caller, &sid)?;
                    if let Some(connection) = connection {
                        state.outbound.join(&connection);
                    }
                    let response = methods::new_session_response(&sid.0)
                        .meta(methods::session_meta(state, None, &client))
                        .config_options(state.hand_over_options(&specs));
                    state.announce_commands();
                    Ok(AgentResponse::NewSessionResponse(response))
                });
                self.respond(caller, result);
            }
            TabOpened::Fork {
                caller,
                parent,
                outbound,
                result,
            } => {
                let result = result.and_then(|(sid, offer)| {
                    if !self.forks_from(&parent, &outbound) {
                        return Err(request_cancelled());
                    }
                    let meta = if self.serves_tabs() {
                        let client = self.client_profile(caller.connection);
                        let state = self.opened_tab(&caller, &sid)?;
                        methods::session_meta(state, None, &client)
                    } else {
                        Default::default()
                    };
                    Ok(fork_response(sid, &parent, &outbound, offer, meta))
                });
                self.respond(caller, result);
            }
        }
    }

    /// The published slot of a tab opened for `caller`, in a mode the caller's policy admits.
    fn opened_tab(
        &mut self,
        caller: &Caller,
        sid: &SessionId,
    ) -> Result<&mut SessionState, AcpError> {
        let policy = self
            .connections
            .get(&caller.connection)
            .and_then(|connection| connection.policy.as_ref());
        let Some(SessionSlot::Active(state)) = self.sessions.get_mut(sid) else {
            return Err(internal(&PublishError::NotHosted));
        };
        if !state.published {
            return Err(internal(&PublishError::NotHosted));
        }
        if let Some(policy) = policy {
            policy.admit_mode(&state.owner.permissions().mode())?;
        }
        Ok(state)
    }
}
