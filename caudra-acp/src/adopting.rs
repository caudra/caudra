use std::sync::Arc;

use agent_client_protocol_schema::v1::{
    AgentResponse, Error as AcpError, ListSessionsRequest, ListSessionsResponse, NewSessionRequest,
    SessionId, SessionInfo,
};
use caudra_providers::Model;
use caudra_providers::provider::BoxFuture;
use caudra_storage::id::SessionRef;
use caudra_storage::sessions::PermissionMode;
use flume::{Receiver, Sender};

use crate::claims::resolved_holder;
use crate::errors::{being_removed, internal, invalid_params, invalid_request, not_served};
use crate::lifecycle::{StartContext, requested_model, require_credentials};
use crate::listing::{INVALID_CURSOR, RELATIVE_CWD, archived_only};
use crate::methods;
use crate::outbound::Caller;
use crate::owner::{AdoptError, AdoptedSession, Adoption, Owner};
use crate::policy::{NEW_SESSIONS_OFF, capped_mode};
use crate::server::{Incoming, Queued, Server, SessionSlot};
use crate::session::SessionState;
use crate::tabs::TabChannel;

/// A validated request to open a native session. The owner creates `session`
/// on `model`, applies the permission cap before running it, and retains its adoption.
pub struct NewSession {
    pub session: SessionRef,
    pub request: NewSessionRequest,
    pub model: Model,
    pub max_permission_mode: Option<PermissionMode>,
}

impl NewSession {
    pub fn permission_mode(&self, current: PermissionMode) -> PermissionMode {
        self.max_permission_mode
            .as_ref()
            .map_or(current.clone(), |cap| capped_mode(current, cap))
    }
}

pub type NewSessionFuture = BoxFuture<'static, Result<AdoptedSession, NewSessionError>>;

/// The model the owner's new sessions open on, unless the client asks for another.
pub type OwnerModel = Arc<dyn Fn() -> BoxFuture<'static, Result<Model, String>> + Send + Sync>;

#[derive(Clone)]
pub struct NewSessionHandoff {
    pub model: OwnerModel,
    pub open: Arc<dyn Fn(NewSession, Receiver<Adoption>) -> NewSessionFuture + Send + Sync>,
}

#[derive(Debug, thiserror::Error)]
pub enum NewSessionError {
    #[error("{0}")]
    Failed(String),
}

impl NewSessionError {
    pub(crate) fn into_acp(self) -> AcpError {
        match self {
            Self::Failed(error) => internal(&error),
        }
    }
}

pub(crate) enum SessionOwnership {
    Spawned,
    Adopted(Option<NewSessionHandoff>),
    /// Every session is a tab's, which clients see only while it is published, and a client's
    /// new session or fork opens as a tab through the channel.
    Tabs(Option<TabChannel>),
}

pub(crate) struct Created {
    caller: Caller,
    session: SessionId,
    result: Result<AdoptedSession, AcpError>,
    adopted: Sender<Adoption>,
}

impl Server {
    pub(crate) fn require_served(&self, session: &SessionId) -> Result<(), AcpError> {
        if !matches!(self.ownership, SessionOwnership::Spawned)
            && !matches!(self.sessions.get(session), Some(SessionSlot::Active(state))
                if self.serves(state))
        {
            return Err(not_served());
        }
        Ok(())
    }

    /// Whether the host shows `state` to its clients: every session it spawned, an owner's
    /// while adopted, and a tab's while published.
    pub(crate) fn serves(&self, state: &SessionState) -> bool {
        match self.ownership {
            SessionOwnership::Spawned => true,
            SessionOwnership::Adopted(_) => matches!(state.owner, Owner::Adopted { .. }),
            SessionOwnership::Tabs(_) => state.published,
        }
    }

    pub(crate) fn list_served(
        &self,
        request: &ListSessionsRequest,
    ) -> Result<ListSessionsResponse, AcpError> {
        if request.cwd.as_ref().is_some_and(|cwd| !cwd.is_absolute()) {
            return Err(invalid_params(RELATIVE_CWD));
        }
        if request.cursor.is_some() {
            return Err(invalid_params(INVALID_CURSOR));
        }
        if archived_only(request.meta.as_ref())? {
            return Ok(ListSessionsResponse::new(Vec::new()));
        }
        let mut sessions: Vec<_> = self
            .sessions
            .iter()
            .filter_map(|(id, slot)| {
                let SessionSlot::Active(state) = slot else {
                    return None;
                };
                if !self.serves(state) || request.cwd.as_ref().is_some_and(|cwd| *cwd != state.cwd)
                {
                    return None;
                }
                Some(
                    SessionInfo::new(id.clone(), state.cwd.clone())
                        .meta(methods::session_meta(state, None)),
                )
            })
            .collect();
        sessions.sort_by(|left, right| left.session_id.0.cmp(&right.session_id.0));
        Ok(ListSessionsResponse::new(sessions))
    }

