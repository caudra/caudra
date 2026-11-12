//! Remote tabs: a tab whose session another process runs, opened by its address through the
//! process's attacher. The tab holds a copy of the session, which it reads and steers as a tab
//! in process does, and closing the tab lets go of the copy while the session runs on.

use std::fmt;
use std::str::FromStr;
use std::sync::Arc;

use arc_swap::ArcSwap;
use caudra_acp::{NativeAttachment, TabParams};
use caudra_agent::headless::TabRuntime;
use caudra_agent::peers::ReleaseWhen;
use caudra_agent::permissions::PermissionManager;
use caudra_agent::session::control::{ControlError, ForkDraft, HostFork};
use caudra_storage::id::CaudraId;
use caudra_storage::sessions::SessionLease;
use caudra_storage::{EphemeralRoot, StateDir};
use flume::{Receiver, Sender};
use futures_lite::future::Boxed;
use tracing::{info, warn};

use super::{EventLoop, SessionRuntime, SpawnCtx};
use crate::AppSession;
use crate::agent::{AgentHandles, ModelSlot, RemoteAttach};
use crate::app::App;
use crate::components::{Action, DisplayMessage, DisplayRole};
use crate::input_document::InputDraft;

const ADDRESS_SEPARATOR: char = '/';
pub(crate) const ATTACH_USAGE: &str = "Usage: /attach <node>/<session>";
pub(super) const NO_ATTACHER: &str =
    "Attaching needs [experimental] serve and a link to the hub that reaches the session";
const ATTACH_FAILED: &str = "Could not attach";
const NO_LEASES: &str = "Remote tabs are unavailable";
pub(super) const NOT_REMOTE: &str =
    "This tab's session runs in this TUI, so there is nothing to detach from";
pub(super) const ONLY_TAB: &str = "Open another tab before detaching the only one";
pub(super) const DETACHED: &str = "Detached from";
pub(super) const NO_MOVER: &str =
    "Moving to the server needs [experimental] serve and this TUI linked to it";
const MOVING: &str = "Moving this session to the server";
const MOVE_FAILED: &str = "The session stays here";
const FORK_FAILED: &str = "The host did not fork this session";
/// Why a remote tab refuses what only the process that runs a session may do to it.
pub(super) const RUNS_ELSEWHERE: &str = "Only the node that runs this tab's session can do that";

/// Where a session runs: the key of the node that holds it and its id there, as
/// `<node>/<session>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionAddress {
    pub node: String,
    pub session: CaudraId,
}

impl FromStr for SessionAddress {
    type Err = &'static str;

    fn from_str(address: &str) -> Result<Self, Self::Err> {
        let (node, session) = address
            .trim()
            .rsplit_once(ADDRESS_SEPARATOR)
            .ok_or(ATTACH_USAGE)?;
        if node.is_empty() || node.chars().any(char::is_whitespace) {
            return Err(ATTACH_USAGE);
        }
        Ok(Self {
            node: node.to_owned(),
            session: session.parse().map_err(|_| ATTACH_USAGE)?,
        })
    }
}

impl fmt::Display for SessionAddress {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{}{ADDRESS_SEPARATOR}{}",
            self.node, self.session
        )
    }
}

/// Opens the session an address names on the process that runs it, as a remote tab's copy.
pub type TabAttacher =
    Arc<dyn Fn(SessionAddress, TabParams) -> Boxed<Result<NativeAttachment, String>> + Send + Sync>;

/// Hands a session this process runs to the server of its state directory, which takes it
/// over as a browser's take-over does, as `ReleaseWhen` says, and names where it runs there.
pub type ServerMover =
    Arc<dyn Fn(CaudraId, ReleaseWhen) -> Boxed<Result<SessionAddress, String>> + Send + Sync>;

