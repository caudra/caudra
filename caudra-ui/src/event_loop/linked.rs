use std::future::Future;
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

use super::{EventLoop, OpenThen, SessionRuntime, SpawnCtx, install_fork_draft};
use crate::SessionTab;
use crate::agent::ModelSlot;
use crate::components::link_modal::{LINK_UNAVAILABLE, LinkStatus, PRIVATE_TAB};
use crate::components::{DisplayMessage, DisplayRole};
use crate::loading_screen::{LoadProgress, LoadingScreen};

const STOPPED: &str = "The TUI stopped before opening the requested tab";
const ADOPTION_FAILED: &str = "The tab could not be shared with linked hubs";
const OWNER_CONTEXT: &str =
    "A TUI tab runs only the MCP servers and directories this machine configures";
const LINK_USAGE: &str = "Usage: /link [status|on|off|private|public|pause|resume|<invitation>]";
const PUBLIC_TAB: &str = "This tab is shared with this TUI's linked hubs.";
const LINK_ON: &str = "Linking enabled for this TUI.";
const LINK_OFF: &str = "Linking turned off for this TUI. /link on enables it again.";
const LINK_PAUSED: &str = "Remote control paused. /link resume allows remote changes again.";
const LINK_RESUMED: &str = "Remote control resumed.";
const PRIVACY_PENDING: &str = "This tab's privacy update is still running.";
const PRIVACY_CHANGED_TAB: &str =
    "The tab changed before its privacy update finished. Run /link private or /link public again.";

pub enum LinkCommand {
    List,
    Enabled(bool),
    Private(bool),
    Paused(bool),
    Pair(String),
}

impl LinkCommand {
    /// `None` asks for the status, which the tab already holds.
    pub(crate) fn parse(args: &str) -> Result<Option<Self>, &'static str> {
        match args.trim() {
            "" | "status" => Ok(None),
            "list" => Ok(Some(Self::List)),
            "on" => Ok(Some(Self::Enabled(true))),
            "off" => Ok(Some(Self::Enabled(false))),
            "private" => Ok(Some(Self::Private(true))),
            "public" => Ok(Some(Self::Private(false))),
            "pause" => Ok(Some(Self::Paused(true))),
            "resume" => Ok(Some(Self::Paused(false))),
            invitation
                if invitation.contains('#') && !invitation.chars().any(char::is_whitespace) =>
            {
                Ok(Some(Self::Pair(invitation.to_owned())))
            }
            _ => Err(LINK_USAGE),
        }
    }

    pub(crate) fn sensitive_input(line: &str) -> bool {
        let mut words = line.split_whitespace();
        words.next() == Some("/link") && words.any(|word| word.contains('#'))
    }
}

pub trait LinkControl: Send + Sync {
    fn status(&self) -> LinkStatus;
    fn set_enabled(&self, enabled: bool) -> Result<(), String>;
    fn set_paused(&self, paused: bool) -> Result<(), String>;
    /// Reads link storage; run off the UI executor.
    fn list(&self) -> Result<String, String>;
    /// Redeems an invitation; run off the UI executor and never log it.
    fn pair(&self, invitation: &str) -> Result<String, String>;
}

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
    pub fn link_updates(&self) -> impl Fn() -> bool + Send + 'static {
        let sender = self.sender.clone();
        move || sender.send(TabRequest::LinkChanged).is_ok()
    }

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
            sender: self.sender,
            adopter,
            control: None,
            updates: None,
        }
    }
}

pub struct LinkedTabs {
    pub(super) incoming: Receiver<TabRequest>,
    sender: Sender<TabRequest>,
    fork: ForkHandoff,
    adopter: Adopter,
    control: Option<Arc<dyn LinkControl>>,
    updates: Option<smol::Task<()>>,
}

impl LinkedTabs {
    pub fn with_controls(
        mut self,
        control: Arc<dyn LinkControl>,
        updates: impl Future<Output = ()> + Send + 'static,
    ) -> Self {
        self.control = Some(control);
        self.updates = Some(smol::spawn(updates));
        self
    }

    /// Whether a removal holds the worktree `cwd` is in.
    pub(super) fn being_removed(&self, cwd: &Path) -> bool {
        self.adopter.being_removed(cwd)
    }
}

pub(super) enum TabRequest {
    LinkChanged,
    LinkResult(CaudraId, Result<String, String>),
    PrivacyResult(CaudraId, bool, Result<(), String>),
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
    privacy_pending: Option<CaudraId>,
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
    fn request_link_private(&mut self, private: bool, linked: &LinkedTabs) -> Result<(), String> {
        if self.link.privacy_pending.is_some() {
            return Err(PRIVACY_PENDING.into());
        }
        let id = self.id();
        self.link.privacy_pending = Some(id);
        let lease = Arc::clone(&self.lease);
        let sender = linked.sender.clone();
        smol::spawn(async move {
            let result = smol::unblock(move || {
                lease
                    .set_private(private)
                    .map_err(|error| error.to_string())
            })
            .await;
            let _ = sender.send(TabRequest::PrivacyResult(id, private, result));
        })
        .detach();
        Ok(())
    }