    pub(crate) fn create_adopted(
        &self,
        ctx: StartContext,
        caller: Caller,
        session: SessionRef,
        request: NewSessionRequest,
        handoff: Option<NewSessionHandoff>,
    ) {
        smol::spawn(async move {
            let (adopted, adoption) = flume::bounded(1);
            let sid = SessionId::from(session.to_string());
            let events = ctx.events.clone();
            let result = create(ctx, session, request, handoff, adoption).await;
            let _ = events.send(Incoming::Created(Box::new(Created {
                caller,
                session: sid,
                result,
                adopted,
            })));
        })
        .detach();
    }

    pub(crate) fn settle_created(&mut self, created: Created) {
        let Created {
            caller,
            session,
            result,
            adopted,
        } = created;
        let Some(SessionSlot::Starting { queued, .. }) = self.sessions.remove(&session) else {
            return;
        };
        let result = result.and_then(|session| {
            let adoption = self.adopt(session).map_err(|error| internal(&error))?;
            let Some(SessionSlot::Active(state)) = self.sessions.get_mut(&adoption.session) else {
                return Err(internal(&AdoptError::Closed));
            };
            if let Some(connection) = self.connections.get(&caller.connection) {
                state.outbound.join(&connection.outbound);
            }
            let response = methods::new_session_response(&adoption.session.0)
                .meta(methods::session_meta(state, None))
                .config_options(state.hand_over_options(self.model_specs.get()));
            adopted
                .send(adoption)
                .map_err(|_| internal(&AdoptError::Closed))?;
            state.announce_commands();
            Ok(AgentResponse::NewSessionResponse(response))
        });
        self.respond(caller, result);
        for Queued { from, message } in queued {
            self.handle_message(from, message);
        }
    }
}

/// Admits a client's new session for its owner to open: refused where the client's policy or a
/// removal says no, or with no owner to open it, and opened on the model the client asked for,
/// else on the owner's.
pub(crate) async fn admit_new(
    mut ctx: StartContext,
    session: SessionRef,
    request: NewSessionRequest,
    model: Option<OwnerModel>,
) -> Result<NewSession, AcpError> {
    let policy = ctx.policy.clone();
    let claimed = ctx.claimed.clone();
    let request = smol::unblock(move || {
        if let Some(policy) = &policy {
            policy.admit_new(&request.cwd)?;
        }
        if let Some(claimed) = resolved_holder(&claimed, &request.cwd) {
            return Err(being_removed(claimed.root()));
        }
        Ok(request)
    })
    .await?;
    let owner_model = model.ok_or_else(|| invalid_request(NEW_SESSIONS_OFF))?;
    ctx.default_model = owner_model().await.map_err(|error| internal(&error))?;
    let model = requested_model(&ctx, request.meta.as_ref())?;
    require_credentials(&ctx, &model).await?;
    Ok(NewSession {
        session,
        request,
        model,
        max_permission_mode: ctx
            .policy
            .as_ref()
            .map(|policy| policy.max_permission_mode.clone()),
    })
}