/// What opens remote tabs, and the attachments and moves still on their way to a tab.
pub(super) struct Attachments {
    attacher: Option<TabAttacher>,
    attached_tx: Sender<Attached>,
    pub(super) attached: Receiver<Attached>,
    mover: Option<ServerMover>,
    moved_tx: Sender<Moved>,
    pub(super) moved: Receiver<Moved>,
    forked_tx: Sender<ForkedOnHost>,
    pub(super) forked: Receiver<ForkedOnHost>,
    leases: Option<RemoteLeases>,
}

/// A fork the host of a remote tab's session made and runs, or why it made none.
pub(super) struct ForkedOnHost {
    source: SessionAddress,
    forked: Result<HostFork, ControlError>,
}

/// What a remote tab starts from beyond what its host holds: the draft a fork handed back and
/// what the tab says once it opens.
#[derive(Default)]
pub(super) struct TabStart {
    draft: Option<ForkDraft>,
    notice: Option<String>,
}

/// A move to the server that ended: where the session runs now, or why it stayed.
pub(super) struct Moved {
    session: CaudraId,
    landed: Result<SessionAddress, String>,
}

/// The leases remote tabs hold their sessions under, in a volatile root of their own: the
/// process that runs a session leases it where it stores it, which may be this machine's state
/// directory, and a remote tab claims nothing there.
struct RemoteLeases {
    dir: StateDir,
    _root: EphemeralRoot,
}

/// A remote tab's attachment, landed or refused, with what the tab takes it up with.
pub(super) struct Attached {
    address: SessionAddress,
    attach: RemoteAttach,
    model: Arc<ArcSwap<ModelSlot>>,
    permissions: Arc<PermissionManager>,
    opened: Result<NativeAttachment, String>,
    start: TabStart,
}

/// Whether `action` changes what only the process that runs a tab's session holds: its
/// directory, its files' history, or which session the tab runs.
pub(super) fn runs_in_process(action: &Action) -> bool {
    matches!(
        action,
        Action::NewSession(_)
            | Action::LoadSession(_)
            | Action::ChangeWorkingDirectory(_)
            | Action::OpenSessionRelocation { .. }
            | Action::RelocateSessions { .. }
            | Action::RevertSession { .. }
            | Action::RewindSession(_)
            | Action::UnrevertSession
            | Action::MoveToServer(_)
    )
}

impl Attachments {
    pub(super) fn new(attacher: Option<TabAttacher>, mover: Option<ServerMover>) -> Self {
        let (attached_tx, attached) = flume::unbounded();
        let (moved_tx, moved) = flume::unbounded();
        let (forked_tx, forked) = flume::unbounded();
        Self {
            attacher,
            attached_tx,
            attached,
            mover,
            moved_tx,
            moved,
            forked_tx,
            forked,
            leases: None,
        }
    }

    fn lease(&mut self, storage: &StateDir, id: CaudraId) -> Result<Arc<SessionLease>, String> {
        let leases = match &mut self.leases {
            Some(leases) => leases,
            None => {
                let (dir, root) = StateDir::ephemeral_beside(storage)
                    .map_err(|error| format!("{NO_LEASES}: {error}"))?;
                self.leases.insert(RemoteLeases { dir, _root: root })
            }
        };
        SessionLease::acquire(&leases.dir, id)
            .map(Arc::new)
            .map_err(|error| format!("{ATTACH_FAILED}: {error}"))
    }
}

