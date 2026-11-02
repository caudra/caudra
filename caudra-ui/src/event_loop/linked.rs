use std::path::Path;
use std::sync::Arc;

use caudra_acp::{
    AdoptedSession, Adopter, Adoption, ForkHandoff, NewSession, NewSessionError, NewSessionHandoff,
    SessionResources, SessionView,
};
use caudra_agent::StoredSession;
use caudra_agent::session::control::ForkedSession;
use caudra_agent::tools::ToolRegistry;
use caudra_providers::Model;
use caudra_storage::id::{CaudraId, SessionRef};
use caudra_storage::sessions::SessionLease;
use flume::{Receiver, Sender, TryRecvError};

use super::{EventLoop, SessionRuntime, SpawnCtx, install_fork_draft};
use crate::SessionTab;
use crate::loading_screen::LoadProgress;

const STOPPED: &str = "The TUI stopped before opening the requested tab";
const ADOPTION_FAILED: &str = "The tab could not be shared with linked hubs";
const OWNER_CONTEXT: &str = "A TUI session uses this process's workspace and MCP servers";

pub struct TabHandoff {
    sender: Sender<TabRequest>,
    receiver: Receiver<TabRequest>,
}

impl Default for TabHandoff {
    fn default() -> Self {
        let (sender, receiver) = flume::unbounded();
        Self { sender, receiver }
    }
}

impl TabHandoff {
    pub fn fork(&self) -> ForkHandoff {
        let sender = self.sender.clone();
        Arc::new(move |session, adoption| {
            let sender = sender.clone();
            Box::pin(async move {
                let (reply, response) = flume::bounded(1);
                sender
                    .send(TabRequest::Fork(Box::new(ForkRequest {
                        session,
                        adoption,
                        reply,
                    })))
                    .map_err(|_| STOPPED.to_owned())?;
                response
                    .recv_async()
                    .await
                    .map_err(|_| STOPPED.to_owned())?
            })
        })
    }

    pub fn new_session(&self) -> NewSessionHandoff {
        let model_sender = self.sender.clone();
        let open_sender = self.sender.clone();
        NewSessionHandoff {
            model: Arc::new(move || {
                let sender = model_sender.clone();
                Box::pin(async move {
                    let (reply, response) = flume::bounded(1);
                    sender
                        .send(TabRequest::Model(reply))
                        .map_err(|_| STOPPED.to_owned())?;
                    response.recv_async().await.map_err(|_| STOPPED.to_owned())
                })
            }),
            open: Arc::new(move |session, adoption| {
                let sender = open_sender.clone();
                Box::pin(async move {
                    let (reply, response) = flume::bounded(1);
                    sender
                        .send(TabRequest::New(Box::new(NewRequest {
                            session,
                            adoption,
                            reply,
                        })))
                        .map_err(|_| NewSessionError::Failed(STOPPED.to_owned()))?;
                    response
                        .recv_async()
                        .await
                        .map_err(|_| NewSessionError::Failed(STOPPED.to_owned()))?
                })
            }),
        }
    }

    pub fn attach(self, adopter: Adopter) -> LinkedTabs {
        LinkedTabs {
            fork: self.fork(),
            incoming: self.receiver,
            adopter,
            directory_policy: None,
        }
    }
}

pub struct LinkedTabs {
    pub(super) incoming: Receiver<TabRequest>,
    fork: ForkHandoff,
    adopter: Adopter,
    directory_policy: Option<DirectoryPolicy>,
}

type DirectoryPolicy = Box<dyn Fn(&Path) -> Result<(), String> + Send + Sync>;

impl LinkedTabs {
    pub fn with_directory_policy(
        mut self,
        update: impl Fn(&Path) -> Result<(), String> + Send + Sync + 'static,
    ) -> Self {
        self.directory_policy = Some(Box::new(update));
        self
    }

    pub(super) fn change_directory(&self, cwd: &Path) -> Result<(), String> {
        self.directory_policy
            .as_ref()
            .map_or(Ok(()), |update| update(cwd))
    }
}

pub(super) enum TabRequest {
    Model(Sender<Model>),
    Fork(Box<ForkRequest>),
    New(Box<NewRequest>),
}