async fn create(
    ctx: StartContext,
    session: SessionRef,
    request: NewSessionRequest,
    handoff: Option<NewSessionHandoff>,
    adoption: Receiver<Adoption>,
) -> Result<AdoptedSession, AcpError> {
    let policy = ctx.policy.clone();
    let expected = session.id();
    let model = handoff.as_ref().map(|handoff| Arc::clone(&handoff.model));
    let admitted = admit_new(ctx, session, request, model).await?;
    let Some(handoff) = handoff else {
        return Err(invalid_request(NEW_SESSIONS_OFF));
    };
    let session = (handoff.open)(admitted, adoption)
        .await
        .map_err(NewSessionError::into_acp)?;
    if session.resources.session.id() != expected {
        return Err(internal(&AdoptError::WrongSession));
    }
    if let Some(policy) = &policy {
        policy.admit_mode(&session.resources.permissions.mode())?;
    }
    Ok(session)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use agent_client_protocol_schema::v1::{ErrorCode, ListSessionsRequest, SessionId};
    use caudra_agent::session::control::{
        ControlCapabilities, ForkedSession, SessionCommand, SessionController, SessionRequest,
    };
    use caudra_agent::session::{
        SessionEvents, SessionReadResources, SessionResourceSlot, SessionSnapshot,
    };
    use caudra_agent::{AgentMode, AnswerBroker, StoredSession};
    use caudra_providers::{Model, ThinkingConfig};
    use caudra_storage::StateDir;
    use caudra_storage::id::SessionRef;
    use caudra_storage::sessions::{PermissionMode, SessionDatabase, SessionLease};
    use flume::Receiver;
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{NewSession, NewSessionFuture, NewSessionHandoff, SessionOwnership};
    use crate::errors::{NOT_SERVED, NOT_SERVED_KIND};
    use crate::outbound::ConnectionId;
    use crate::owner::{AdoptedSession, Adoption, ForkHandoff, SessionResources, SessionView};
    use crate::policy::{ConnectionPolicy, NEW_SESSIONS_OFF, OUTSIDE_ROOTS};
    use crate::test_support::{
        FRAME_TIMEOUT, OFFLINE_SPEC, PROMPT_ID, TestServer, permission_manager, project_dir,
        state_dir,
    };

    const CURRENT_MODEL: &str = "openai/gpt-5-mini";

    fn handoff(
        model: &'static str,
        open: impl Fn(NewSession, Receiver<Adoption>) -> NewSessionFuture + Send + Sync + 'static,
    ) -> NewSessionHandoff {
        NewSessionHandoff {
            model: Arc::new(move || Box::pin(async move { Ok(Model::from_spec(model).unwrap()) })),
            open: Arc::new(open),
        }
    }

    fn native(session: SessionRef) -> (AdoptedSession, Receiver<SessionRequest>) {
        let (control, requests) = SessionController::channel(ControlCapabilities::all());
        let events = SessionEvents::new(SessionSnapshot {
            session_id: Some(session.id()),
            ..SessionSnapshot::default()
        });
        (
            AdoptedSession {
                control: Arc::new(control),
                events,
                resources: SessionResources {
                    session,
                    live: SessionResourceSlot::new(SessionReadResources {
                        history: Arc::default(),
                        answers: Arc::new(AnswerBroker::default()),
                        background: None,
                        workflow: None,
                    }),
                    storage: state_dir(),
                    permissions: permission_manager(),
                },
                cwd: PathBuf::from(project_dir()),
                remote: false,
                model: Model::from_spec(OFFLINE_SPEC).unwrap(),
                mode: AgentMode::Build,
                thinking: ThinkingConfig::Off,
                fast: false,
                mcp: None,
                runtime: SessionView::default(),
                fork: None,
            },
            requests,
        )
    }

    fn response(test: &TestServer) -> Value {
        loop {
            let message = test.awaited_message();
            if message["id"] == PROMPT_ID {
                return message;
            }
        }
    }

    #[test_case("session/load"; "load")]
    #[test_case("session/resume"; "resume")]
    #[test_case("session/fork"; "fork")]
    #[test_case("session/delete"; "delete")]
    fn private_stored_and_unknown_sessions_are_indistinguishable(method: &str) {
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().to_owned());
        let mut test = TestServer::initialized();
        test.server.storage = storage.clone();
        test.server.ownership = SessionOwnership::Adopted(None);
        let stored = StoredSession::new(OFFLINE_SPEC, project_dir());
        SessionDatabase::open(&storage)
            .unwrap()
            .save(&stored, None)
            .unwrap();
        let unopened = StoredSession::new(OFFLINE_SPEC, project_dir());
        SessionDatabase::open(&storage)
            .unwrap()
            .save(&unopened, None)
            .unwrap();
        let (session, _requests) = native(SessionRef::from(stored.id));
        let adoption = test.server.adopt(session).unwrap();
        assert_eq!(
            test.server
                .list_served(&ListSessionsRequest::new())
                .unwrap()
                .sessions
                .len(),
            1
        );
        drop(adoption);
        test.settle_next();
        assert!(
            test.server
                .list_served(&ListSessionsRequest::new())
                .unwrap()
                .sessions
                .is_empty()
        );
        for id in [
            SessionRef::from(stored.id),
            SessionRef::from(unopened.id),
            SessionRef::generate(),
        ] {
            test.server
                .handle_message(json!({"id": PROMPT_ID, "method": method, "params": {
                    "sessionId": id.to_string(), "cwd": project_dir(), "mcpServers": [],
                }}));
            let error = &response(&test)["error"];
            assert_eq!(error["message"], NOT_SERVED);
            assert_eq!(error["code"], i32::from(ErrorCode::ResourceNotFound));
            assert_eq!(error["data"]["kind"], NOT_SERVED_KIND);
            assert!(test.server.sessions.is_empty());
        }
        let saved: StoredSession = SessionDatabase::open(&storage)
            .unwrap()
            .load(stored.id)
            .unwrap();
        assert_eq!(saved.id, stored.id);
    }

    #[test_case(false; "creation_disabled")]
    #[test_case(true; "outside_roots")]
    fn refused_new_sessions_never_reach_the_owner(outside: bool) {
        let mut test = TestServer::initialized();
        let (sent, received) = flume::bounded(1);
        let handoff = handoff(OFFLINE_SPEC, move |request, _adoption| {
            sent.send(request).unwrap();
            Box::pin(async { unreachable!() })
        });
        test.server.ownership = SessionOwnership::Adopted(Some(handoff));
        test.server
            .connections
            .get_mut(&ConnectionId::TEST)
            .unwrap()
            .policy = Some(Arc::new(ConnectionPolicy {
            allow_new_sessions: outside,
            roots: Vec::new(),
            max_permission_mode: PermissionMode::Ask,
        }));
        test.server
            .handle_message(json!({"id": PROMPT_ID, "method": "session/new", "params": {
                "cwd": project_dir(), "mcpServers": [],
            }}));
        test.settle_next();
        let response = response(&test);
        let message = response["error"]["message"].as_str().unwrap();
        if outside {
            assert!(message.contains(OUTSIDE_ROOTS));
        } else {
            assert_eq!(message, NEW_SESSIONS_OFF);
        }
        assert!(received.is_empty());
        assert!(test.server.sessions.is_empty());
    }

    #[test_case(false; "creation_disabled")]
    #[test_case(true; "outside_roots")]
    fn refused_forks_never_reach_the_native_owner(outside: bool) {
        let mut test = TestServer::initialized();
        test.server.ownership = SessionOwnership::Adopted(None);
        let (mut session, requests) = native(SessionRef::generate());
        let handoff: ForkHandoff = Arc::new(|_, _| Box::pin(async { unreachable!() }));
        session.fork = Some(handoff);
        test.sid = SessionId::from(session.resources.session.to_string());
        let _adoption = test.server.adopt(session).unwrap();
        test.session().outbound.join(&test.server.outbound);
        test.server
            .connections
            .get_mut(&ConnectionId::TEST)
            .unwrap()
            .policy = Some(Arc::new(ConnectionPolicy {
            allow_new_sessions: outside,
            roots: Vec::new(),
            max_permission_mode: PermissionMode::Ask,
        }));
        let sid = test.sid.clone();
        test.server.handle_message(
            json!({"id": PROMPT_ID, "method": "session/fork", "params": {
                "sessionId": sid, "cwd": project_dir(), "mcpServers": [],
            }}),
        );
        let response = response(&test);
        let message = response["error"]["message"].as_str().unwrap();
        if outside {
            assert!(message.contains(OUTSIDE_ROOTS));
        } else {
            assert_eq!(message, NEW_SESSIONS_OFF);
        }
        assert!(requests.is_empty());
    }

    #[test_case(PermissionMode::Yolo, PermissionMode::Auto; "lower_parent_yolo")]
    #[test_case(PermissionMode::Ask, PermissionMode::Ask; "keep_parent_ask")]
    fn forks_apply_the_cap_before_the_native_handoff(
        parent_mode: PermissionMode,
        expected: PermissionMode,
    ) {
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().to_owned());
        let mut test = TestServer::initialized();
        test.server.ownership = SessionOwnership::Adopted(None);
        let (mut parent, requests) = native(SessionRef::generate());
        parent
            .resources
            .permissions
            .set_session_mode(Some(parent_mode));
        let (sent, received) = flume::bounded(1);
        parent.fork = Some(Arc::new(move |receipt, adoption| {
            let (child, requests) = native(SessionRef::from_id(receipt.session.id));
            child
                .resources
                .permissions
                .set_session_mode(receipt.session.meta.permission_mode.clone());
            sent.send((receipt, adoption, requests)).unwrap();
            Box::pin(async { Ok(child) })
        }));
        test.sid = SessionId::from(parent.resources.session.to_string());
        let _parent_adoption = test.server.adopt(parent).unwrap();
        test.session().outbound.join(&test.server.outbound);
        test.server
            .connections
            .get_mut(&ConnectionId::TEST)
            .unwrap()
            .policy = Some(Arc::new(ConnectionPolicy {
            allow_new_sessions: true,
            roots: vec![PathBuf::from(project_dir()).canonicalize().unwrap()],
            max_permission_mode: PermissionMode::Auto,
        }));
        test.server.handle_message(
            json!({"id": PROMPT_ID, "method": "session/fork", "params": {
                "sessionId": test.sid, "cwd": project_dir(), "mcpServers": [],
            }}),
        );
        let SessionRequest::Command(SessionCommand::Fork { reply, .. }) =
            requests.recv_timeout(FRAME_TIMEOUT).unwrap()
        else {
            panic!("expected fork command");
        };
        let session = StoredSession::new(OFFLINE_SPEC, project_dir());
        let lease = Arc::new(SessionLease::acquire(&storage, session.id).unwrap());
        reply.send(Ok(ForkedSession {
            session,
            lease,
            draft: None,
            warning: None,
        }));
        let (receipt, adoption, _requests) = received.recv_timeout(FRAME_TIMEOUT).unwrap();
        assert_eq!(receipt.session.meta.permission_mode, Some(expected));
        test.settle_next();
        let response = response(&test);
        assert!(response.get("error").is_none(), "{response}");
        let _child_adoption = adoption.recv_timeout(FRAME_TIMEOUT).unwrap();
        assert_eq!(test.server.sessions.len(), 2);
    }

    #[test_case(PermissionMode::Ask; "ask_cap")]
    #[test_case(PermissionMode::Auto; "auto_cap")]
    fn new_session_handoff_adopts_the_native_owner_and_attaches_the_caller(cap: PermissionMode) {
        let mut test = TestServer::initialized();
        let (sent, received) = flume::bounded(1);
        let expected = cap.clone();
        let handoff = handoff(OFFLINE_SPEC, move |request, adoption| {
            assert_eq!(request.max_permission_mode, Some(expected.clone()));
            let (mut session, requests) = native(request.session);
            session.model = request.model;
            session
                .resources
                .permissions
                .set_session_mode(request.max_permission_mode);
            sent.send((adoption, requests)).unwrap();
            Box::pin(async { Ok(session) })
        });
        test.server.ownership = SessionOwnership::Adopted(Some(handoff));
        test.server
            .connections
            .get_mut(&ConnectionId::TEST)
            .unwrap()
            .policy = Some(Arc::new(ConnectionPolicy {
            allow_new_sessions: true,
            roots: vec![PathBuf::from(project_dir()).canonicalize().unwrap()],
            max_permission_mode: cap,
        }));
        test.server
            .handle_message(json!({"id": PROMPT_ID, "method": "session/new", "params": {
                "cwd": project_dir(), "mcpServers": [],
            }}));
        test.settle_next();
        let response = response(&test);
        assert!(response.get("error").is_none(), "{response}");
        let sid = SessionId::from(response["result"]["sessionId"].as_str().unwrap().to_owned());
        let (adoption, _requests) = received.recv_timeout(FRAME_TIMEOUT).unwrap();
        let adoption = adoption.recv_timeout(FRAME_TIMEOUT).unwrap();
        assert!(test.server.attached(&sid, ConnectionId::TEST).is_ok());
        let listed = test
            .server
            .list_served(&ListSessionsRequest::new())
            .unwrap();
        assert_eq!(listed.sessions.len(), 1);
        assert_eq!(listed.sessions[0].session_id, sid);
        drop(adoption);
        test.settle_next();
        assert!(test.server.sessions.is_empty());
    }

    #[test_case(None, CURRENT_MODEL ; "unspecified_uses_the_new_tab_default")]
    #[test_case(Some(CURRENT_MODEL), CURRENT_MODEL ; "explicit_new_tab_default")]
    #[test_case(Some(OFFLINE_SPEC), OFFLINE_SPEC ; "another_model_opens_its_own_tab")]
    fn creation_opens_the_tab_on_the_requested_model(requested: Option<&str>, opened: &str) {
        let mut test = TestServer::initialized();
        let (sent, received) = flume::bounded(1);
        test.server.ownership =
            SessionOwnership::Adopted(Some(handoff(CURRENT_MODEL, move |request, adoption| {
                let (mut session, requests) = native(request.session);
                session.model = request.model;
                sent.send((session.model.spec(), adoption, requests))
                    .unwrap();
                Box::pin(async { Ok(session) })
            })));
        let mut params = json!({"cwd": project_dir(), "mcpServers": []});
        if let Some(model) = requested {
            params["_meta"] = json!({"caudra": {"model": model}});
        }
        test.server
            .handle_message(json!({"id": PROMPT_ID, "method": "session/new", "params": params}));
        test.settle_next();
        let response = response(&test);
        assert!(response.get("error").is_none(), "{response}");
        let (model, adoption, _requests) = received.recv_timeout(FRAME_TIMEOUT).unwrap();
        assert_eq!(model, opened);
        let _guard = adoption.recv_timeout(FRAME_TIMEOUT).unwrap();
        assert_eq!(test.server.sessions.len(), 1);
    }
}