impl SpawnCtx {
    /// The app of a remote tab over `session`, which shows what the copy holds and keeps no
    /// record of its own: the process that runs the session writes it.
    fn remote_app(
        &self,
        session: AppSession,
        model: &Arc<ArcSwap<ModelSlot>>,
        permissions: Arc<PermissionManager>,
    ) -> Result<Box<App>, String> {
        let (system_prompt_profile_name, system_prompt_profile) =
            self.resolve_prompt_profile(&session)?;
        let mut app = App::new(
            &model.load().model,
            session,
            self.storage.clone(),
            Arc::clone(&self.available_models),
            caudra_agent::McpSnapshotReader::empty(),
            self.mcp.errors(),
            self.lua_command_reader.clone(),
            self.keymap_reader.clone(),
            self.hint_reader.clone(),
            Arc::clone(&self.storage_writer),
            self.ui_config.clone(),
            self.input_history_size,
            self.max_log_files,
            self.docs,
            self.release_notes,
            permissions,
            Arc::clone(&self.custom_commands),
            self.lua_event_handle.clone(),
            Arc::clone(&self.model_policy),
            Arc::clone(&self.prompt_profiles),
            None,
            self.config.features,
        );
        app.summarize_memory = self.config.summarize_memory;
        app.skill_packs = self.config.builtin_skills.packs();
        app.settings.task_model_choice = self.config.task_model_choice;
        app.no_commands = self.no_commands;
        app.models_config = self.models.clone();
        app.live_sessions = Arc::clone(&self.live_sessions);
        app.update_notice = Arc::clone(&self.update_notice);
        app.config_problems = Arc::clone(&self.config_problems);
        app.state.system_prompt_profile_name = system_prompt_profile_name;
        app.state.system_prompt_profile = system_prompt_profile;
        app.state.system_prompt_profile_override = self.prompt_profile_override.is_some();
        Ok(app)
    }
}