pub(super) struct NewRequest {
    session: NewSession,
    adoption: Receiver<Adoption>,
    reply: Sender<Result<AdoptedSession, NewSessionError>>,
}

pub(super) struct ForkRequest {
    session: ForkedSession,
    adoption: Receiver<Adoption>,
    reply: Sender<Result<AdoptedSession, String>>,
}

#[derive(Default)]
pub(super) struct TabLink {
    private: bool,
    registration: Option<Registration>,
}

struct Registration {
    id: CaudraId,
    pending: Option<Receiver<Adoption>>,
    guard: Option<Adoption>,
}

impl Registration {
    fn pending(id: CaudraId, receiver: Receiver<Adoption>) -> Self {
        Self {
            id,
            pending: Some(receiver),
            guard: None,
        }
    }

    fn settle(&mut self) -> Result<(), String> {
        let Some(pending) = &self.pending else {
            return Ok(());
        };
        match pending.try_recv() {
            Ok(adoption) => {
                self.guard = Some(adoption);
                self.pending = None;
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.pending = None;
                return Err(ADOPTION_FAILED.to_owned());
            }
        }
        Ok(())
    }
}

impl SessionRuntime {
    pub(super) fn withdraw_link(&mut self) {
        self.link.registration = None;
    }

    fn shared_session(&self, ctx: &SpawnCtx, fork: &ForkHandoff) -> AdoptedSession {
        AdoptedSession {
            control: Arc::new(self.handles.session_control.clone()),
            events: self.handles.events.clone(),
            resources: SessionResources {
                session: SessionRef::from_id(self.id()),
                live: self.handles.read_resources.clone(),
                storage: self.app.storage.clone(),
                permissions: Arc::clone(&self.app.permissions),
            },
            cwd: self.app.state.session.cwd.clone().into(),
            remote: self.app.workspace_session.is_some(),
            model: self.app.state.model.clone(),
            mode: self.app.execution_agent_mode(),
            thinking: self.app.state.thinking.clone(),
            fast: self.app.state.fast,
            mcp: ctx.mcp_handle.clone(),
            runtime: SessionView {
                config: ctx.config.clone(),
                registry: Arc::clone(ToolRegistry::global_arc()),
                workspace_session: self.app.workspace_session.clone(),
                local_documents: ctx.local_documents.clone(),
            },
            fork: Some(Arc::clone(fork)),
        }
    }

    pub(super) fn sync_link(&mut self, ctx: &SpawnCtx, linked: Option<&LinkedTabs>) {
        let Some(linked) = linked.filter(|_| !self.link.private) else {
            self.link.registration = None;
            return;
        };
        if self
            .link
            .registration
            .as_ref()
            .is_none_or(|registered| registered.id != self.id())
        {
            self.link.registration = None;
            let session = self.shared_session(ctx, &linked.fork);
            let adopting = linked.adopter.adopt(session);
            let (sender, receiver) = flume::bounded(1);
            self.link.registration = Some(Registration::pending(self.id(), receiver));
            smol::spawn(async move {
                if let Ok(adoption) = adopting.await {
                    let _ = sender.send(adoption);
                }
            })
            .detach();
        }
        if let Some(registration) = &mut self.link.registration
            && let Err(error) = registration.settle()
        {
            self.app.flash(error);
        }
    }
}

impl EventLoop<'_> {
    pub(super) fn sync_linked_tabs(&mut self) {
        for runtime in &mut self.sessions {
            runtime.sync_link(&self.ctx, self.linked.as_ref());
        }
    }

    pub(super) fn open_linked_tab(&mut self, request: TabRequest) {
        match request {
            TabRequest::Model(reply) => {
                let _ = reply.send(self.ctx.model_slot.load().model.clone());
            }
            TabRequest::Fork(request) => {
                let ForkRequest {
                    session,
                    adoption,
                    reply,
                } = *request;
                let result = self
                    .ctx
                    .spawn_linked_fork(session)
                    .and_then(|runtime| self.register_linked_tab(runtime, adoption));
                let _ = reply.send(result);
            }
            TabRequest::New(request) => {
                let NewRequest {
                    session,
                    adoption,
                    reply,
                } = *request;
                let result = self.ctx.spawn_linked_new(session).and_then(|runtime| {
                    self.register_linked_tab(runtime, adoption)
                        .map_err(NewSessionError::Failed)
                });
                let _ = reply.send(result);
            }
        }
    }

    fn register_linked_tab(
        &mut self,
        mut runtime: SessionRuntime,
        adoption: Receiver<Adoption>,
    ) -> Result<AdoptedSession, String> {
        let linked = self.linked.as_ref().ok_or(STOPPED)?;
        let shared = runtime.shared_session(&self.ctx, &linked.fork);
        runtime.link.registration = Some(Registration::pending(runtime.id(), adoption));
        self.push_runtime(runtime);
        Ok(shared)
    }
}