    fn finish_link_private(
        &mut self,
        id: CaudraId,
        private: bool,
        result: Result<(), String>,
        ctx: &SpawnCtx,
        linked: &LinkedTabs,
    ) -> Result<String, String> {
        self.link.privacy_pending = None;
        result?;
        if self.id() != id {
            return Err(PRIVACY_CHANGED_TAB.into());
        }
        if private {
            self.presence = None;
        }
        self.sync_link(ctx, Some(linked));
        Ok(if private { PRIVATE_TAB } else { PUBLIC_TAB }.to_owned())
    }

    pub(super) fn withdraw_link(&mut self) {
        self.link.registration = None;
    }

    /// Withdraws ACP access for a removal of `worktree`, which each attached
    /// client hears as the reason the session closed.
    pub(super) fn vacate_link(&mut self, worktree: &Path) {
        if let Some(adoption) = self
            .link
            .registration
            .take()
            .and_then(|registration| registration.guard)
        {
            adoption.vacate(worktree);
        }
    }

    fn shared_session(&self, ctx: &SpawnCtx, fork: &ForkHandoff) -> AdoptedSession {
        AdoptedSession {
            control: self.handles.runtime_control(),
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
            mcp: self.mcp.handle.clone(),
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
        let Some(linked) = linked.filter(|_| !self.lease.is_private()) else {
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

    pub(super) fn link_command(&mut self, index: usize, command: LinkCommand) {
        let Some(linked) = &self.linked else {
            self.sessions[index].app.flash(LINK_UNAVAILABLE.into());
            return;
        };
        let Some(control) = linked.control.clone() else {
            self.sessions[index].app.flash(LINK_UNAVAILABLE.into());
            return;
        };
        let result = match command {
            LinkCommand::Enabled(enabled) => control
                .set_enabled(enabled)
                .map(|()| if enabled { LINK_ON } else { LINK_OFF }.to_owned()),
            LinkCommand::Paused(paused) => control
                .set_paused(paused)
                .map(|()| if paused { LINK_PAUSED } else { LINK_RESUMED }.to_owned()),
            LinkCommand::Private(private) => {
                if let Err(error) = self.sessions[index].request_link_private(private, linked) {
                    self.link_result(index, Err(error));
                }
                return;
            }
            LinkCommand::List | LinkCommand::Pair(_) => {
                let sender = linked.sender.clone();
                let id = self.sessions[index].id();
                smol::spawn(async move {
                    let result = smol::unblock(move || match command {
                        LinkCommand::Pair(invitation) => control.pair(&invitation),
                        _ => control.list(),
                    })
                    .await;
                    let _ = sender.send(TabRequest::LinkResult(id, result));
                })
                .detach();
                return;
            }
        };
        self.link_result(index, result);
        self.refresh_link_status();
    }

    fn link_result(&mut self, index: usize, result: Result<String, String>) {
        match result {
            Ok(text) => self.sessions[index]
                .app
                .main_chat()
                .push(DisplayMessage::new(DisplayRole::Notice, text)),
            Err(error) => self.sessions[index].app.flash(error),
        }
    }

    pub(super) fn refresh_link_status(&mut self) {
        let status = self
            .linked
            .as_ref()
            .and_then(|linked| linked.control.as_ref())
            .map(|control| control.status());
        for runtime in &mut self.sessions {
            let private = runtime.lease.is_private();
            runtime.app.set_link_status(
                status
                    .clone()
                    .map(|status| LinkStatus { private, ..status }),
            );
        }
    }

    pub(super) fn open_linked_tab(&mut self, request: TabRequest) {
        match request {
            TabRequest::LinkChanged => self.refresh_link_status(),
            TabRequest::LinkResult(id, result) => {
                if let Some(index) = self.sessions.iter().position(|runtime| runtime.id() == id) {
                    self.link_result(index, result);
                }
            }
            TabRequest::PrivacyResult(id, private, result) => {
                if let Some(index) = self
                    .sessions
                    .iter()
                    .position(|runtime| runtime.link.privacy_pending == Some(id))
                    && let Some(linked) = &self.linked
                {
                    let result = self.sessions[index]
                        .finish_link_private(id, private, result, &self.ctx, linked);
                    self.link_result(index, result);
                    self.refresh_link_status();
                }
            }
            TabRequest::Model(reply) => {
                let _ = reply.send(self.ctx.model_slot.load().model.clone());
            }
            TabRequest::Fork(request) => {
                let ForkRequest {
                    session,
                    adoption,
                    reply,
                } = *request;
                let (tab, warning) = linked_fork_tab(session);
                let fork = LinkedFork {
                    warning,
                    adoption,
                    reply,
                };
                self.open_tab(
                    tab,
                    OpenThen::LinkedFork(Box::new(fork)),
                    Vec::new(),
                    LoadingScreen::idle(),
                );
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

    /// Shares the tab a linked hub's fork opened, and tells the hub.
    pub(super) fn land_linked_fork(
        &mut self,
        mut runtime: SessionRuntime,
        fork: LinkedFork,
    ) -> Result<CaudraId, String> {
        if let Some(warning) = fork.warning {
            runtime.app.flash(warning);
        }
        let id = runtime.id();
        let shared = self.register_linked_tab(runtime, fork.adoption);
        let landed = shared.as_ref().map(|_| id).map_err(Clone::clone);
        let _ = fork.reply.send(shared);
        landed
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

/// A linked hub's fork, opening in a tab of its own: the hub hears once
/// it opens.
pub(super) struct LinkedFork {
    warning: Option<String>,
    adoption: Receiver<Adoption>,
    reply: Sender<Result<AdoptedSession, String>>,
}

impl LinkedFork {
    pub(super) fn refuse(self, error: String) {
        let _ = self.reply.send(Err(error));
    }
}

/// The tab a linked hub's fork opens in, with the warning it shows there.
fn linked_fork_tab(mut session: ForkedSession) -> (SessionTab, Option<String>) {
    if let Some(draft) = session.draft {
        install_fork_draft(&mut session.session, draft);
    }
    let tab = SessionTab {
        session: session.session,
        lease: session.lease,
        link_private: false,
        cursor: None,
        stopping: None,
    };
    (tab, session.warning)
}

impl SpawnCtx {
    #[cfg(test)]
    fn spawn_linked_fork(&self, session: ForkedSession) -> Result<SessionRuntime, String> {
        let (tab, warning) = linked_fork_tab(session);
        let mut runtime = self.spawn_runtime(tab, Vec::new(), LoadProgress::SILENT)?;
        if let Some(warning) = warning {
            runtime.app.flash(warning);
        }
        Ok(runtime)
    }

    /// Opens `new` in the directory and on the model the hub asked for, which
    /// the host admitted; neither depends on what this process uses now.
    fn spawn_linked_new(&self, new: NewSession) -> Result<SessionRuntime, NewSessionError> {
        if !new.request.mcp_servers.is_empty() || !new.request.additional_directories.is_empty() {
            return Err(NewSessionError::Failed(OWNER_CONTEXT.to_owned()));
        }
        let cwd = new
            .request
            .cwd
            .canonicalize()
            .map_err(|error| NewSessionError::Failed(error.to_string()))?;
        let spec = new.model.spec();
        let default = self.model_slot.load_full();
        let model = if spec == default.model.spec() {
            default
        } else {
            let (model, provider) = self.resolve_model(&spec).map_err(NewSessionError::Failed)?;
            Arc::new(ModelSlot {
                model,
                provider,
                home: None,
            })
        };
        let mut session = StoredSession::new(&spec, &cwd.to_string_lossy());
        session.id = new.session.id();
        session.meta.permission_mode = Some(new.permission_mode(self.permissions.mode()));
        let lease = SessionLease::acquire(&self.storage, session.id)
            .map_err(|error| NewSessionError::Failed(error.to_string()))?;
        self.spawn_runtime_on(
            SessionTab {
                session,
                lease: Arc::new(lease),
                link_private: false,
                cursor: None,
                stopping: None,
            },
            model,
            Vec::new(),
            LoadProgress::SILENT,
        )
        .map_err(NewSessionError::Failed)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use caudra_acp::{AcpHost, AcpParams, NewSession};
    use caudra_agent::session::control::{ControlReply, SessionCommand, Transition};
    use caudra_config::PermissionsConfig;
    use caudra_providers::{Message, Model};
    use caudra_storage::id::{CaudraId, SessionRef};
    use caudra_storage::sessions::{
        PermissionMode, SessionLease, hold_lease_catalog, private_sessions,
    };
    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        ForkRequest, LinkedTabs, PRIVACY_CHANGED_TAB, PRIVACY_PENDING, Registration, STOPPED,
        TabHandoff, TabRequest,
    };
    use crate::components::Action;
    use crate::event_loop::tests::{Landed, forked, idle_runtime_with_context};
    use crate::event_loop::{EventLoop, SessionRuntime, SpawnCtx};
    use crate::loading_screen::LoadProgress;
    use crate::test_host::ModelAccounts;
    use crate::{AppSession, SessionTab};

    const FORK_PROMPT: &str = "Fork this conversation";
    const OTHER_MODEL: &str = "openai/gpt-5-mini";
    const LINKED_TITLE: &str = "Named by a linked client";
    const REACHED_THE_TAB: &str = "a linked tab's controller must reach its runtime, not the tab";

    fn new_session(ctx: &SpawnCtx, cap: PermissionMode) -> NewSession {
        new_session_in(
            &ctx.permissions.project_cwd(),
            ctx.model_slot.load().model.clone(),
            cap,
        )
    }

    fn new_session_in(cwd: &Path, model: Model, cap: PermissionMode) -> NewSession {
        NewSession {
            session: SessionRef::generate(),
            request: serde_json::from_value(json!({"cwd": cwd, "mcpServers": []})).unwrap(),
            model,
            max_permission_mode: Some(cap),
        }
    }

    fn host(runtime: &SessionRuntime, ctx: &SpawnCtx) -> (AcpHost, LinkedTabs) {
        let host = AcpHost::without_discovery(
            AcpParams {
                model: runtime.app.state.model.clone(),
                timeouts: ctx.timeouts,
                thinking: Some(runtime.app.state.thinking.clone()),
                system_prompt_profile_override: None,
                permission_mode: None,
                model_policy: Arc::clone(&ctx.model_policy),
                runtime_resolver: Arc::new(|_, _| Err(STOPPED.to_owned())),
                accounts: Arc::new(ModelAccounts(runtime.app.state.model.clone())),
                stored_tools: Arc::default(),
            },
            runtime.app.storage.clone(),
        );
        let linked = TabHandoff::default().attach(host.adopter());
        (host, linked)
    }

    /// Forks the stored session `id` into a tab as a linked hub asks, which
    /// shares the tab and leaves the focus where it was.
    pub(in crate::event_loop) fn fork_for_hub(
        event_loop: &mut EventLoop<'_>,
        id: CaudraId,
    ) -> Landed {
        let (host, linked) = host(&event_loop.sessions[0], &event_loop.ctx);
        event_loop.linked = Some(linked);
        let (adopted, adoption) = flume::bounded(1);
        let (reply, replied) = flume::bounded(1);
        let session = forked(event_loop, id);
        let request = ForkRequest {
            session,
            adoption,
            reply,
        };
        event_loop.open_linked_tab(TabRequest::Fork(Box::new(request)));
        Box::new(move |event_loop| {
            let shared = replied.try_recv().unwrap().unwrap();
            assert_eq!(shared.resources.session.id(), id);
            assert_eq!(event_loop.sessions.len(), 2);
            assert_eq!(event_loop.focused, 0);
            for runtime in &mut event_loop.sessions {
                runtime.link.registration = None;
            }
            drop(adopted);
            smol::block_on(host.shutdown()).unwrap();
        })
    }

    /// Waits for the tab's adoption, which `sync_link` already holds when the
    /// host answered before it settled.
    async fn adopted(runtime: &mut SessionRuntime) {
        let registration = runtime.link.registration.as_mut().unwrap();
        if let Some(pending) = registration.pending.take() {
            registration.guard = Some(pending.recv_async().await.unwrap());
        }
        assert!(registration.guard.is_some());
    }

    async fn privacy_result(
        runtime: &mut SessionRuntime,
        ctx: &SpawnCtx,
        linked: &LinkedTabs,
    ) -> Result<String, String> {
        let TabRequest::PrivacyResult(id, private, result) =
            linked.incoming.recv_async().await.unwrap()
        else {
            panic!("expected privacy result");
        };
        runtime.finish_link_private(id, private, result, ctx, linked)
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
            runtime.lease.set_private(private).unwrap();
            runtime.sync_link(&ctx, private.then_some(&linked));
            assert!(host.sessions().await.is_empty());
            assert!(SessionLease::acquire(&ctx.storage, runtime.id()).is_err());
            assert!(!runtime.handles.control_rx.is_disconnected());
            host.shutdown().await.unwrap();
            runtime.handles.cancel();
        });
    }

    #[test]
    fn a_linked_tabs_controllers_reach_its_runtime() {
        smol::block_on(async {
            let (runtime, ctx) = idle_runtime_with_context();
            let (host, linked) = host(&runtime, &ctx);
            let shared = runtime.shared_session(&ctx, &linked.fork);
            let (reply, titled) = ControlReply::channel();

            shared
                .control
                .request(
                    SessionCommand::SetTitle {
                        title: LINKED_TITLE.into(),
                        reply,
                    }
                    .into(),
                )
                .unwrap();

            assert!(runtime.handles.control_rx.is_empty(), "{REACHED_THE_TAB}");
            titled.recv_async().await.unwrap().unwrap();
            drop(shared);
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
                        into: None,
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

    #[test]
    fn a_hub_opens_tabs_in_two_roots_each_on_the_model_it_asked_for() {
        let (parent, ctx) = idle_runtime_with_context();
        let default = ctx.model_slot.load().model.spec();
        let roots = [TempDir::new().unwrap(), TempDir::new().unwrap()];
        let models = [default.as_str(), OTHER_MODEL];

        let tabs: Vec<_> = roots
            .iter()
            .zip(models)
            .map(|(root, model)| {
                let new = new_session_in(
                    root.path(),
                    Model::from_spec(model).unwrap(),
                    PermissionMode::Auto,
                );
                ctx.spawn_linked_new(new).unwrap()
            })
            .collect();

        for ((tab, root), model) in tabs.iter().zip(&roots).zip(models) {
            let root = root.path().canonicalize().unwrap();
            assert_eq!(tab.app.permissions.project_cwd(), root);
            assert_eq!(Path::new(&tab.app.state.session.cwd), root);
            assert_eq!(tab.handles.model_slot.load().model.spec(), model);
            assert_eq!(tab.app.state.model.spec(), model);
        }
        assert!(!Arc::ptr_eq(&tabs[0].mcp, &tabs[1].mcp));
        assert_eq!(ctx.model_slot.load().model.spec(), default);
        for tab in tabs {
            tab.handles.cancel();
        }
        parent.handles.cancel();
    }

    /// `/cd` moves the process while a hub's request to open a tab is in
    /// flight: the tab still opens where the hub asked, on that directory's
    /// permissions and servers.
    #[test]
    fn a_cd_during_a_hub_creation_leaves_the_tab_where_the_hub_asked() {
        let (parent, mut ctx) = idle_runtime_with_context();
        let asked = ctx.permissions.project_cwd();
        let new = new_session(&ctx, PermissionMode::Auto);
        let moved_to = TempDir::new().unwrap();
        let moved_to = moved_to.path().canonicalize().unwrap();
        ctx.permissions
            .set_project_with_config(&moved_to, PermissionsConfig::default());
        ctx.mcp = ctx.mcp_for(&moved_to);

        let tab = ctx.spawn_linked_new(new).unwrap();

        assert_eq!(Path::new(&tab.app.state.session.cwd), asked);
        assert_eq!(tab.app.permissions.project_cwd(), asked);
        assert!(!Arc::ptr_eq(&tab.mcp, &ctx.mcp));
        assert!(Arc::ptr_eq(&tab.mcp, &parent.mcp));
        tab.handles.cancel();
        parent.handles.cancel();
    }

    #[test]
    fn a_transition_retains_the_registration_and_read_resources() {
        smol::block_on(Box::pin(async {
            let (mut runtime, ctx) = idle_runtime_with_context();
            let (host, linked) = host(&runtime, &ctx);
            runtime.sync_link(&ctx, Some(&linked));
            adopted(&mut runtime).await;
            let before = Arc::clone(&runtime.handles.answers);
            let resources = runtime.handles.read_resources.clone();
            runtime
                .control(
                    |reply| SessionCommand::Transition {
                        transition: Transition::Restore {
                            history: Vec::new(),
                            rewrite_generation: 0,
                            model: None,
                        },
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
            assert!(Arc::ptr_eq(&before, &runtime.handles.answers));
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

    #[test]
    fn a_private_tab_stays_private_through_respawn_then_can_be_shared_again() {
        smol::block_on(Box::pin(async {
            let (mut runtime, ctx) = idle_runtime_with_context();
            let (host, linked) = host(&runtime, &ctx);
            runtime.sync_link(&ctx, Some(&linked));
            adopted(&mut runtime).await;
            runtime.request_link_private(true, &linked).unwrap();
            privacy_result(&mut runtime, &ctx, &linked).await.unwrap();
            assert!(
                private_sessions(&ctx.storage)
                    .unwrap()
                    .contains(&runtime.id())
            );
            assert!(host.sessions().await.is_empty());
            runtime
                .control(
                    |reply| SessionCommand::Transition {
                        transition: Transition::Restore {
                            history: Vec::new(),
                            rewrite_generation: 0,
                            model: None,
                        },
                        reply,
                    },
                    &ctx,
                )
                .unwrap();
            runtime.sync_link(&ctx, Some(&linked));
            assert!(host.sessions().await.is_empty());
            runtime.request_link_private(false, &linked).unwrap();
            privacy_result(&mut runtime, &ctx, &linked).await.unwrap();
            assert!(private_sessions(&ctx.storage).unwrap().is_empty());
            adopted(&mut runtime).await;
            assert_eq!(host.sessions().await[0].id, runtime.id());
            assert!(SessionLease::acquire(&ctx.storage, runtime.id()).is_err());
            runtime.withdraw_link();
            host.shutdown().await.unwrap();
            runtime.handles.cancel();
        }));
    }

    #[test_case(false; "same_tab")]
    #[test_case(true; "tab_replaced_before_completion")]
    fn privacy_publication_serializes_commands_until_its_result_arrives(replaced: bool) {
        smol::block_on(async {
            let (mut runtime, ctx) = idle_runtime_with_context();
            let (host, linked) = host(&runtime, &ctx);
            runtime.request_link_private(true, &linked).unwrap();
            assert_eq!(
                runtime.request_link_private(false, &linked).unwrap_err(),
                PRIVACY_PENDING
            );
            if replaced {
                runtime.app.state.session_mut().id = SessionRef::generate().id();
            }
            let result = privacy_result(&mut runtime, &ctx, &linked).await;
            if replaced {
                assert_eq!(result.unwrap_err(), PRIVACY_CHANGED_TAB);
            } else {
                result.unwrap();
                assert!(runtime.lease.is_private());
            }
            assert!(runtime.link.privacy_pending.is_none());
            host.shutdown().await.unwrap();
            runtime.handles.cancel();
        });
    }

    /// Another process keeping the lease catalog through startup neither
    /// ends the TUI nor shares a private tab it restores.
    #[test]
    fn a_busy_lease_catalog_at_startup_keeps_a_private_tab_open_and_unserved() {
        smol::block_on(Box::pin(async {
            let (parent, ctx) = idle_runtime_with_context();
            let (host, linked) = host(&parent, &ctx);
            let current = &parent.app.state.session;
            let session = AppSession::new(&current.model, &current.cwd);
            // Kept here so a failed spawn cannot release the lease while
            // this thread still holds the catalog that release waits for.
            let lease =
                Arc::new(SessionLease::acquire_private(&ctx.storage, session.id, true).unwrap());
            let catalog = hold_lease_catalog(&ctx.storage).unwrap();

            let spawned = ctx.spawn_runtime(
                SessionTab {
                    session,
                    lease: Arc::clone(&lease),
                    link_private: true,
                    cursor: None,
                    stopping: None,
                },
                Vec::new(),
                LoadProgress::SILENT,
            );
            drop(catalog);
            let mut restored = spawned.unwrap();
            restored.sync_link(&ctx, Some(&linked));

            assert!(restored.link.registration.is_none());
            assert!(host.sessions().await.is_empty());
            assert!(
                private_sessions(&ctx.storage)
                    .unwrap()
                    .contains(&restored.id())
            );
            host.shutdown().await.unwrap();
            parent.handles.cancel();
            restored.handles.cancel();
        }));
    }

    #[test]
    fn failed_privacy_publication_does_not_withdraw_the_tab() {
        smol::block_on(async {
            let (mut runtime, ctx) = idle_runtime_with_context();
            let (host, linked) = host(&runtime, &ctx);
            runtime.sync_link(&ctx, Some(&linked));
            adopted(&mut runtime).await;
            let error = runtime
                .finish_link_private(runtime.id(), true, Err(STOPPED.into()), &ctx, &linked)
                .unwrap_err();
            assert_eq!(error, STOPPED);
            assert!(!runtime.lease.is_private());
            assert_eq!(host.sessions().await.len(), 1);
            runtime.withdraw_link();
            host.shutdown().await.unwrap();
            runtime.handles.cancel();
        });
    }

    /// The host can answer before `sync_link` settles, as when the UI thread
    /// is descheduled between spawning the adoption and settling it.
    #[test]
    fn an_adoption_answered_before_settling_is_held_without_a_flash() {
        smol::block_on(Box::pin(async {
            let (mut runtime, ctx) = idle_runtime_with_context();
            let (host, linked) = host(&runtime, &ctx);
            let (answered, adoption) = flume::bounded(1);
            answered
                .send(
                    host.adopt(runtime.shared_session(&ctx, &linked.fork))
                        .await
                        .unwrap(),
                )
                .unwrap();
            runtime.link.registration = Some(Registration::pending(runtime.id(), adoption));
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
            assert_eq!(runtime.app.status_bar.flash_text(), None);
            adopted(&mut runtime).await;
            assert_eq!(host.sessions().await[0].id, runtime.id());
            runtime.withdraw_link();
            host.shutdown().await.unwrap();
            runtime.handles.cancel();
        }));
    }

    #[test]
    fn a_replacement_session_inherits_live_lease_privacy() {
        smol::block_on(Box::pin(async {
            let (mut runtime, ctx) = idle_runtime_with_context();
            let (host, linked) = host(&runtime, &ctx);
            runtime.request_link_private(true, &linked).unwrap();
            privacy_result(&mut runtime, &ctx, &linked).await.unwrap();
            let previous = runtime.id();
            let Some(Action::NewSession(lease)) = runtime.app.reset_session().pop() else {
                panic!("expected a replacement session");
            };
            assert!(lease.is_private());
            runtime.start_new_session(lease, &ctx);
            assert_ne!(runtime.id(), previous);
            runtime.sync_link(&ctx, Some(&linked));
            assert!(host.sessions().await.is_empty());
            assert!(
                private_sessions(&ctx.storage)
                    .unwrap()
                    .contains(&runtime.id())
            );
            runtime.request_link_private(false, &linked).unwrap();
            privacy_result(&mut runtime, &ctx, &linked).await.unwrap();
            adopted(&mut runtime).await;
            assert_eq!(host.sessions().await[0].id, runtime.id());
            runtime.withdraw_link();
            host.shutdown().await.unwrap();
            runtime.handles.cancel();
        }));
    }

    /// What a hub's client of the terminal's shared tabs hears.
    #[cfg(unix)]
    mod hub_client {
        use std::os::unix::net::UnixStream;
        use std::sync::Arc;
        use std::time::Duration;

        use caudra_acp::AcpHost;
        use caudra_agent::AgentEvent;
        use caudra_storage::sessions::SessionLease;
        use futures_lite::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
        use futures_lite::{StreamExt, future};
        use serde_json::{Value, json};
        use smol::{Async, Timer};

        use super::{adopted, host, privacy_result};
        use crate::event_loop::tests::idle_runtime_with_context;
        use crate::event_loop::{SessionRuntime, SpawnCtx};
        use crate::loading_screen::LoadProgress;
        use crate::{AppSession, SessionTab};

        const INITIALIZE: u64 = 1;
        const LOAD: u64 = 2;
        const ASK: u64 = 3;
        const LIST: u64 = 4;
        const CANCEL: u64 = 5;
        const MAX_LINE: usize = 1024 * 1024;
        const QUESTION: &str = "which database did we pick?";
        const AFTER_PRIVATE: &str = "written after the tab went private";
        const BTW_ASK: &str = "_caudra/btw/ask";
        const BTW_STARTED: &str = "_caudra/btw/started";
        const BTW_CANCEL: &str = "_caudra/btw/cancel";
        const BTW_ENDED: &str = "_caudra/btw/ended";
        const SESSION_CLOSED: &str = "_caudra/session/closed";
        const DEADLINE: Duration = Duration::from_secs(30);
        const UNHEARD: &str = "the hub client never heard the frame it waited for";

        struct HubClient {
            output: Async<UnixStream>,
            input: Lines<BufReader<Async<UnixStream>>>,
            frames: Vec<Value>,
        }

        impl HubClient {
            /// A client of `host` that loaded `runtime`'s tab.
            async fn attached(
                host: &AcpHost,
                runtime: &mut SessionRuntime,
                ctx: &SpawnCtx,
            ) -> Self {
                let (client, server) = UnixStream::pair().unwrap();
                host.connect(
                    BufReader::new(Async::new(server.try_clone().unwrap()).unwrap()),
                    Async::new(server).unwrap(),
                    MAX_LINE,
                );
                let mut hub = Self {
                    output: Async::new(client.try_clone().unwrap()).unwrap(),
                    input: BufReader::new(Async::new(client).unwrap()).lines(),
                    frames: Vec::new(),
                };
                for request in [
                    json!({"id": INITIALIZE, "method": "initialize", "params": {"protocolVersion": 1, "clientCapabilities": {}}}),
                    json!({"id": LOAD, "method": "session/load", "params": {"sessionId": runtime.id(), "cwd": runtime.app.state.session.cwd, "mcpServers": []}}),
                ] {
                    let response = hub.request(request, runtime, ctx).await;
                    assert!(response.get("error").is_none(), "{response}");
                }
                hub
            }

            /// Sends `request` and returns its response.
            async fn request(
                &mut self,
                request: Value,
                runtime: &mut SessionRuntime,
                ctx: &SpawnCtx,
            ) -> Value {
                let line = format!("{request}\n");
                self.output.write_all(line.as_bytes()).await.unwrap();
                self.until(runtime, ctx, |frame| frame["id"] == request["id"])
                    .await
            }

            /// Reads frames until one `done` takes, answering what `runtime`
            /// is asked meanwhile.
            async fn until(
                &mut self,
                runtime: &mut SessionRuntime,
                ctx: &SpawnCtx,
                done: impl Fn(&Value) -> bool,
            ) -> Value {
                future::race(
                    async {
                        loop {
                            let line = self.input.next().await.unwrap().unwrap();
                            let frame: Value = serde_json::from_str(&line).unwrap();
                            self.frames.push(frame.clone());
                            if done(&frame) {
                                return frame;
                            }
                        }
                    },
                    future::race(
                        async {
                            loop {
                                let request =
                                    runtime.handles.control_rx.recv_async().await.unwrap();
                                runtime.apply_control(request, ctx);
                            }
                        },
                        async {
                            Timer::after(DEADLINE).await;
                            panic!("{UNHEARD}");
                        },
                    ),
                )
                .await
            }
        }

        /// A side question asked in a private tab reaches no hub client, not
        /// even one watching a shared tab of the same terminal, and no hub
        /// client can ask one there.
        #[test]
        fn a_private_tabs_side_question_reaches_no_hub_client() {
            smol::block_on(Box::pin(async {
                let (mut shared, ctx) = idle_runtime_with_context();
                let (host, linked) = host(&shared, &ctx);
                shared.sync_link(&ctx, Some(&linked));
                adopted(&mut shared).await;
                let current = &shared.app.state.session;
                let session = AppSession::new(&current.model, &current.cwd);
                let lease = SessionLease::acquire_private(&ctx.storage, session.id, true).unwrap();
                let mut private = ctx
                    .spawn_runtime(
                        SessionTab {
                            session,
                            lease: Arc::new(lease),
                            link_private: true,
                            cursor: None,
                            stopping: None,
                        },
                        Vec::new(),
                        LoadProgress::SILENT,
                    )
                    .unwrap();
                private.sync_link(&ctx, Some(&linked));
                assert!(private.link.registration.is_none());
                let mut client = HubClient::attached(&host, &mut shared, &ctx).await;
                let ask = json!({"id": ASK, "method": BTW_ASK, "params": {"sessionId": private.id(), "question": QUESTION}});
                let refused = client.request(ask, &mut shared, &ctx).await;
                assert!(refused.get("error").is_some(), "{refused}");

                for runtime in [&mut private, &mut shared] {
                    runtime.app.start_btw(QUESTION.into());
                    assert!(runtime.app.btw.is_running());
                }
                let started = client
                    .until(&mut shared, &ctx, |frame| frame["method"] == BTW_STARTED)
                    .await;
                assert_eq!(started["params"]["sessionId"], json!(shared.id()));
                let private_id = json!(private.id());
                assert!(
                    client
                        .frames
                        .iter()
                        .all(|frame| frame["params"]["sessionId"] != private_id),
                    "{:#?}",
                    client.frames
                );

                shared.withdraw_link();
                host.shutdown().await.unwrap();
                shared.handles.cancel();
                private.handles.cancel();
            }));
        }

        /// Making a tab private tells its attached clients it closed, and
        /// nothing its session publishes after, a side question or anything
        /// else, reaches them.
        #[test]
        fn a_tab_made_private_tells_its_clients_it_closed_and_nothing_after() {
            smol::block_on(Box::pin(async {
                let (mut runtime, ctx) = idle_runtime_with_context();
                let (host, linked) = host(&runtime, &ctx);
                runtime.sync_link(&ctx, Some(&linked));
                adopted(&mut runtime).await;
                let mut client = HubClient::attached(&host, &mut runtime, &ctx).await;
                // A client that controlled the tab holds its withdrawal until
                // the tab answers, so the session's events still flow.
                let ask = json!({"id": ASK, "method": BTW_ASK, "params": {"sessionId": runtime.id(), "question": QUESTION}});
                let run_id =
                    client.request(ask, &mut runtime, &ctx).await["result"]["runId"].clone();
                let cancel = json!({"id": CANCEL, "method": BTW_CANCEL, "params": {"sessionId": runtime.id(), "runId": run_id}});
                client.request(cancel, &mut runtime, &ctx).await;
                let ended = |frame: &Value| frame["method"] == BTW_ENDED;
                if !client.frames.iter().any(ended) {
                    client.until(&mut runtime, &ctx, ended).await;
                }

                runtime.request_link_private(true, &linked).unwrap();
                privacy_result(&mut runtime, &ctx, &linked).await.unwrap();
                runtime.app.start_btw(QUESTION.into());
                assert!(runtime.app.btw.is_running());
                runtime
                    .app
                    .restore_event_tx
                    .as_ref()
                    .unwrap()
                    .send(AgentEvent::TextDelta {
                        text: AFTER_PRIVATE.into(),
                    })
                    .unwrap();
                let list = json!({"id": LIST, "method": "session/list", "params": {}});
                let listed = client.request(list, &mut runtime, &ctx).await;

                let closed = client
                    .frames
                    .iter()
                    .position(|frame| frame["method"] == SESSION_CLOSED)
                    .unwrap();
                assert_eq!(
                    client.frames[closed]["params"]["sessionId"],
                    json!(runtime.id())
                );
                assert_eq!(
                    client.frames[closed + 1..],
                    [listed],
                    "{:#?}",
                    client.frames
                );

                host.shutdown().await.unwrap();
                runtime.handles.cancel();
            }));
        }
    }
}