impl EventLoop<'_> {
    /// Opens the session `address` names in a remote tab of its own, off the loop, or focuses
    /// the tab that shows it already. `index` is the tab that asked, which hears a refusal.
    pub(super) fn attach_session(&mut self, index: usize, address: SessionAddress) {
        self.open_remote(index, address, TabStart::default());
    }

    /// [`Self::attach_session`], starting the tab from `start`.
    fn open_remote(&mut self, index: usize, address: SessionAddress, start: TabStart) {
        if let Some(shown) = self.position(address.session) {
            self.focused = shown;
            return;
        }
        let Some(attacher) = self.ctx.attachments.attacher.clone() else {
            self.sessions[index].app.flash(NO_ATTACHER.into());
            return;
        };
        let model = Arc::new(ArcSwap::new(self.ctx.model_slot.load_full()));
        let permissions = Arc::new(self.ctx.permissions.fork_session(address.session));
        let mut tab = TabParams {
            runtime: TabRuntime {
                permissions: Some(Arc::clone(&permissions)),
                model: Some(Arc::clone(&model)),
                ..TabRuntime::default()
            },
            ..TabParams::default()
        };
        let attach = RemoteAttach::new(&mut tab);
        let opening = attacher(address.clone(), tab);
        let attached = self.ctx.attachments.attached_tx.clone();
        info!(%address, "attaching a remote tab");
        smol::spawn(async move {
            let opened = opening.await;
            let _ = attached.send(Attached {
                address,
                attach,
                model,
                permissions,
                opened,
                start,
            });
        })
        .detach();
    }

    /// Forks the session of the remote tab at `index`, which `source` names, on its host, off
    /// the loop. The host runs the fork too, and it opens in a remote tab of its own.
    pub(super) fn fork_on_host(
        &mut self,
        index: usize,
        source: SessionAddress,
        item_id: Option<CaudraId>,
    ) {
        let Some(forking) = self.sessions[index].handles.fork_on_host(item_id) else {
            return self.sessions[index].app.flash(RUNS_ELSEWHERE.into());
        };
        let forked_tx = self.ctx.attachments.forked_tx.clone();
        info!(%source, "forking a remote tab's session on its host");
        smol::spawn(async move {
            let forked = forking.await;
            let _ = forked_tx.send(ForkedOnHost { source, forked });
        })
        .detach();
    }

    /// Opens the fork a host made in a remote tab of its own, or says on the tab it was asked
    /// from why the host made none.
    pub(super) fn land_host_fork(&mut self, ForkedOnHost { source, forked }: ForkedOnHost) {
        let index = self.position(source.session).unwrap_or(self.focused);
        match forked {
            Ok(HostFork {
                session,
                draft,
                warning,
            }) => {
                let address = SessionAddress {
                    node: source.node,
                    session,
                };
                let start = TabStart {
                    draft,
                    notice: warning,
                };
                self.open_remote(index, address, start);
            }
            Err(error) => {
                warn!(%source, %error, "a host did not fork a remote tab's session");
                self.sessions[index]
                    .app
                    .flash(format!("{FORK_FAILED}: {error}"));
            }
        }
    }

    /// Puts the remote tab an attachment opened beside the others and focuses it, or says why
    /// it could not open.
    pub(super) fn land_attachment(&mut self, attached: Attached) {
        let address = attached.address.clone();
        match self.remote_runtime(attached) {
            Ok((runtime, actions, notice)) => {
                let index = self.push_runtime(runtime);
                self.focused = index;
                if let Some(notice) = notice {
                    self.sessions[index].app.flash(notice);
                }
                self.dispatch(index, actions);
            }
            Err(error) => {
                warn!(%address, %error, "a remote tab did not attach");
                self.focused_app()
                    .flash(format!("{ATTACH_FAILED} {address}: {error}"));
            }
        }
    }

    /// Hands the session of the tab at `index` to the server, off the loop. The server asks this
    /// process to let go of it as `when` says, which closes the tab here as a browser's
    /// take-over does, then the session opens again in a remote tab.
    pub(super) fn move_to_server(&mut self, index: usize, when: ReleaseWhen) {
        let Some(mover) = self.ctx.attachments.mover.clone() else {
            return self.sessions[index].app.flash(NO_MOVER.into());
        };
        let session = self.sessions[index].id();
        let moving = mover(session, when);
        let moved = self.ctx.attachments.moved_tx.clone();
        self.sessions[index].app.flash(MOVING.into());
        info!(%session, ?when, "moving a session to the server");
        smol::spawn(async move {
            let landed = moving.await;
            let _ = moved.send(Moved { session, landed });
        })
        .detach();
    }

    /// Attaches a remote tab to the session a move handed to the server, or says why it stayed.
    pub(super) fn land_move(&mut self, Moved { session, landed }: Moved) {
        match landed {
            Ok(address) => self.attach_session(self.focused, address),
            Err(error) => {
                warn!(%session, %error, "a session did not move to the server");
                let index = self.position(session).unwrap_or(self.focused);
                self.sessions[index]
                    .app
                    .flash(format!("{MOVE_FAILED}: {error}"));
            }
        }
    }

    /// Closes the remote tab at `index`, letting go of its copy while its session runs on, or
    /// says a tab in process has nothing to detach from.
    pub(super) fn detach_tab(&mut self, index: usize) {
        if self.sessions[index].remote.is_none() {
            self.sessions[index].app.flash(NOT_REMOTE.into());
            return;
        }
        if self.sessions.len() == 1 {
            self.sessions[index].app.flash(ONLY_TAB.into());
            return;
        }
        if let Some(address) = self.detach(index) {
            self.focused_app().main_chat().push(DisplayMessage::new(
                DisplayRole::Notice,
                format!("{DETACHED} {address}"),
            ));
        }
    }

    /// Lets go of every remote tab, whose sessions run on where their hosts run them, and names
    /// them in the order they stood, for the next generation of the loop to attach again.
    pub(super) fn detach_remote_tabs(&mut self) -> Vec<SessionAddress> {
        let mut detached: Vec<_> = (0..self.sessions.len())
            .rev()
            .filter_map(|index| self.detach(index))
            .collect();
        detached.reverse();
        detached
    }

    /// Closes the tab at `index` when it is remote, and names where its session runs.
    fn detach(&mut self, index: usize) -> Option<SessionAddress> {
        self.sessions[index].remote.as_ref()?;
        let SessionRuntime {
            handles, remote, ..
        } = self.sessions.remove(index);
        if self.focused > index || self.focused >= self.sessions.len() {
            self.focused = self.focused.saturating_sub(1);
        }
        info!(address = ?remote, "detached a remote tab");
        smol::spawn(handles.detach()).detach();
        remote
    }

    fn remote_runtime(
        &mut self,
        Attached {
            address,
            attach,
            model,
            permissions,
            opened,
            start: TabStart { draft, notice },
        }: Attached,
    ) -> Result<(SessionRuntime, Vec<Action>, Option<String>), String> {
        let handles: AgentHandles = attach.attached(opened?)?;
        let snapshot = handles.agent_rx.snapshot.clone();
        let cwd = snapshot
            .cwd
            .as_ref()
            .map(|cwd| cwd.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut session = AppSession::new(&model.load().model.spec(), &cwd);
        session.id = address.session;
        let lease = self
            .ctx
            .attachments
            .lease(&self.ctx.storage, address.session)?;
        let mut app = self.ctx.remote_app(session, &model, permissions)?;
        handles.attach_app(&mut app);
        let actions = app.reload_after_cut(&snapshot);
        if let Some(draft) = draft {
            compose(&mut app, draft);
        }
        let mcp = Arc::clone(&self.ctx.mcp);
        Ok((
            SessionRuntime::new(app, lease, handles, mcp, Some(address)),
            actions,
            notice,
        ))
    }
}