impl SpawnCtx {
    fn spawn_linked_fork(&self, mut session: ForkedSession) -> Result<SessionRuntime, String> {
        if let Some(draft) = session.draft {
            install_fork_draft(&mut session.session, draft);
        }
        let mut runtime = self.spawn_runtime(
            SessionTab {
                session: session.session,
                lease: session.lease,
                cursor: None,
            },
            Vec::new(),
            LoadProgress::SILENT,
        )?;
        if let Some(warning) = session.warning {
            runtime.app.flash(warning);
        }
        Ok(runtime)
    }

    fn spawn_linked_new(&self, new: NewSession) -> Result<SessionRuntime, NewSessionError> {
        let model = self.model_slot.load().model.clone();
        if new.model.spec() != model.spec() {
            return Err(NewSessionError::Model(model.spec()));
        }
        let cwd = std::env::current_dir()
            .and_then(|cwd| cwd.canonicalize())
            .map_err(|error| NewSessionError::Failed(error.to_string()))?;
        if new.request.cwd.canonicalize().ok().as_ref() != Some(&cwd) {
            return Err(NewSessionError::Directory(cwd));
        }
        if !new.request.mcp_servers.is_empty() || !new.request.additional_directories.is_empty() {
            return Err(NewSessionError::Failed(OWNER_CONTEXT.to_owned()));
        }
        let mut session = StoredSession::new(&model.spec(), &cwd.to_string_lossy());
        session.id = new.session.id();
        session.meta.permission_mode = Some(new.permission_mode(self.permissions.mode()));
        let lease = SessionLease::acquire(&self.storage, session.id)
            .map_err(|error| NewSessionError::Failed(error.to_string()))?;
        self.spawn_runtime(
            SessionTab {
                session,
                lease: Arc::new(lease),
                cursor: None,
            },
            Vec::new(),
            LoadProgress::SILENT,
        )
        .map_err(NewSessionError::Failed)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use caudra_acp::{AcpAccounts, AcpHost, AcpParams, NewSession, NewSessionError};
    use caudra_agent::session::control::SessionCommand;
    use caudra_providers::{Message, Model};
    use caudra_storage::id::SessionRef;
    use caudra_storage::sessions::{PermissionMode, SessionLease};
    use serde_json::json;
    use test_case::test_case;

    use super::{LinkedTabs, Registration, STOPPED, TabHandoff, TabRequest};
    use crate::event_loop::tests::idle_runtime_with_context;
    use crate::event_loop::{SessionRuntime, SpawnCtx};

    const FORK_PROMPT: &str = "Fork this conversation";
    const OTHER_MODEL: &str = "openai/gpt-5-mini";

    fn new_session(ctx: &SpawnCtx, cap: PermissionMode) -> NewSession {
        NewSession {
            session: SessionRef::generate(),
            request: serde_json::from_value(json!({
                "cwd": std::env::current_dir().unwrap(),
                "mcpServers": [],
            }))
            .unwrap(),
            model: ctx.model_slot.load().model.clone(),
            max_permission_mode: Some(cap),
        }
    }

    struct Accounts(Model);

    impl AcpAccounts for Accounts {
        fn check(&self, _: &Model) -> Result<(), String> {
            Ok(())
        }

        fn default_model(&self) -> Result<Model, String> {
            Ok(self.0.clone())
        }

        fn model_specs(&self) -> Vec<String> {
            vec![self.0.spec()]
        }
    }

    fn host(runtime: &SessionRuntime, ctx: &SpawnCtx) -> (AcpHost, LinkedTabs) {
        let host = AcpHost::without_discovery(
            AcpParams {
                model: runtime.app.state.model.clone(),
                timeouts: ctx.timeouts,
                thinking: runtime.app.state.thinking.clone(),
                system_prompt_profile_override: None,
                permission_mode: None,
                model_policy: Arc::clone(&ctx.model_policy),
                runtime_resolver: Arc::new(|_, _| Err(STOPPED.to_owned())),
                accounts: Arc::new(Accounts(runtime.app.state.model.clone())),
                stored_tools: Arc::default(),
                follow: None,
            },
            runtime.app.storage.clone(),
        );
        let linked = TabHandoff::default().attach(host.adopter());
        (host, linked)
    }

    async fn adopted(runtime: &mut SessionRuntime) {
        let registration = runtime.link.registration.as_mut().unwrap();
        let guard = registration
            .pending
            .take()
            .unwrap()
            .recv_async()
            .await
            .unwrap();
        registration.guard = Some(guard);
    }

    #[test_case(false; "close_exposure")]
    #[test_case(true; "private_tab")]
    fn withdrawing_a_tab_leaves_its_native_lease_and_runtime_owned(private: bool) {
        smol::block_on(async {
            let (mut runtime, ctx) = idle_runtime_with_context();
            let (host, linked) = host(&runtime, &ctx);
            runtime.sync_link(&ctx, Some(&linked));
            adopted(&mut runtime).await;
            assert_eq!(host.sessions().await.len(), 1);
            runtime.link.private = private;
            runtime.sync_link(&ctx, private.then_some(&linked));
            assert!(host.sessions().await.is_empty());
            assert!(SessionLease::acquire(&ctx.storage, runtime.id()).is_err());
            assert!(!runtime.handles.control_rx.is_disconnected());
            host.shutdown().await.unwrap();
            runtime.handles.cancel();
        });
    }

    #[test]
    fn native_fork_handoff_retains_both_tabs_and_the_childs_adoption() {
        smol::block_on(Box::pin(async {
            let (mut parent, ctx) = idle_runtime_with_context();
            parent.app.shared_history = None;
            parent
                .app
                .state
                .session_mut()
                .replace_messages(crate::history_items(&[Message::user(FORK_PROMPT.into())]));
            let (host, linked) = host(&parent, &ctx);
            parent.sync_link(&ctx, Some(&linked));
            adopted(&mut parent).await;
            let fork = parent
                .control(
                    |reply| SessionCommand::Fork {
                        item_id: None,
                        reply,
                    },
                    &ctx,
                )
                .unwrap();
            let child_id = fork.session.id;
            let (adopted_tx, adopted_rx) = flume::bounded(1);
            let handoff = (linked.fork)(fork, adopted_rx);
            let opening = smol::spawn(handoff);
            let TabRequest::Fork(request) = linked.incoming.recv_async().await.unwrap() else {
                panic!("expected fork request");
            };
            let mut child = ctx.spawn_linked_fork(request.session).unwrap();
            child.link.registration = Some(Registration::pending(child.id(), request.adoption));
            request
                .reply
                .send(Ok(child.shared_session(&ctx, &linked.fork)))
                .unwrap();
            let shared = opening.await.unwrap();
            assert_eq!(shared.resources.session.id(), child_id);
            adopted_tx.send(host.adopt(shared).await.unwrap()).unwrap();
            adopted(&mut child).await;
            assert_eq!(host.sessions().await.len(), 2);
            parent.link.registration = None;
            let sessions = host.sessions().await;
            assert_eq!(sessions.len(), 1);
            assert_eq!(sessions[0].id, child_id);
            child.link.registration = None;
            host.shutdown().await.unwrap();
            parent.handles.cancel();
            child.handles.cancel();
        }));
    }

    #[test_case(PermissionMode::Yolo, PermissionMode::Ask, PermissionMode::Ask; "ask_cap")]
    #[test_case(PermissionMode::Yolo, PermissionMode::Auto, PermissionMode::Auto; "auto_cap")]
    #[test_case(PermissionMode::Ask, PermissionMode::Auto, PermissionMode::Ask; "never_raise_local_mode")]
    fn new_session_handoff_keeps_the_native_model_lease_and_permission_cap(
        local: PermissionMode,
        cap: PermissionMode,
        expected: PermissionMode,
    ) {
        smol::block_on(Box::pin(async {
            let (parent, ctx) = idle_runtime_with_context();
            ctx.permissions.set_session_mode(Some(local));
            let (host, linked) = host(&parent, &ctx);
            let handoff = TabHandoff::default();
            let creating = handoff.new_session();
            let new = new_session(&ctx, cap);
            let id = new.session.id();
            let expected_model = new.model.spec();
            let (sender, receiver) = flume::bounded(1);
            let opening = smol::spawn((creating.open)(new, receiver));
            let TabRequest::New(request) = handoff.receiver.recv_async().await.unwrap() else {
                panic!("expected new-session request");
            };
            let mut child = ctx.spawn_linked_new(request.session).unwrap();
            child.link.registration = Some(Registration::pending(child.id(), request.adoption));
            request
                .reply
                .send(Ok(child.shared_session(&ctx, &linked.fork)))
                .unwrap();
            let shared = opening.await.unwrap();
            assert_eq!(shared.model.spec(), expected_model);
            assert_eq!(ctx.model_slot.load().model.spec(), expected_model);
            assert_eq!(shared.resources.permissions.mode(), expected);
            assert_eq!(child.app.state.session.meta.permission_mode, Some(expected));
            assert_eq!(child.id(), id);
            assert!(SessionLease::acquire(&ctx.storage, id).is_err());
            sender.send(host.adopt(shared).await.unwrap()).unwrap();
            adopted(&mut child).await;
            assert_eq!(host.sessions().await[0].id, id);
            child.link.registration = None;
            host.shutdown().await.unwrap();
            parent.handles.cancel();
            child.handles.cancel();
        }));
    }

    #[test_case(false; "model_changed_during_handoff")]
    #[test_case(true; "directory_changed_during_handoff")]
    fn stale_creation_requests_do_not_acquire_a_lease(directory: bool) {
        let (parent, ctx) = idle_runtime_with_context();
        let mut new = new_session(&ctx, PermissionMode::Auto);
        let id = new.session.id();
        if directory {
            new.request.cwd = std::env::temp_dir();
        } else {
            new.model = Model::from_spec(OTHER_MODEL).unwrap();
        }
        let error = ctx.spawn_linked_new(new).err().unwrap();
        if directory {
            assert!(matches!(error, NewSessionError::Directory(_)));
        } else {
            assert!(
                matches!(error, NewSessionError::Model(model) if model == ctx.model_slot.load().model.spec())
            );
        }
        assert!(SessionLease::acquire(&ctx.storage, id).is_ok());
        parent.handles.cancel();
    }

    #[test]
    fn respawning_retains_the_registration_and_refreshes_read_resources() {
        smol::block_on(Box::pin(async {
            let (mut runtime, ctx) = idle_runtime_with_context();
            let (host, linked) = host(&runtime, &ctx);
            runtime.sync_link(&ctx, Some(&linked));
            adopted(&mut runtime).await;
            let before = Arc::clone(&runtime.handles.answers);
            let resources = runtime.handles.read_resources.clone();
            runtime
                .control(
                    |reply| SessionCommand::ResetHistory {
                        history: Vec::new(),
                        reply,
                    },
                    &ctx,
                )
                .unwrap();
            runtime.sync_link(&ctx, Some(&linked));
            assert!(
                runtime
                    .link
                    .registration
                    .as_ref()
                    .unwrap()
                    .pending
                    .is_none()
            );
            assert!(!Arc::ptr_eq(&before, &runtime.handles.answers));
            assert!(Arc::ptr_eq(
                &resources.load().answers,
                &runtime.handles.answers
            ));
            assert_eq!(host.sessions().await.len(), 1);
            runtime.link.registration = None;
            host.shutdown().await.unwrap();
            runtime.handles.cancel();
        }));
    }
}
