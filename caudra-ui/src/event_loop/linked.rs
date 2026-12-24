use std::future::Future;
use std::path::Path;
use std::sync::Arc;

use caudra_acp::{NewSession, NewSessionError, Publication, Publisher, TabChannel, TabOpen};
use caudra_agent::StoredSession;
use caudra_agent::session::control::{ControlError, ControlReply, ForkedSession, SessionCommand};
use caudra_providers::Model;
use caudra_storage::id::SessionId;
use caudra_storage::sessions::SessionLease;
use flume::{Receiver, Sender, TryRecvError};
use futures_lite::future::Boxed;

use super::host_lua::AdoptedFork;
use super::{EventLoop, OpenThen, SessionRuntime, SpawnCtx, enter_space, install_fork_draft};
use crate::SessionTab;
use crate::agent::ModelSlot;
use crate::components::link_modal::{LINK_UNAVAILABLE, LinkStatus, PRIVATE_TAB};
use crate::components::{DisplayMessage, DisplayRole};
use crate::loading_screen::{LoadProgress, LoadingScreen};

const STOPPED: &str = "The TUI stopped before opening the requested tab";
const PUBLISH_FAILED: &str = "The tab could not be shared with linked hubs";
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
    fn phone_qr(&self) -> Option<String> {
        None
    }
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

    /// What the host asks of these tabs: the model a client's new session opens on, and a tab
    /// for each session a client creates or forks, answered once the tab published it.
    pub fn channel(&self) -> TabChannel {
        let model_sender = self.sender.clone();
        let open_sender = self.sender.clone();
        TabChannel {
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
            open: Arc::new(move |open| {
                let sender = open_sender.clone();
                Box::pin(async move {
                    let stopped = || NewSessionError::Failed(STOPPED.to_owned());
                    let (answer, answered) = flume::bounded(1);
                    sender
                        .send(TabRequest::Open(open, answer))
                        .map_err(|_| stopped())?;
                    answered.recv_async().await.map_err(|_| stopped())?
                })
            }),
        }
    }

    pub fn attach(self, publisher: Publisher) -> LinkedTabs {
        LinkedTabs {
            incoming: self.receiver,
            sender: self.sender,
            publisher,
            control: None,
            updates: None,
        }
    }
}

pub struct LinkedTabs {
    pub(super) incoming: Receiver<TabRequest>,
    sender: Sender<TabRequest>,
    publisher: Publisher,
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
        self.publisher.being_removed(cwd)
    }
}

/// Where the host hears which session the tab a client asked for runs, once published.
type TabAnswer = Sender<Result<SessionId, NewSessionError>>;

pub(super) enum TabRequest {
    PhoneCode(SessionId, Option<String>),
    LinkChanged,
    LinkResult(SessionId, Result<String, String>),
    PrivacyResult(SessionId, bool, Result<(), String>),
    Model(Sender<Model>),
    Open(TabOpen, TabAnswer),
}

#[derive(Default)]
pub(super) struct TabLink {
    privacy_pending: Option<SessionId>,
    registration: Option<Registration>,
}

struct Registration {
    id: SessionId,
    pending: Option<Receiver<Publication>>,
    guard: Option<Publication>,
}