/// Puts the prompt a fork left out in `app`'s composer, which a remote tab keeps as its own.
fn compose(app: &mut App, ForkDraft { text, images }: ForkDraft) {
    app.input_box.set_draft(InputDraft {
        text,
        paste_ranges: Vec::new(),
    });
    for image in images {
        app.input_box.attach_image(image);
    }
    app.input_box.move_to_end();
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use caudra_acp::native::{FORK_ADOPTION_INTENT, NO_HOST_LUA};
    use caudra_acp::{AcpHost, Open, Publication};
    use caudra_agent::peers::ReleaseWhen;
    use caudra_agent::session::control::{ForkDraft, HostFork};
    use caudra_agent::{AgentConfig, AgentMode};
    use caudra_providers::Message;
    use caudra_storage::id::CaudraId;
    use caudra_terminal_host::status::PaneState;
    use flume::Sender;
    use test_case::test_case;

    use super::{
        ATTACH_USAGE, Attachments, DETACHED, FORK_FAILED, ForkedOnHost, MOVE_FAILED, NO_ATTACHER,
        NO_MOVER, NOT_REMOTE, RUNS_ELSEWHERE, ServerMover, SessionAddress, TabAttacher,
    };
    use crate::agent::AgentHandles;
    use crate::app::App;
    use crate::app::tests::{PendingProvider, test_app};
    use crate::components::{Action, test_model};
    use crate::event_loop::config_reload::tests::tab_roots_only;
    use crate::event_loop::tests::{
        drive_while, idle_runtime_with_context, quiet_event_loop, undrawn_terminal,
    };
    use crate::event_loop::{EventLoop, SpawnCtx};
    use crate::test_host::{Tab, opener_on, remote_opener, serving_host};

    const NODE: &str = "node-key";
    const HOSTED_PROMPT: &str = "what the host's session holds";
    const NEVER_LANDED: &str = "the remote tab never opened";
    const ELSEWHERE: &str = "/elsewhere";
    const SERVER_REFUSAL: &str = "The terminal holding this session kept it";
    const FORK_DRAFT: &str = "the prompt the fork left out";
    const FORK_WARNING: &str = "The plan was not copied";

    /// A session another process runs and shows its hubs, with what it holds so far.
    struct Hosted {
        host: Arc<AcpHost>,
        handles: AgentHandles,
        app: App,
        _publication: Publication,
    }

    impl Hosted {
        fn start() -> Self {
            let mut app = test_app();
            crate::push_history_message(
                app.state.session_mut(),
                Message::user(HOSTED_PROMPT.into()),
            );
            let mut tab = Tab::new(&app.storage, &app, Arc::new(PendingProvider));
            let host = serving_host(app.storage.clone(), test_model());
            tab.opener = opener_on(&host);
            let handles = tab.open_app(&app, AgentConfig::default());
            handles.attach_app(&mut app);
            let _publication = smol::block_on(
                host.publisher()
                    .publish(app.state.session.id, AgentMode::Build),
            )
            .unwrap();
            Self {
                host,
                handles,
                app,
                _publication,
            }
        }

        fn address(&self) -> SessionAddress {
            SessionAddress {
                node: NODE.to_owned(),
                session: self.app.state.session.id,
            }
        }

        /// Opens what the host runs as a process across a link does.
        fn attacher(&self) -> TabAttacher {
            let opener = remote_opener(&self.host);
            Arc::new(move |address: SessionAddress, tab| {
                opener(
                    Open::Running {
                        session: address.session,
                    },
                    tab,
                )
            })
        }

        fn transcript(app: &App) -> String {
            format!(
                "{:?}",
                app.shared_history
                    .as_ref()
                    .map(|history| history.load_full().messages.clone())
            )
        }

        fn stop(mut self) {
            self.handles.close();
            drop(self.host);
        }
    }

    fn with_loop(
        attacher: Option<TabAttacher>,
        mover: Option<ServerMover>,
        run: impl FnOnce(&mut EventLoop<'_>),
    ) {
        let (runtime, mut ctx): (_, SpawnCtx) = idle_runtime_with_context();
        ctx.attachments = Attachments::new(attacher, mover);
        let reload = tab_roots_only(&PathBuf::from(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);
        run(&mut event_loop);
    }

    fn attach(event_loop: &mut EventLoop<'_>, address: &SessionAddress) {
        event_loop.dispatch(0, vec![Action::Attach(address.clone())]);
        let tabs = event_loop.sessions.len();
        drive_while(event_loop, |event_loop| event_loop.sessions.len() == tabs);
    }

    fn flashed(event_loop: &EventLoop<'_>, index: usize) -> Option<String> {
        event_loop.sessions[index]
            .app
            .status_bar
            .flash_text()
            .map(str::to_owned)
    }

    #[test]
    fn an_attached_session_opens_in_a_focused_tab_showing_what_its_host_holds() {
        let hosted = Hosted::start();
        let address = hosted.address();

        with_loop(Some(hosted.attacher()), None, |event_loop| {
            let own = event_loop.sessions[0].id();
            attach(event_loop, &address);
            let landed_focus = event_loop.focused;
            event_loop.focused = 0;
            event_loop.dispatch(0, vec![Action::Attach(address.clone())]);

            assert_eq!(event_loop.sessions.len(), 2, "{NEVER_LANDED}");
            assert_eq!((landed_focus, event_loop.focused), (1, 1));
            let reopened = event_loop.workspace_tabs_snapshot().unwrap().tabs;
            assert_eq!((reopened.open, reopened.focused), (vec![own], Some(own)));
            let remote = &event_loop.sessions[1];
            assert_eq!(remote.remote.as_ref(), Some(&address));
            assert_eq!(remote.id(), address.session);
            assert_eq!(
                Hosted::transcript(&remote.app),
                Hosted::transcript(&hosted.app)
            );
            assert!(Hosted::transcript(&hosted.app).contains(HOSTED_PROMPT));
        });
        hosted.stop();
    }

    #[test]
    fn detaching_closes_only_a_remote_tab_and_its_session_runs_on() {
        let hosted = Hosted::start();
        let address = hosted.address();

        with_loop(Some(hosted.attacher()), None, |event_loop| {
            event_loop.dispatch(0, vec![Action::Detach]);
            assert_eq!(flashed(event_loop, 0).as_deref(), Some(NOT_REMOTE));
            attach(event_loop, &address);

            event_loop.dispatch(1, vec![Action::Detach]);

            assert_eq!(event_loop.sessions.len(), 1);
            assert_eq!(event_loop.focused, 0);
            let notice = format!("{DETACHED} {address}");
            let chat = event_loop.sessions[0].app.main_chat();
            assert!(
                (0..chat.message_count())
                    .filter_map(|index| chat.message_at(index))
                    .any(|message| message.text == notice)
            );
        });
        let hosting = smol::block_on(hosted.host.sessions());
        assert!(
            hosting
                .iter()
                .any(|open| open.id == hosted.app.state.session.id)
        );
        hosted.stop();
    }

    #[test]
    fn a_remote_tab_refuses_what_only_its_host_may_change() {
        let hosted = Hosted::start();
        let address = hosted.address();

        with_loop(Some(hosted.attacher()), None, |event_loop| {
            attach(event_loop, &address);
            let cwd = event_loop.sessions[1].app.state.session.cwd.clone();

            event_loop.dispatch(
                1,
                vec![Action::ChangeWorkingDirectory(PathBuf::from(ELSEWHERE))],
            );

            assert_eq!(flashed(event_loop, 1).as_deref(), Some(RUNS_ELSEWHERE));
            assert_eq!(event_loop.sessions[1].app.state.session.cwd, cwd);
        });
        hosted.stop();
    }

    #[test]
    fn a_shutdown_names_the_remote_tabs_and_keeps_only_its_own() {
        let hosted = Hosted::start();
        let address = hosted.address();
        let (runtime, mut ctx) = idle_runtime_with_context();
        ctx.attachments = Attachments::new(Some(hosted.attacher()), None);
        let own = runtime.id();
        let reload = tab_roots_only(&PathBuf::from(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);
        attach(&mut event_loop, &address);

        let report = event_loop.shutdown(PaneState::Idle).unwrap();

        assert_eq!(report.attached, [address]);
        assert_eq!(
            report
                .tabs
                .iter()
                .map(|tab| tab.session.id)
                .collect::<Vec<_>>(),
            [own]
        );
        hosted.stop();
    }

    #[test]
    fn attaching_without_a_link_says_what_it_needs() {
        with_loop(None, None, |event_loop| {
            event_loop.dispatch(
                0,
                vec![Action::Attach(SessionAddress {
                    node: NODE.to_owned(),
                    session: CaudraId::generate(),
                })],
            );

            assert_eq!(event_loop.sessions.len(), 1);
            assert_eq!(flashed(event_loop, 0).as_deref(), Some(NO_ATTACHER));
        });
    }

    /// Hands the session it is asked to move to the server as `landed` says, telling `asked`
    /// what it was asked.
    fn mover(
        landed: Result<SessionAddress, String>,
        asked: Sender<(CaudraId, ReleaseWhen)>,
    ) -> ServerMover {
        Arc::new(move |session, when| {
            let _ = asked.send((session, when));
            let landed = landed.clone();
            Box::pin(async move { landed })
        })
    }

    #[test]
    fn a_session_moved_to_the_server_opens_again_in_a_remote_tab() {
        let hosted = Hosted::start();
        let address = hosted.address();
        let (asked, asks) = flume::unbounded();

        with_loop(
            Some(hosted.attacher()),
            Some(mover(Ok(address.clone()), asked)),
            |event_loop| {
                let own = event_loop.sessions[0].id();
                event_loop.dispatch(0, vec![Action::MoveToServer(ReleaseWhen::Now)]);
                drive_while(event_loop, |event_loop| event_loop.sessions.len() == 1);
                event_loop.dispatch(1, vec![Action::MoveToServer(ReleaseWhen::Idle)]);

                assert_eq!(
                    asks.try_iter().collect::<Vec<_>>(),
                    [(own, ReleaseWhen::Now)]
                );
                assert_eq!(event_loop.focused, 1);
                assert_eq!(event_loop.sessions[1].remote.as_ref(), Some(&address));
                assert_eq!(flashed(event_loop, 1).as_deref(), Some(RUNS_ELSEWHERE));
            },
        );
        hosted.stop();
    }

    #[test]
    fn a_move_the_server_refused_leaves_the_tab_saying_why() {
        let (asked, _asks) = flume::unbounded();
        let refused = format!("{MOVE_FAILED}: {SERVER_REFUSAL}");

        with_loop(
            None,
            Some(mover(Err(SERVER_REFUSAL.to_owned()), asked)),
            |event_loop| {
                event_loop.dispatch(0, vec![Action::MoveToServer(ReleaseWhen::Idle)]);
                drive_while(event_loop, |event_loop| {
                    flashed(event_loop, 0).as_deref() != Some(refused.as_str())
                });

                assert_eq!(flashed(event_loop, 0).as_deref(), Some(refused.as_str()));
                assert_eq!(event_loop.sessions.len(), 1);
                assert_eq!(event_loop.sessions[0].remote, None);
            },
        );
    }

    #[test]
    fn moving_without_a_link_says_what_it_needs() {
        with_loop(None, None, |event_loop| {
            event_loop.dispatch(0, vec![Action::MoveToServer(ReleaseWhen::Idle)]);

            assert_eq!(flashed(event_loop, 0).as_deref(), Some(NO_MOVER));
        });
    }

    /// A fork the host made opens in a remote tab of its own at the same node, with the draft
    /// the fork handed back in its composer and the host's warning said on it.
    #[test]
    fn a_fork_the_host_made_opens_in_a_remote_tab_with_its_draft_and_warning() {
        let hosted = Hosted::start();
        let fork = hosted.address();
        let source = SessionAddress {
            node: NODE.to_owned(),
            session: CaudraId::generate(),
        };

        with_loop(Some(hosted.attacher()), None, |event_loop| {
            event_loop.land_host_fork(ForkedOnHost {
                source,
                forked: Ok(HostFork {
                    session: fork.session,
                    draft: Some(ForkDraft {
                        text: FORK_DRAFT.to_owned(),
                        images: Vec::new(),
                    }),
                    warning: Some(FORK_WARNING.to_owned()),
                }),
            });
            drive_while(event_loop, |event_loop| event_loop.sessions.len() == 1);

            assert_eq!(event_loop.focused, 1);
            let opened = &event_loop.sessions[1];
            assert_eq!(opened.remote.as_ref(), Some(&fork));
            assert_eq!(opened.app.input_box.expanded_text(), FORK_DRAFT);
            assert_eq!(flashed(event_loop, 1).as_deref(), Some(FORK_WARNING));
        });
        hosted.stop();
    }

    /// A remote tab forks on its host, never in this process, and a fork the host refuses
    /// leaves the tab saying why.
    #[test]
    fn a_remote_tab_forks_on_its_host_and_says_why_the_host_refused() {
        let hosted = Hosted::start();
        let address = hosted.address();
        let refused = format!("{FORK_FAILED}: {FORK_ADOPTION_INTENT} {NO_HOST_LUA}");

        with_loop(Some(hosted.attacher()), None, |event_loop| {
            attach(event_loop, &address);
            event_loop.dispatch(1, vec![Action::RequestFork(None)]);
            drive_while(event_loop, |event_loop| {
                flashed(event_loop, 1).as_deref() != Some(refused.as_str())
            });

            assert_eq!(flashed(event_loop, 1).as_deref(), Some(refused.as_str()));
            assert_eq!(event_loop.sessions.len(), 2);
        });
        hosted.stop();
    }

    #[test]
    fn an_address_names_its_node_and_session_and_reads_back_as_written() {
        let session = CaudraId::generate();
        let written = format!("{NODE}/{session}");

        let address: SessionAddress = written.parse().unwrap();

        assert_eq!(
            address,
            SessionAddress {
                node: NODE.to_owned(),
                session
            }
        );
        assert_eq!(address.to_string(), written);
    }

    #[test_case("" ; "empty")]
    #[test_case("node-key" ; "no_session")]
    #[test_case("/0190" ; "no_node")]
    #[test_case("node key/0190" ; "spaced_node")]
    #[test_case("node-key/not-an-id" ; "bad_session")]
    fn a_malformed_address_is_refused_with_the_usage(written: &str) {
        assert_eq!(written.parse::<SessionAddress>(), Err(ATTACH_USAGE));
    }
}