impl Registration {
    fn pending(id: SessionId, receiver: Receiver<Publication>) -> Self {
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
            Ok(publication) => {
                self.guard = Some(publication);
                self.pending = None;
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.pending = None;
                return Err(PUBLISH_FAILED.to_owned());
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
        let sender = linked.sender.clone();
        let setting: Boxed<Result<(), String>> = match self.handles.host_privacy() {
            Some(host) => {
                let (reply, answer) = ControlReply::channel();
                let asked = host.request(SessionCommand::SetPrivate { private, reply }.into());
                Box::pin(async move {
                    let answered = match asked {
                        Ok(()) => answer
                            .recv_async()
                            .await
                            .unwrap_or(Err(ControlError::Closed)),
                        Err(error) => Err(error),
                    };
                    answered.map_err(|error| error.to_string())
                })
            }
            None => {
                let lease = Arc::clone(&self.lease);
                Box::pin(smol::unblock(move || {
                    lease
                        .set_private(private)
                        .map_err(|error| error.to_string())
                }))
            }
        };
        smol::spawn(async move {
            let result = setting.await;
            let _ = sender.send(TabRequest::PrivacyResult(id, private, result));
        })
        .detach();
        Ok(())
    }

    fn finish_link_private(
        &mut self,
        id: SessionId,
        private: bool,
        result: Result<(), String>,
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
        self.sync_link(Some(linked));
        Ok(if private { PRIVATE_TAB } else { PUBLIC_TAB }.to_owned())
    }

    pub(super) fn withdraw_link(&mut self) {
        self.link.registration = None;
    }

    /// Withdraws ACP access for a removal of `worktree`, which each attached
    /// client hears as the reason the session closed.
    pub(super) fn vacate_link(&mut self, worktree: &Path) {
        if let Some(publication) = self
            .link
            .registration
            .take()
            .and_then(|registration| registration.guard)
        {
            publication.vacate(worktree);
        }
    }

    /// Shows the tab's session to the host's clients, and tells `answer`, once it did, which
    /// session the tab runs. A tab joined to a session its host serves shows it already.
    fn publish(&mut self, linked: &LinkedTabs, answer: Option<TabAnswer>) {
        let id = self.id();
        if self.handles.host_privacy().is_some() {
            if let Some(answer) = answer {
                let _ = answer.send(Ok(id));
            }
            return;
        }
        let publishing = linked.publisher.publish(id, self.app.agent_mode());
        let (sender, receiver) = flume::bounded(1);
        self.link.registration = Some(Registration::pending(id, receiver));
        smol::spawn(async move {
            let published = match publishing.await {
                Ok(publication) => sender.send(publication).map_err(|_| STOPPED.to_owned()),
                Err(error) => Err(error.to_string()),
            };
            if let Some(answer) = answer {
                let _ = answer.send(published.map(|()| id).map_err(NewSessionError::Failed));
            }
        })
        .detach();
    }

    pub(super) fn sync_link(&mut self, linked: Option<&LinkedTabs>) {
        let Some(linked) = linked.filter(|_| {
            !self.lease.is_private()
                && self.remote.is_none()
                && self.handles.host_privacy().is_none()
        }) else {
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
            self.publish(linked, None);
        }
        let Some(registration) = &mut self.link.registration else {
            return;
        };
        if let Err(error) = registration.settle() {
            self.app.flash(error);
        }
        if let Some(publication) = &mut registration.guard {
            publication.follow_mode(self.app.agent_mode());
        }
    }
}

impl EventLoop<'_> {
    pub(super) fn pair_phone(&mut self, index: usize) {
        let Some((control, sender)) = self
            .linked
            .as_ref()
            .and_then(|linked| Some((linked.control.clone()?, linked.sender.clone())))
        else {
            self.sessions[index].app.finish_phone_pairing(None);
            return;
        };
        let id = self.sessions[index].id();
        smol::spawn(async move {
            let code = smol::unblock(move || control.phone_qr()).await;
            let _ = sender.send(TabRequest::PhoneCode(id, code));
        })
        .detach();
    }
    pub(super) fn sync_linked_tabs(&mut self) {
        for runtime in &mut self.sessions {
            runtime.sync_link(self.linked.as_ref());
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
            TabRequest::PhoneCode(id, code) => {
                if let Some(runtime) = self.sessions.iter_mut().find(|runtime| runtime.id() == id) {
                    runtime.app.finish_phone_pairing(code);
                }
            }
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
                    let result =
                        self.sessions[index].finish_link_private(id, private, result, linked);
                    self.link_result(index, result);
                    self.refresh_link_status();
                }
            }
            TabRequest::Model(reply) => {
                let _ = reply.send(self.ctx.model_slot.load().model.clone());
            }
            TabRequest::Open(TabOpen::Fork(session), answer) => {
                let (tab, warning) = linked_fork_tab(*session);
                self.open_tab(
                    tab,
                    OpenThen::LinkedFork(Box::new(LinkedFork { warning, answer })),
                    Vec::new(),
                    LoadingScreen::idle(),
                );
            }
            TabRequest::Open(TabOpen::New(session), answer) => {
                match self.ctx.spawn_linked_new(*session) {
                    Ok(runtime) => {
                        let _ = self.publish_linked_tab(runtime, answer);
                    }
                    Err(error) => {
                        let _ = answer.send(Err(error));
                    }
                }
            }
        }
    }

    /// Shares the tab a linked hub's fork opened, and tells the hub once it did.
    pub(super) fn land_linked_fork(
        &mut self,
        mut runtime: SessionRuntime,
        fork: LinkedFork,
    ) -> Result<SessionId, String> {
        if let Some(warning) = fork.warning {
            runtime.app.flash(warning);
        }
        self.publish_linked_tab(runtime, fork.answer)
    }

    /// Puts the tab of a fork a controller across a link asked for beside the others. `adopted`
    /// hears its session once the hubs can reach it, or at once when they never will.
    pub(super) fn place_adopted_fork(
        &mut self,
        mut runtime: SessionRuntime,
        adopted: AdoptedFork,
    ) -> usize {
        match &self.linked {
            Some(linked) if !runtime.lease.is_private() => {
                let (answer, answered) = flume::bounded(1);
                runtime.publish(linked, Some(answer));
                smol::spawn(async move {
                    let published = answered
                        .recv_async()
                        .await
                        .unwrap_or_else(|_| Err(NewSessionError::Failed(STOPPED.to_owned())));
                    let _ = adopted.send(published.map_err(|error| error.to_string()));
                })
                .detach();
            }
            _ => {
                let _ = adopted.send(Ok(runtime.id()));
            }
        }
        self.push_runtime(runtime)
    }

    /// Puts the tab a linked hub asked for beside the others and publishes its session, which
    /// `answer` hears once it did.
    fn publish_linked_tab(
        &mut self,
        mut runtime: SessionRuntime,
        answer: TabAnswer,
    ) -> Result<SessionId, String> {
        let Some(linked) = &self.linked else {
            let _ = answer.send(Err(NewSessionError::Failed(STOPPED.to_owned())));
            return Err(STOPPED.to_owned());
        };
        let id = runtime.id();
        runtime.publish(linked, Some(answer));
        self.push_runtime(runtime);
        Ok(id)
    }
}

/// A linked hub's fork, opening in a tab of its own: the hub hears once
/// it opens.
pub(super) struct LinkedFork {
    warning: Option<String>,
    answer: TabAnswer,
}

impl LinkedFork {
    pub(super) fn refuse(self, error: String) {
        let _ = self.answer.send(Err(NewSessionError::Failed(error)));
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
        let mut runtime = self.spawn_runtime(tab, LoadProgress::SILENT)?;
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
        let mut session = StoredSession::new(&spec, &cwd.to_string_lossy());
        session.id = new.session.id();
        session.set_space(Some(new.space));
        let space = enter_space(&self.storage, &mut session).map_err(NewSessionError::Failed)?;
        let default = self.model_slot.load_full();
        let model = if spec == default.model.spec() {
            default
        } else {
            let (model, provider) = self
                .resolve_model(&spec, &self.model_policy.within(&space))
                .map_err(NewSessionError::Failed)?;
            Arc::new(ModelSlot {
                model,
                provider,
                home: None,
            })
        };
        session.meta.permission_mode = Some(new.permission_mode(self.starting_mode(&space)));
        session.meta.mode = new.mode;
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
            LoadProgress::SILENT,
        )
        .map_err(NewSessionError::Failed)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::path::Path;
    use std::sync::Arc;
    use std::time::Duration;

    #[cfg(unix)]
    use caudra_acp::native::CHANGE_PRIVACY;
    use caudra_acp::{AcpHost, NewSession, PublishError, TabChannel, TabOpen};
    use caudra_agent::AgentMode;
    use caudra_agent::session::control::{SessionCommand, Transition};
    use caudra_config::PermissionsConfig;
    use caudra_providers::{Message, Model};
    use caudra_storage::id::{SessionId, SessionRef};
    use caudra_storage::sessions::{
        PermissionMode, SessionDatabase, SessionLease, StoredMode, hold_lease_catalog,
        private_sessions,
    };
    use caudra_storage::spaces::limits::Limits;
    use caudra_storage::spaces::{ALL_SPACES, GENERAL, NewSpace};
    use flume::Sender;
    use futures_lite::future;
    use serde_json::json;
    use smol::Timer;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        LinkedTabs, PRIVACY_CHANGED_TAB, PRIVACY_PENDING, Registration, STOPPED, TabHandoff,
        TabRequest,
    };
    use crate::app::Mode;
    use crate::components::Action;
    use crate::event_loop::config_reload::tests::tab_roots_only;
    use crate::event_loop::host_lua::{ForkAdoption, HostAsk};
    use crate::event_loop::tests::{
        drive_while, forked, holds_a_key, idle_runtime_configured, idle_runtime_with_context,
        quiet_event_loop, undrawn_terminal,
    };
    use crate::event_loop::{SessionAddress, SessionRuntime, SpawnCtx, Wake};
    use crate::loading_screen::LoadProgress;
    use crate::test_host;
    use crate::{AppSession, SessionTab};

    const FORK_PROMPT: &str = "Fork this conversation";
    const OTHER_MODEL: &str = "openai/gpt-5-mini";
    const OPENAI_KEY_ENV: &str = "OPENAI_API_KEY";
    const TWO_ROOTS_TEST: &str =
        "event_loop::linked::tests::a_hub_opens_tabs_in_two_roots_each_on_the_model_it_asked_for";
    const DEADLINE: Duration = Duration::from_secs(30);
    const UNANSWERED: &str = "the tab a hub asked for was never published";
    const NEVER_CAME: &str = "what the test waited for never came";
    const STILL_RUNNING: &str = "the test's host outlived the test";
    const ANSWERED_BEFORE_SERVED: &str = "the fork answered before its tab opened";
    const OPEN_REFUSED: &str = "the host refused to open the fork";
    const REMOTE_NODE: &str = "another-node";
    const OTHER_SPACE: &str = "Client";
    const ACTOR: &str = "test";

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
            space: GENERAL,
            model,
            mode: None,
            max_permission_mode: Some(cap),
        }
    }

    /// A host serving a TUI's tabs as its embedded host does, the tabs linked to it, and the
    /// channel its clients' new sessions and forks reach the tabs through.
    pub(in crate::event_loop) struct Served {
        pub(in crate::event_loop) host: Arc<AcpHost>,
        pub(in crate::event_loop) linked: LinkedTabs,
        channel: TabChannel,
    }

    impl Served {
        /// Opens `ctx`'s tabs on a host serving them.
        pub(in crate::event_loop) fn on(ctx: &mut SpawnCtx) -> Self {
            let handoff = TabHandoff::default();
            let channel = handoff.channel();
            let host = test_host::tab_host(
                ctx.storage.clone(),
                ctx.model_slot.load().model.clone(),
                channel.clone(),
            );
            ctx.opener = test_host::opener_on(&host);
            Self {
                linked: handoff.attach(host.publisher()),
                host,
                channel,
            }
        }

        /// As [`Self::on`], the host's answer to each tab's publication held until `release`
        /// drops.
        fn held(ctx: &mut SpawnCtx) -> (Self, Sender<()>) {
            let mut served = Self::on(ctx);
            let (publisher, release) = served.linked.publisher.held();
            served.linked.publisher = publisher;
            (served, release)
        }

        pub(in crate::event_loop) async fn shut_down(self) {
            Self::stop(self.host).await;
        }

        /// Shuts `host` down once nothing else holds it.
        pub(super) async fn stop(host: Arc<AcpHost>) {
            Arc::into_inner(host)
                .expect(STILL_RUNNING)
                .shutdown()
                .await
                .unwrap();
        }
    }

    /// An idle tab whose session runs in a slot of a host serving the TUI's tabs.
    fn served_runtime() -> (SessionRuntime, SpawnCtx, Served) {
        let mut served = None;
        let (runtime, ctx) = idle_runtime_configured(|ctx| served = Some(Served::on(ctx)));
        (runtime, ctx, served.unwrap())
    }

    /// The sessions `host` shows its clients, in a fixed order.
    pub(in crate::event_loop) async fn served_ids(host: &AcpHost) -> Vec<SessionId> {
        let mut ids: Vec<_> = host
            .sessions()
            .await
            .into_iter()
            .map(|open| open.id)
            .collect();
        ids.sort_unstable();
        ids
    }

    /// Waits, at most [`DEADLINE`], for `waited`.
    async fn within<T>(waited: impl Future<Output = T>) -> T {
        future::or(waited, async {
            Timer::after(DEADLINE).await;
            panic!("{NEVER_CAME} within {DEADLINE:?}");
        })
        .await
    }

    /// Where the tab of a fork asked across a link opens.
    enum ForkTab {
        Served,
        Elsewhere,
        Nowhere,
    }

    /// A fork a controller across a link asks of a linked tab answers once the hubs serve its
    /// tab, so the controller can open it at once, and one they never serve answers why.
    #[test_case(ForkTab::Served; "served")]
    #[test_case(ForkTab::Elsewhere; "never_served")]
    #[test_case(ForkTab::Nowhere; "never_opened")]
    fn a_fork_asked_across_a_link_answers_once_the_hubs_serve_it(tab: ForkTab) {
        let (runtime, mut ctx) = idle_runtime_with_context();
        let (served, release) = Served::held(&mut ctx);
        let model = ctx.model_slot.load().model.clone();
        match tab {
            ForkTab::Served => {}
            ForkTab::Elsewhere => {
                ctx.opener = test_host::opener(ctx.storage.clone(), model.clone());
            }
            ForkTab::Nowhere => {
                ctx.opener = Arc::new(|_, _| Box::pin(async { Err(OPEN_REFUSED.to_owned()) }));
            }
        }
        let cwd = runtime.app.state.session.cwd.clone();
        let stored = AppSession::new(&model.spec(), &cwd);
        let id = stored.id;
        ctx.storage_writer.save_sync(Arc::new(stored)).unwrap();
        let reload = tab_roots_only(Path::new(&cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);
        event_loop.linked = Some(served.linked);
        let (reply, replied) = flume::bounded(1);
        let adoption = ForkAdoption {
            session: event_loop.sessions[0].id(),
            fork: forked(&event_loop, id),
            reply,
        };

        event_loop
            .handle_wake(Wake::HostAsk(HostAsk::Fork(Box::new(adoption))))
            .unwrap();
        if !matches!(tab, ForkTab::Nowhere) {
            assert!(replied.is_empty(), "{ANSWERED_BEFORE_SERVED}");
        }
        drop(release);
        drive_while(&mut event_loop, |_| replied.is_empty());

        let answered = replied.recv().unwrap();
        let hosted = smol::block_on(served.host.sessions());
        match tab {
            ForkTab::Served => {
                assert_eq!(answered, Ok(id));
                assert!(hosted.iter().any(|open| open.id == id), "{UNANSWERED}");
            }
            ForkTab::Elsewhere => {
                assert_eq!(answered, Err(PublishError::NotHosted.to_string()));
            }
            ForkTab::Nowhere => {
                let refused = answered.unwrap_err();
                assert!(refused.contains(OPEN_REFUSED), "{refused}");
            }
        }
        for runtime in &mut event_loop.sessions {
            runtime.link.registration = None;
        }
        smol::block_on(Served::stop(served.host));
    }

    /// Waits for the tab's publication, which `sync_link` already holds when the
    /// host answered before it settled. A tab joined to a session its host serves holds none:
    /// the host served the session before the tab joined it.
    pub(in crate::event_loop) async fn published(runtime: &mut SessionRuntime) {
        if runtime.handles.host_privacy().is_some() {
            assert!(runtime.link.registration.is_none());
            return;
        }
        let registration = runtime.link.registration.as_mut().unwrap();
        if let Some(pending) = registration.pending.take() {
            registration.guard = Some(within(pending.recv_async()).await.unwrap());
        }
        assert!(registration.guard.is_some());
    }

    async fn privacy_result(
        runtime: &mut SessionRuntime,
        linked: &LinkedTabs,
    ) -> Result<String, String> {
        let TabRequest::PrivacyResult(id, private, result) =
            linked.incoming.recv_async().await.unwrap()
        else {
            panic!("expected privacy result");
        };
        runtime.finish_link_private(id, private, result, linked)
    }

    /// The tab a hub's `open` asked for, opened as the event loop opens it with `open`.
    async fn hub_tab(
        served: &Served,
        open: TabOpen,
        spawn: impl FnOnce(TabOpen) -> SessionRuntime,
    ) -> (SessionRuntime, SessionId) {
        let opening = smol::spawn((served.channel.open)(open));
        let child = hub_tab_opened(served, spawn).await;
        (child, within(opening).await.unwrap())
    }

    /// Opens the tab a hub client asked `served`'s host for with `spawn`, as the event loop
    /// opens it, and publishes its session, which answers the host.
    pub(in crate::event_loop) async fn hub_tab_opened(
        served: &Served,
        spawn: impl FnOnce(TabOpen) -> SessionRuntime,
    ) -> SessionRuntime {
        let TabRequest::Open(open, answer) =
            within(served.linked.incoming.recv_async()).await.unwrap()
        else {
            panic!("expected a hub's tab");
        };
        let mut child = spawn(open);
        child.publish(&served.linked, Some(answer));
        published(&mut child).await;
        child
    }

    #[test_case(false; "close_exposure")]
    #[test_case(true; "private_tab")]
    fn withdrawing_a_tab_leaves_its_native_lease_and_runtime_owned(private: bool) {
        smol::block_on(async {
            let (mut runtime, ctx, served) = served_runtime();
            runtime.sync_link(Some(&served.linked));
            published(&mut runtime).await;
            assert_eq!(served.host.sessions().await.len(), 1);
            if private {
                runtime.request_link_private(true, &served.linked).unwrap();
                privacy_result(&mut runtime, &served.linked).await.unwrap();
            } else {
                runtime.sync_link(None);
            }
            assert!(served.host.sessions().await.is_empty());
            assert!(SessionLease::acquire(&ctx.storage, runtime.id()).is_err());
            served.shut_down().await;
            runtime.handles.cancel();
        });
    }

    /// A tab opening its session again, as a profile or directory switch does, waits until the
    /// slot it retires has closed, so the host opens it again and it is published again.
    #[test]
    fn a_tab_reopening_its_session_waits_for_the_retired_slot() {
        smol::block_on(Box::pin(async {
            let (mut runtime, ctx, served) = served_runtime();
            runtime.sync_link(Some(&served.linked));
            published(&mut runtime).await;

            let reopened = runtime.open_session(&ctx);
            runtime.sync_link(Some(&served.linked));
            published(&mut runtime).await;

            assert!(reopened.is_ok(), "{:?}", reopened.err());
            assert_eq!(served.host.sessions().await[0].id, runtime.id());
            runtime.withdraw_link();
            served.shut_down().await;
            runtime.handles.cancel();
        }));
    }

    /// Closing a tab stops its session and the slot it ran in, as before any hub saw it.
    #[test]
    fn closing_a_tab_stops_its_session_and_its_slot() {
        smol::block_on(Box::pin(async {
            let (mut runtime, _ctx, served) = served_runtime();
            runtime.sync_link(Some(&served.linked));
            published(&mut runtime).await;
            let id = runtime.id();

            runtime.withdraw_link();
            let (closing, _fence, events) = runtime.handles.into_task_and_events();
            within(closing).await;
            let republished = served.host.publisher().publish(id, AgentMode::Build).await;

            assert!(events.is_disconnected());
            assert_eq!(republished.err(), Some(PublishError::NotHosted));
            served.shut_down().await;
        }));
    }

    #[test]
    fn native_fork_handoff_retains_both_tabs_and_the_childs_publication() {
        smol::block_on(Box::pin(async {
            let (mut parent, ctx, served) = served_runtime();
            parent.app.shared_history = None;
            parent
                .app
                .state
                .session_mut()
                .replace_messages(crate::history_items(&[Message::user(FORK_PROMPT.into())]));
            parent.sync_link(Some(&served.linked));
            published(&mut parent).await;
            let fork = parent
                .control(
                    |reply| SessionCommand::Fork {
                        at: None,
                        into: None,
                        reply,
                    },
                    &ctx,
                )
                .unwrap();
            let child_id = fork.session.id;
            let (mut child, opened) = hub_tab(&served, TabOpen::Fork(Box::new(fork)), |open| {
                let TabOpen::Fork(session) = open else {
                    panic!("expected a fork");
                };
                ctx.spawn_linked_fork(*session).unwrap()
            })
            .await;
            assert_eq!(opened, child_id);
            assert_eq!(served.host.sessions().await.len(), 2);
            parent.link.registration = None;
            let sessions = served.host.sessions().await;
            assert_eq!(sessions.len(), 1);
            assert_eq!(sessions[0].id, child_id);
            child.link.registration = None;
            served.shut_down().await;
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
            let (parent, ctx, served) = served_runtime();
            let mut hosted = served_ids(&served.host).await;
            ctx.permissions.set_session_mode(Some(local));
            let new = new_session(&ctx, cap);
            let id = new.session.id();
            let expected_model = new.model.spec();
            let (mut child, opened) = hub_tab(&served, TabOpen::New(Box::new(new)), |open| {
                let TabOpen::New(session) = open else {
                    panic!("expected a new session");
                };
                ctx.spawn_linked_new(*session).unwrap()
            })
            .await;
            assert_eq!(child.app.state.model.spec(), expected_model);
            assert_eq!(ctx.model_slot.load().model.spec(), expected_model);
            assert_eq!(child.app.permissions.mode(), expected);
            assert_eq!(child.app.state.session.meta.permission_mode, Some(expected));
            assert_eq!(child.id(), id);
            assert_eq!(opened, id);
            assert!(SessionLease::acquire(&ctx.storage, id).is_err());
            hosted.push(id);
            hosted.sort_unstable();
            assert_eq!(served_ids(&served.host).await, hosted);
            child.link.registration = None;
            served.shut_down().await;
            parent.handles.cancel();
            child.handles.cancel();
        }));
    }

    /// A hub's new session opens in the mode its client asked for, else in the TUI's default.
    #[test_case(Some(StoredMode::Plan) => Mode::Plan; "plan")]
    #[test_case(Some(StoredMode::Build) => Mode::Build; "build")]
    #[test_case(None => Mode::Plan; "default")]
    fn a_hub_new_session_opens_in_the_mode_it_asked_for(mode: Option<StoredMode>) -> Mode {
        smol::block_on(Box::pin(async {
            let (parent, ctx, served) = served_runtime();
            let mut new = new_session(&ctx, PermissionMode::Ask);
            new.mode = mode;
            let (mut child, _) = hub_tab(&served, TabOpen::New(Box::new(new)), |open| {
                let TabOpen::New(session) = open else {
                    panic!("expected a new session");
                };
                ctx.spawn_linked_new(*session).unwrap()
            })
            .await;
            let opened = child.app.state.mode;
            assert_eq!(child.app.state.session.meta.mode, mode);
            child.link.registration = None;
            served.shut_down().await;
            parent.handles.cancel();
            child.handles.cancel();
            opened
        }))
    }

    /// The folder of the session belongs to General, so only the admission knows the other space.
    #[test]
    fn a_hub_new_session_works_in_the_space_it_was_admitted_to() {
        let (parent, ctx) = idle_runtime_with_context();
        let other = NewSpace {
            name: OTHER_SPACE.to_owned(),
            parent: ALL_SPACES,
            limits: Limits::default(),
            default_mode: None,
        };
        let space = SessionDatabase::open_state(&ctx.storage)
            .unwrap()
            .spaces()
            .create(other, ACTOR)
            .unwrap()
            .id;

        let tab = ctx
            .spawn_linked_new(NewSession {
                space,
                ..new_session(&ctx, PermissionMode::Ask)
            })
            .unwrap();

        assert_eq!(tab.app.state.session.space(), Some(space));
        assert_eq!(tab.mcp.space.held().space(), space);
        for runtime in [parent, tab] {
            runtime.handles.cancel();
        }
    }

    #[test]
    fn a_hub_opens_tabs_in_two_roots_each_on_the_model_it_asked_for() {
        if !holds_a_key(OPENAI_KEY_ENV, TWO_ROOTS_TEST) {
            return;
        }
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
        ctx.mcp = ctx.mcp_for(&moved_to, &parent.mcp.space);

        let tab = ctx.spawn_linked_new(new).unwrap();

        assert_eq!(Path::new(&tab.app.state.session.cwd), asked);
        assert_eq!(tab.app.permissions.project_cwd(), asked);
        assert!(!Arc::ptr_eq(&tab.mcp, &ctx.mcp));
        assert!(Arc::ptr_eq(&tab.mcp, &parent.mcp));
        tab.handles.cancel();
        parent.handles.cancel();
    }

    #[test]
    fn a_transition_retains_the_publication() {
        smol::block_on(Box::pin(async {
            let (mut runtime, ctx, served) = served_runtime();
            runtime.sync_link(Some(&served.linked));
            published(&mut runtime).await;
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
            runtime.sync_link(Some(&served.linked));
            let registration = runtime.link.registration.as_ref().unwrap();
            assert!(registration.pending.is_none() && registration.guard.is_some());
            assert_eq!(served.host.sessions().await.len(), 1);
            runtime.link.registration = None;
            served.shut_down().await;
            runtime.handles.cancel();
        }));
    }

    #[test]
    fn a_private_tab_stays_private_through_respawn_then_can_be_shared_again() {
        smol::block_on(Box::pin(async {
            let (mut runtime, ctx, served) = served_runtime();
            let linked = &served.linked;
            runtime.sync_link(Some(linked));
            published(&mut runtime).await;
            runtime.request_link_private(true, linked).unwrap();
            privacy_result(&mut runtime, linked).await.unwrap();
            assert!(
                private_sessions(&ctx.storage)
                    .unwrap()
                    .contains(&runtime.id())
            );
            assert!(served.host.sessions().await.is_empty());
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
            runtime.sync_link(Some(linked));
            assert!(served.host.sessions().await.is_empty());
            runtime.request_link_private(false, linked).unwrap();
            privacy_result(&mut runtime, linked).await.unwrap();
            assert!(private_sessions(&ctx.storage).unwrap().is_empty());
            published(&mut runtime).await;
            assert_eq!(served.host.sessions().await[0].id, runtime.id());
            assert!(SessionLease::acquire(&ctx.storage, runtime.id()).is_err());
            runtime.withdraw_link();
            served.shut_down().await;
            runtime.handles.cancel();
        }));
    }

    #[test_case(false; "same_tab")]
    #[test_case(true; "tab_replaced_before_completion")]
    fn privacy_publication_serializes_commands_until_its_result_arrives(replaced: bool) {
        smol::block_on(async {
            let (mut runtime, _ctx, served) = served_runtime();
            let linked = &served.linked;
            runtime.request_link_private(true, linked).unwrap();
            assert_eq!(
                runtime.request_link_private(false, linked).unwrap_err(),
                PRIVACY_PENDING
            );
            if replaced {
                runtime.app.state.session_mut().id = SessionRef::generate().id();
            }
            let result = privacy_result(&mut runtime, linked).await;
            if replaced {
                assert_eq!(result.unwrap_err(), PRIVACY_CHANGED_TAB);
            } else {
                result.unwrap();
                assert!(runtime.lease.is_private());
            }
            assert!(runtime.link.privacy_pending.is_none());
            served.shut_down().await;
            runtime.handles.cancel();
        });
    }

    /// Another process keeping the lease catalog through startup neither
    /// ends the TUI nor shares a private tab it restores.
    #[test]
    fn a_busy_lease_catalog_at_startup_keeps_a_private_tab_open_and_unserved() {
        smol::block_on(Box::pin(async {
            let (parent, ctx, served) = served_runtime();
            let hosted = served_ids(&served.host).await;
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
                LoadProgress::SILENT,
            );
            drop(catalog);
            let mut restored = spawned.unwrap();
            restored.sync_link(Some(&served.linked));

            assert!(restored.link.registration.is_none());
            assert_eq!(served_ids(&served.host).await, hosted);
            assert!(
                private_sessions(&ctx.storage)
                    .unwrap()
                    .contains(&restored.id())
            );
            served.shut_down().await;
            parent.handles.cancel();
            restored.handles.cancel();
        }));
    }

    #[test]
    fn failed_privacy_publication_does_not_withdraw_the_tab() {
        smol::block_on(async {
            let (mut runtime, _ctx, served) = served_runtime();
            runtime.sync_link(Some(&served.linked));
            published(&mut runtime).await;
            let error = runtime
                .finish_link_private(runtime.id(), true, Err(STOPPED.into()), &served.linked)
                .unwrap_err();
            assert_eq!(error, STOPPED);
            assert!(!runtime.lease.is_private());
            assert_eq!(served.host.sessions().await.len(), 1);
            runtime.withdraw_link();
            served.shut_down().await;
            runtime.handles.cancel();
        });
    }

    #[test]
    fn a_remote_tab_is_never_published_where_it_attaches() {
        smol::block_on(async {
            let (mut runtime, _ctx, served) = served_runtime();
            runtime.remote = Some(SessionAddress {
                node: REMOTE_NODE.into(),
                session: runtime.id(),
            });
            runtime.sync_link(Some(&served.linked));
            assert!(runtime.link.registration.is_none());
            served.shut_down().await;
            runtime.handles.cancel();
        });
    }

    /// A tab joined to the session its host serves, over a link whose policy keeps it from
    /// running shell commands, cannot hide the session: it hears why, and the session stays
    /// shared and public.
    #[cfg(unix)]
    #[test]
    fn a_capped_link_keeps_a_joined_tabs_session_shared() {
        smol::block_on(async {
            let mut served = None;
            let (mut runtime, ctx) = idle_runtime_configured(|ctx| {
                let on = Served::on(ctx);
                ctx.opener = test_host::joined_opener_on(
                    &on.host,
                    Some(test_host::capped(PermissionMode::Ask)),
                );
                served = Some(on);
            });
            let served = served.unwrap();
            runtime.sync_link(Some(&served.linked));
            published(&mut runtime).await;

            runtime.request_link_private(true, &served.linked).unwrap();
            let refused = privacy_result(&mut runtime, &served.linked).await;

            assert!(refused.unwrap_err().starts_with(CHANGE_PRIVACY));
            assert!(!runtime.lease.is_private());
            assert!(
                !private_sessions(&ctx.storage)
                    .unwrap()
                    .contains(&runtime.id())
            );
            let hosted = served.host.sessions().await;
            assert!(
                hosted.iter().any(|open| open.id == runtime.id()),
                "{hosted:?}"
            );
            served.shut_down().await;
            runtime.handles.cancel();
        });
    }

    /// The host can answer before `sync_link` settles, as when the UI thread
    /// is descheduled between spawning the publication and settling it.
    #[test]
    fn a_publication_answered_before_settling_is_held_without_a_flash() {
        smol::block_on(Box::pin(async {
            let (mut runtime, _ctx, served) = served_runtime();
            let (answered, publication) = flume::bounded(1);
            answered
                .send(
                    served
                        .host
                        .publisher()
                        .publish(runtime.id(), AgentMode::Build)
                        .await
                        .unwrap(),
                )
                .unwrap();
            runtime.link.registration = Some(Registration::pending(runtime.id(), publication));
            runtime.sync_link(Some(&served.linked));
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
            published(&mut runtime).await;
            assert_eq!(served.host.sessions().await[0].id, runtime.id());
            runtime.withdraw_link();
            served.shut_down().await;
            runtime.handles.cancel();
        }));
    }

    #[test]
    fn a_replacement_session_inherits_live_lease_privacy() {
        smol::block_on(Box::pin(async {
            let (mut runtime, ctx, served) = served_runtime();
            let linked = &served.linked;
            runtime.request_link_private(true, linked).unwrap();
            privacy_result(&mut runtime, linked).await.unwrap();
            let previous = runtime.id();
            let Some(Action::NewSession(lease)) = runtime.app.reset_session().pop() else {
                panic!("expected a replacement session");
            };
            assert!(lease.is_private());
            runtime.start_new_session(lease, &ctx);
            runtime.finish_step(&ctx).unwrap();
            assert_ne!(runtime.id(), previous);
            runtime.sync_link(Some(linked));
            assert!(served.host.sessions().await.is_empty());
            assert!(
                private_sessions(&ctx.storage)
                    .unwrap()
                    .contains(&runtime.id())
            );
            runtime.request_link_private(false, linked).unwrap();
            privacy_result(&mut runtime, linked).await.unwrap();
            published(&mut runtime).await;
            assert_eq!(served.host.sessions().await[0].id, runtime.id());
            runtime.withdraw_link();
            served.shut_down().await;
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

        use super::super::TabRequest;
        use super::{Served, privacy_result, published, served_runtime, within};
        use crate::event_loop::tests::{quiet_event_loop, undrawn_terminal};
        use crate::event_loop::{EventLoop, SessionRuntime, config_reload};
        use crate::loading_screen::LoadProgress;
        use crate::{AppSession, SessionTab};

        const INITIALIZE: u64 = 1;
        const LOAD: u64 = 2;
        const ASK: u64 = 3;
        const LIST: u64 = 4;
        const CANCEL: u64 = 5;
        const NEW: u64 = 6;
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
            async fn attached(host: &AcpHost, runtime: &SessionRuntime) -> Self {
                let mut hub = Self::connected(host).await;
                let load = json!({"id": LOAD, "method": "session/load", "params": {"sessionId": runtime.id(), "cwd": runtime.app.state.session.cwd, "mcpServers": []}});
                let response = hub.request(load).await;
                assert!(response.get("error").is_none(), "{response}");
                hub
            }

            /// A client of `host` that initialized.
            async fn connected(host: &AcpHost) -> Self {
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
                let initialize = json!({"id": INITIALIZE, "method": "initialize", "params": {"protocolVersion": 1, "clientCapabilities": {}}});
                let response = hub.request(initialize).await;
                assert!(response.get("error").is_none(), "{response}");
                hub
            }

            async fn send(&mut self, request: &Value) {
                let line = format!("{request}\n");
                self.output.write_all(line.as_bytes()).await.unwrap();
            }

            /// Sends `request` and returns its response.
            async fn request(&mut self, request: Value) -> Value {
                self.send(&request).await;
                self.until(|frame| frame["id"] == request["id"]).await
            }

            /// Reads frames until one `done` takes.
            async fn until(&mut self, done: impl Fn(&Value) -> bool) -> Value {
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
                    async {
                        Timer::after(DEADLINE).await;
                        panic!("{UNHEARD}");
                    },
                )
                .await
            }
        }

        /// What the host asks of the event loop's tabs next.
        async fn next_request(event_loop: &EventLoop<'_>) -> TabRequest {
            let linked = event_loop.linked.as_ref().unwrap();
            linked.incoming.recv_async().await.unwrap()
        }

        /// A hub client's new session opens as a tab beside the others, and the client hears of
        /// it only once the tab published it, attached to it.
        #[test]
        fn a_hub_clients_new_session_opens_a_tab_it_is_answered_from() {
            smol::block_on(Box::pin(async {
                let (parent, ctx, served) = served_runtime();
                let cwd = ctx.permissions.project_cwd();
                let mut client = HubClient::connected(&served.host).await;
                let Served { host, linked, .. } = served;
                let mut terminal = undrawn_terminal();
                let reload = config_reload::tests::tab_roots_only(&cwd);
                let mut event_loop = quiet_event_loop(&mut terminal, vec![parent], ctx, reload);
                event_loop.linked = Some(linked);
                let new = json!({"id": NEW, "method": "session/new", "params": {"cwd": cwd, "mcpServers": []}});

                client.send(&new).await;
                let model = within(next_request(&event_loop)).await;
                assert!(matches!(model, TabRequest::Model(_)));
                event_loop.open_linked_tab(model);
                let open = within(next_request(&event_loop)).await;
                event_loop.open_linked_tab(open);
                let created = client.until(|frame| frame["id"] == NEW).await;

                let tab = event_loop.sessions.last().unwrap();
                assert_eq!(event_loop.sessions.len(), 2);
                assert_eq!(created["result"]["sessionId"], json!(tab.id()), "{created}");
                for runtime in &mut event_loop.sessions {
                    runtime.withdraw_link();
                }
                event_loop.linked = None;
                for runtime in event_loop.sessions.drain(..) {
                    runtime.handles.cancel();
                }
                drop(event_loop);
                Served::stop(host).await;
            }));
        }

        /// A side question asked in a private tab reaches no hub client, not
        /// even one watching a shared tab of the same terminal, and no hub
        /// client can ask one there.
        #[test]
        fn a_private_tabs_side_question_reaches_no_hub_client() {
            smol::block_on(Box::pin(async {
                let (mut shared, ctx, served) = served_runtime();
                let host = &served.host;
                shared.sync_link(Some(&served.linked));
                published(&mut shared).await;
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
                        LoadProgress::SILENT,
                    )
                    .unwrap();
                private.sync_link(Some(&served.linked));
                assert!(private.link.registration.is_none());
                let mut client = HubClient::attached(host, &shared).await;
                let ask = json!({"id": ASK, "method": BTW_ASK, "params": {"sessionId": private.id(), "question": QUESTION}});
                let refused = client.request(ask).await;
                assert!(refused.get("error").is_some(), "{refused}");

                for runtime in [&mut private, &mut shared] {
                    runtime.app.start_btw(QUESTION.into());
                    runtime.app.land_answers().await;
                    assert!(runtime.app.btw.is_running());
                }
                let started = client.until(|frame| frame["method"] == BTW_STARTED).await;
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
                served.shut_down().await;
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
                let (mut runtime, _ctx, served) = served_runtime();
                runtime.sync_link(Some(&served.linked));
                published(&mut runtime).await;
                let mut client = HubClient::attached(&served.host, &runtime).await;
                // A client that controlled the tab holds its withdrawal until
                // the tab answers, so the session's events still flow.
                let ask = json!({"id": ASK, "method": BTW_ASK, "params": {"sessionId": runtime.id(), "question": QUESTION}});
                let run_id = client.request(ask).await["result"]["runId"].clone();
                let cancel = json!({"id": CANCEL, "method": BTW_CANCEL, "params": {"sessionId": runtime.id(), "runId": run_id}});
                client.request(cancel).await;
                let ended = |frame: &Value| frame["method"] == BTW_ENDED;
                if !client.frames.iter().any(ended) {
                    client.until(ended).await;
                }

                runtime.request_link_private(true, &served.linked).unwrap();
                privacy_result(&mut runtime, &served.linked).await.unwrap();
                runtime.app.start_btw(QUESTION.into());
                runtime.app.land_answers().await;
                assert!(runtime.app.btw.is_running());
                runtime
                    .app
                    .session_event_tx
                    .as_ref()
                    .unwrap()
                    .send(AgentEvent::TextDelta {
                        text: AFTER_PRIVATE.into(),
                    })
                    .unwrap();
                let list = json!({"id": LIST, "method": "session/list", "params": {}});
                let listed = client.request(list).await;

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

                served.shut_down().await;
                runtime.handles.cancel();
            }));
        }
    }
}
