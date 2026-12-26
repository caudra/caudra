//! Remote tabs: a tab whose session another process runs, opened by its address through the
//! process's attacher. The tab holds a copy of the session, which it reads and steers as a tab
//! in process does, and closing the tab lets go of the copy while the session runs on.

use std::fmt;
use std::mem;
use std::str::FromStr;
use std::sync::Arc;

use arc_swap::ArcSwap;
use caudra_acp::{NativeAttachment, TabParams};
use caudra_agent::McpSnapshotReader;
use caudra_agent::headless::TabRuntime;
use caudra_agent::native::WireDirectory;
use caudra_agent::peers::ReleaseWhen;
use caudra_agent::permissions::PermissionManager;
use caudra_agent::session::anchor::HistoryAnchor;
use caudra_agent::session::control::{
    ControlError, ForkDraft, HostFork, HostImplemented, PlanImplementation,
};
use caudra_config::limits::EffectiveLimits;
use caudra_storage::id::{ItemId, Node, SessionId, canonical_id};
use caudra_storage::sessions::SessionLease;
use caudra_storage::{EphemeralRoot, StateDir};
use caudra_terminal_host::status::PaneState;
use flume::{Receiver, Sender};
use futures_lite::future::Boxed;
use tracing::{info, warn};

use super::watch::{CommissionDesk, Placed, Steered};
use super::{EventLoop, SessionRuntime, SpawnCtx};
use crate::AppSession;
use crate::agent::{AgentHandles, ModelSlot, RemoteAttach};
use crate::app::App;
use crate::components::attach_picker::{state_words, title_or_untitled};
use crate::components::command::SourceValue;
use crate::components::command::grammar::Source;
use crate::components::commission_watch::CommissionWatch;
use crate::components::{Action, DisplayMessage, DisplayRole, PlanHandoff};
use crate::input_document::InputDraft;
use crate::repaint::Dirty;

const ADDRESS_SEPARATOR: char = '/';
pub(crate) const ATTACH_USAGE: &str = "Usage: /attach <node>/<session>";
pub(super) const NO_ATTACHER: &str = "Attaching needs this TUI on the hub's machine. From another machine, open the session in the web UI";
const ATTACH_FAILED: &str = "Could not attach";
const NO_LEASES: &str = "Remote tabs are unavailable";
pub(super) const NOT_REMOTE: &str =
    "This tab's session runs in this TUI, so there is nothing to detach from";
pub(super) const ONLY_TAB: &str = "Open another tab before detaching the only one";
pub(super) const DETACHED: &str = "Detached from";
pub(super) const NO_MOVER: &str = "Moving to the server needs this TUI linked to it";
const MOVING: &str = "Moving this session to the server";
const MOVE_FAILED: &str = "The session stays here";
const FORK_FAILED: &str = "The host did not fork this session";
const IMPLEMENT_FAILED: &str = "The host did not start the plan";
const REOPENED: &str =
    "The connection to the session's host dropped. This tab opened the session again";
const LINK_LOST: &str =
    "The connection to the session's host dropped, and this tab could not open the session again";
const RETRY_ATTACH: &str = "To try again, run /attach";
const NOT_LISTED: &str = "Could not list sessions to attach to";
const DETAIL_SEPARATOR: &str = " · ";
/// Why a remote tab refuses what only the process that runs a session may do to it.
pub(super) const RUNS_ELSEWHERE: &str = "Only the node that runs this tab's session can do that";

/// Where a session runs: the key of the node that holds it and its id there, as
/// `<node>/<session>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionAddress {
    pub node: String,
    pub session: SessionId,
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
            node: canonical_id::<Node>(node),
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

/// How a remote tab holds its session: as a controller, or only watching it, which the host
/// refuses every change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Control,
    Observe,
}

/// Opens the session an address names on the process that runs it, as a remote tab's copy.
pub type TabAttacher = Arc<
    dyn Fn(SessionAddress, TabParams, Access) -> Boxed<Result<NativeAttachment, String>>
        + Send
        + Sync,
>;

/// Hands a session this process runs to the server of its state directory, which takes it
/// over as a browser's take-over does, as `ReleaseWhen` says, and names where it runs there.
pub type ServerMover =
    Arc<dyn Fn(SessionId, ReleaseWhen) -> Boxed<Result<SessionAddress, String>> + Send + Sync>;

/// Lists every session this process may attach to through the hubs it links to, by node.
pub type AttachLister = Arc<dyn Fn() -> Boxed<Result<WireDirectory, String>> + Send + Sync>;

/// Who asked the hubs what this process may attach to.
#[derive(Clone, Copy)]
enum ListedFor {
    /// The `/attach` picker of the tab with this session.
    Picker(SessionId),
    /// The slash palette's `/attach` slot.
    Palette,
}

/// What the hubs listed, or why they listed nothing, for whoever asked.
pub(super) struct Listed {
    asker: ListedFor,
    directory: Result<WireDirectory, String>,
}

/// What opens remote tabs, and the attachments and moves still on their way to a tab.
pub(super) struct Attachments {
    pub(super) attacher: Option<TabAttacher>,
    pub(super) lister: Option<AttachLister>,
    listed_tx: Sender<Listed>,
    pub(super) listed: Receiver<Listed>,
    /// The slash palette asked the hubs, and their answer is still on its way.
    completing: bool,
    attached_tx: Sender<Attached>,
    pub(super) attached: Receiver<Attached>,
    mover: Option<ServerMover>,
    moved_tx: Sender<Moved>,
    pub(super) moved: Receiver<Moved>,
    forked_tx: Sender<ForkedOnHost>,
    pub(super) forked: Receiver<ForkedOnHost>,
    implemented_tx: Sender<ImplementedOnHost>,
    pub(super) implemented: Receiver<ImplementedOnHost>,
    leases: Option<RemoteLeases>,
    /// The hub's commissions as their owner sees them, `None` without a server on this machine.
    pub(super) desk: Option<Arc<dyn CommissionDesk>>,
    pub(super) placed_tx: Sender<Placed>,
    pub(super) placed: Receiver<Placed>,
    pub(super) steered_tx: Sender<Steered>,
    pub(super) steered: Receiver<Steered>,
}

/// A fork the host of a remote tab's session made and runs, or why it made none.
pub(super) struct ForkedOnHost {
    source: SessionAddress,
    forked: Result<HostFork, ControlError>,
}

pub(super) struct ImplementedOnHost {
    source: SessionAddress,
    replace: bool,
    implemented: Result<HostImplemented, ControlError>,
}

/// What a remote tab starts from beyond what its host holds: the draft a fork handed back and
/// what the tab says once it opens.
#[derive(Default)]
pub(super) struct TabStart {
    draft: Option<ForkDraft>,
    notice: Option<String>,
    replaces: Option<SessionAddress>,
    /// The commission a read-only tab watches, which only an observing attach opens.
    pub(super) watch: Option<Box<CommissionWatch>>,
}

impl TabStart {
    pub(super) fn watching(watch: CommissionWatch) -> Self {
        Self {
            watch: Some(Box::new(watch)),
            ..Self::default()
        }
    }

    fn access(&self) -> Access {
        if self.watch.is_some() {
            Access::Observe
        } else {
            Access::Control
        }
    }
}

/// A move to the server that ended: where the session runs now, or why it stayed.
pub(super) struct Moved {
    session: SessionId,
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
    /// The lease of the tab a dropped link left, for an attachment that opens it again in place.
    reopens: Option<Arc<SessionLease>>,
}

/// The address of each session `directory` lists, described by its node, title, and state.
fn completions(directory: &WireDirectory) -> Vec<SourceValue> {
    directory
        .nodes
        .iter()
        .flat_map(|node| {
            let label = node.label.as_deref().unwrap_or(&node.node);
            node.sessions.iter().map(move |session| {
                let address = SessionAddress {
                    node: node.node.clone(),
                    session: session.session,
                };
                let detail = [
                    Some(label),
                    Some(title_or_untitled(session)),
                    state_words(session.state.map(PaneState::from)),
                ]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(DETAIL_SEPARATOR);
                SourceValue::new(address.to_string(), detail)
            })
        })
        .collect()
}

/// Whether `action` changes what only the process that runs a tab's session holds: its
/// directory, its files' history, or which session the tab runs.
pub(super) fn runs_in_process(action: &Action) -> bool {
    matches!(
        action,
        Action::RequestNewSession
            | Action::OpenIncognito
            | Action::NewSession(_)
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
    pub(super) fn new(
        attacher: Option<TabAttacher>,
        lister: Option<AttachLister>,
        mover: Option<ServerMover>,
    ) -> Self {
        let (attached_tx, attached) = flume::unbounded();
        let (listed_tx, listed) = flume::unbounded();
        let (moved_tx, moved) = flume::unbounded();
        let (forked_tx, forked) = flume::unbounded();
        let (implemented_tx, implemented) = flume::unbounded();
        let (placed_tx, placed) = flume::unbounded();
        let (steered_tx, steered) = flume::unbounded();
        Self {
            attacher,
            lister,
            listed_tx,
            listed,
            completing: false,
            attached_tx,
            attached,
            mover,
            moved_tx,
            moved,
            forked_tx,
            forked,
            implemented_tx,
            implemented,
            leases: None,
            desk: None,
            placed_tx,
            placed,
            steered_tx,
            steered,
        }
    }

    pub(super) fn with_desk(self, desk: Option<Arc<dyn CommissionDesk>>) -> Self {
        Self { desk, ..self }
    }

    fn lease(&mut self, storage: &StateDir, id: SessionId) -> Result<Arc<SessionLease>, String> {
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
    /// record of its own: the process that runs the session writes it. `mcp` reads the host's
    /// MCP servers as the copy keeps them.
    fn remote_app(
        &self,
        session: AppSession,
        model: &Arc<ArcSwap<ModelSlot>>,
        permissions: Arc<PermissionManager>,
        mcp: McpSnapshotReader,
    ) -> Result<Box<App>, String> {
        let (system_prompt_profile_name, system_prompt_profile) =
            self.resolve_prompt_profile(&session, &EffectiveLimits::default())?;
        let mut app = App::new(
            &model.load().model,
            session,
            self.storage.clone(),
            Arc::clone(&self.available_models),
            mcp,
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
    /// the tab that shows it already, opening it again there when the tab's link dropped.
    /// `index` is the tab that asked, which hears a refusal.
    pub(super) fn attach_session(&mut self, index: usize, address: SessionAddress) {
        self.open_remote(index, address, TabStart::default());
    }

    /// [`Self::attach_session`], starting the tab from `start`.
    pub(super) fn open_remote(&mut self, index: usize, address: SessionAddress, start: TabStart) {
        if let Some(shown) = self.position(address.session) {
            self.focused = shown;
            if self.sessions[shown].reattaching {
                self.reopen(shown);
            }
            return;
        }
        self.spawn_attach(index, address, start, None);
    }

    /// Asks the hubs, off the loop, what the tab at `index` may attach to, and opens its
    /// `/attach` picker on the answer.
    pub(super) fn pick_attachable(&mut self, index: usize) {
        let asker = ListedFor::Picker(self.sessions[index].id());
        if !self.list_attachable(asker) {
            self.sessions[index].app.flash(NO_ATTACHER.into());
        }
    }

    /// Asks the hubs for the slash palette's `/attach` slot of the focused tab, once per
    /// time the slot wants values. Without a link the slot offers nothing.
    pub(super) fn offer_attach_completions(&mut self) -> Dirty {
        let attachments = &self.ctx.attachments;
        let palette = &self.sessions[self.focused].app.command_palette;
        if attachments.completing || palette.wanted() != Some(Source::AttachAddresses) {
            return Dirty::NO;
        }
        if self.list_attachable(ListedFor::Palette) {
            self.ctx.attachments.completing = true;
            return Dirty::NO;
        }
        self.focused_app()
            .command_palette
            .provide(Source::AttachAddresses, Vec::new());
        Dirty::YES
    }

    /// Asks the lister for `asker`, off the loop, or answers `false` while this process links
    /// to no hub.
    fn list_attachable(&self, asker: ListedFor) -> bool {
        let Some(lister) = self.ctx.attachments.lister.clone() else {
            return false;
        };
        let listed = self.ctx.attachments.listed_tx.clone();
        let listing = lister();
        smol::spawn(async move {
            let directory = listing.await;
            let _ = listed.send(Listed { asker, directory });
        })
        .detach();
        true
    }

    /// Hands what the hubs listed to whoever asked: the picker opens on it, or says why it
    /// cannot, and the palette offers each session's address.
    pub(super) fn land_listed(&mut self, Listed { asker, directory }: Listed) {
        match asker {
            ListedFor::Picker(session) => {
                let Some(index) = self.position(session) else {
                    return;
                };
                let app = &mut self.sessions[index].app;
                match directory {
                    Ok(directory) => app.open_attach_picker(&directory),
                    Err(error) => app.flash(format!("{NOT_LISTED}: {error}")),
                }
            }
            ListedFor::Palette => {
                self.ctx.attachments.completing = false;
                let values = directory
                    .inspect_err(
                        |error| warn!(%error, "the hubs listed nothing to complete /attach"),
                    )
                    .map(|directory| completions(&directory))
                    .unwrap_or_default();
                let palette = &mut self.focused_app().command_palette;
                if palette.wanted() == Some(Source::AttachAddresses) {
                    palette.provide(Source::AttachAddresses, values);
                }
            }
        }
    }

    /// Opens the session of each remote tab whose link dropped again, once the tab has read
    /// every event the link brought. A tab asks once per drop, so a host that refuses it is not
    /// asked again until the tab is told to attach.
    pub(super) fn reattach_dropped(&mut self) {
        let dropped: Vec<usize> = (0..self.sessions.len())
            .filter(|&index| {
                let runtime = &self.sessions[index];
                runtime.remote.is_some()
                    && !runtime.reattaching
                    && runtime.handles.is_finished()
                    && runtime.handles.agent_rx.is_empty()
            })
            .collect();
        for index in dropped {
            self.reopen(index);
        }
    }

    /// Opens the session of the remote tab at `index` again, to take the tab's place.
    fn reopen(&mut self, index: usize) {
        let runtime = &mut self.sessions[index];
        runtime.reattaching = true;
        let Some(address) = runtime.remote.clone() else {
            return;
        };
        let lease = Arc::clone(&runtime.lease);
        info!(%address, "opening a remote tab's session again after its link dropped");
        let start = TabStart {
            notice: Some(REOPENED.to_owned()),
            watch: runtime.app.commission_watch.clone(),
            ..TabStart::default()
        };
        self.spawn_attach(index, address, start, Some(lease));
    }

    /// Asks the attacher for the session `address` names, off the loop. `index` is the tab
    /// that asked, which hears a refusal.
    fn spawn_attach(
        &mut self,
        index: usize,
        address: SessionAddress,
        start: TabStart,
        reopens: Option<Arc<SessionLease>>,
    ) {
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
        let opening = attacher(address.clone(), tab, start.access());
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
                reopens,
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
        item_id: Option<ItemId>,
    ) {
        let Some(forking) = self.sessions[index]
            .handles
            .fork_on_host(item_id.map(HistoryAnchor::from))
        else {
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
                    ..TabStart::default()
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

    pub(super) fn implement_on_host(
        &mut self,
        index: usize,
        source: SessionAddress,
        handoff: PlanHandoff,
    ) {
        let plan = PlanImplementation {
            target: handoff.target,
            content: handoff.content,
            header: handoff.header,
        };
        let Some(implementing) = self.sessions[index].handles.implement_on_host(plan) else {
            return self.sessions[index].app.flash(RUNS_ELSEWHERE.into());
        };
        let replace = self.sessions[index].quiescent();
        let implemented_tx = self.ctx.attachments.implemented_tx.clone();
        smol::spawn(async move {
            let implemented = implementing.await;
            let _ = implemented_tx.send(ImplementedOnHost {
                source,
                replace,
                implemented,
            });
        })
        .detach();
    }

    pub(super) fn land_host_implementation(&mut self, result: ImplementedOnHost) {
        let ImplementedOnHost {
            source,
            replace,
            implemented,
        } = result;
        let index = self.position(source.session).unwrap_or(self.focused);
        match implemented {
            Ok(HostImplemented { session, warning }) => {
                let address = SessionAddress {
                    node: source.node.clone(),
                    session,
                };
                let start = TabStart {
                    notice: warning,
                    replaces: replace.then_some(source),
                    ..TabStart::default()
                };
                self.open_remote(index, address, start);
            }
            Err(error) => self.sessions[index]
                .app
                .flash(format!("{IMPLEMENT_FAILED}: {error}")),
        }
    }

    /// Puts the remote tab an attachment opened beside the others and focuses it, or says why
    /// it could not open. One that opens a dropped tab again takes the tab's place, or leaves
    /// the tab saying why it could not.
    pub(super) fn land_attachment(&mut self, attached: Attached) {
        let address = attached.address.clone();
        let replacing = attached.start.replaces.as_ref().and_then(|source| {
            self.sessions
                .iter()
                .position(|runtime| runtime.remote.as_ref() == Some(source))
        });
        let dropped = self
            .position(address.session)
            .filter(|&index| self.sessions[index].reattaching);
        if attached.reopens.is_some() && dropped.is_none() {
            info!(%address, "a remote tab closed or opened again before its reopening landed");
            return;
        }
        let watch = attached.start.watch.clone();
        match (self.remote_runtime(attached), dropped) {
            (Ok((runtime, actions, notice)), dropped) => {
                let index = match (dropped, replacing) {
                    (Some(index), _) => self.replace_dropped(index, runtime),
                    (None, Some(index)) => {
                        self.replace_remote(index, runtime);
                        self.focused = index;
                        index
                    }
                    (None, None) => {
                        let index = self.push_runtime(runtime);
                        self.focused = index;
                        index
                    }
                };
                if let Some(notice) = notice {
                    self.sessions[index].app.flash(notice);
                }
                self.dispatch(index, actions);
            }
            (Err(error), Some(index)) => {
                warn!(%address, %error, "a remote tab's session did not open again");
                self.sessions[index]
                    .app
                    .flash(format!("{LINK_LOST}: {error}. {RETRY_ATTACH} {address}"));
            }
            (Err(error), None) => {
                warn!(%address, %error, watching = watch.is_some(), "a remote tab did not attach");
                let index = replacing.unwrap_or(self.focused);
                match watch {
                    Some(watch) => self.unwatchable(watch.opener, &watch.unavailable(&error)),
                    None => self.sessions[index]
                        .app
                        .flash(format!("{ATTACH_FAILED} {address}: {error}")),
                }
            }
        }
    }

    /// Puts `runtime` in the place of the tab at `index`, whose link dropped, with what the
    /// tab's composer held, and lets go of the tab's copy.
    fn replace_dropped(&mut self, index: usize, mut runtime: SessionRuntime) -> usize {
        runtime
            .app
            .input_box
            .set_state(self.sessions[index].app.input_box.take_state());
        self.replace_remote(index, runtime);
        index
    }

    fn replace_remote(&mut self, index: usize, runtime: SessionRuntime) {
        let SessionRuntime { handles, .. } = mem::replace(&mut self.sessions[index], runtime);
        smol::spawn(handles.detach()).detach();
        self.sessions[index].install_peer();
        self.sessions[index].sync_link(self.linked.as_ref());
        self.refresh_link_status();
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
    /// them in the order they stood, for the next generation of the loop to attach again. A tab
    /// that only watched a commission closes, as attaching it again would take control.
    pub(super) fn detach_remote_tabs(&mut self) -> Vec<SessionAddress> {
        let mut detached: Vec<_> = (0..self.sessions.len())
            .rev()
            .filter_map(|index| {
                let watching = self.sessions[index].app.commission_watch.is_some();
                self.detach(index).filter(|_| !watching)
            })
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
            start:
                TabStart {
                    draft,
                    notice,
                    watch,
                    ..
                },
            reopens,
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
        let lease = match reopens {
            Some(lease) => lease,
            None => self
                .ctx
                .attachments
                .lease(&self.ctx.storage, address.session)?,
        };
        let mut app = self
            .ctx
            .remote_app(session, &model, permissions, handles.mcp_reader())?;
        handles.attach_app(&mut app);
        app.commission_watch = watch;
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
    #[cfg(unix)]
    mod remote_peers;
    #[cfg(unix)]
    mod running;

    #[cfg(unix)]
    use std::collections::HashMap;
    #[cfg(unix)]
    use std::fs;
    use std::path::PathBuf;
    #[cfg(unix)]
    use std::slice;
    #[cfg(unix)]
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    #[cfg(unix)]
    use std::sync::{OnceLock, Weak};
    use std::time::{Duration, Instant};

    #[cfg(unix)]
    use caudra_acp::native::{
        FORK_ADOPTION_INTENT, HostPlanHandoff, IMPLEMENT_INTENT, NO_HOST_LUA, Resolving,
    };
    #[cfg(unix)]
    use caudra_acp::{AcpHost, HostLua, NativeAttachment, Open, Publication, TabParams};
    use caudra_agent::McpSnapshotReader;
    #[cfg(unix)]
    use caudra_agent::mcp::config::{McpConfig, RawServerConfig, RawStdioFields, RawTransport};
    #[cfg(unix)]
    use caudra_agent::mcp::resources::ResourceLists;
    #[cfg(unix)]
    use caudra_agent::mcp::{completing_stub_session, start_with_config};
    use caudra_agent::native::{
        WireDirectory, WireDirectoryNode, WireDirectorySession, WirePaneState,
    };
    use caudra_agent::peers::ReleaseWhen;
    #[cfg(unix)]
    use caudra_agent::projects::client_space;
    #[cfg(unix)]
    use caudra_agent::session::control::{
        ForkDraft, ForkedSession, HostFork, HostImplemented, QueuedMessage,
    };
    #[cfg(unix)]
    use caudra_agent::tools::native::plan::PlanTarget;
    #[cfg(unix)]
    use caudra_agent::{AgentConfig, AgentEvent, AgentMode, Envelope, McpHandle, SubagentInfo};
    #[cfg(unix)]
    use caudra_config::mcp::DEFAULT_TIMEOUT_MS;
    #[cfg(unix)]
    use caudra_config::spaces::SpaceContext;
    use caudra_lua::LuaCommandReader;
    #[cfg(unix)]
    use caudra_providers::provider::Provider;
    #[cfg(unix)]
    use caudra_providers::{HistoryItemKind, Message};
    #[cfg(unix)]
    use caudra_storage::StateDir;
    use caudra_storage::id::{AgentId, CommissionId, SessionId};
    use caudra_storage::messages::{Approval, Commission, CommissionLive, CommissionState};
    #[cfg(unix)]
    use caudra_storage::sessions::{SessionLease, StoredMode};
    #[cfg(unix)]
    use caudra_storage::spaces::GENERAL;
    #[cfg(unix)]
    use caudra_storage::version::UpdateChannel;
    use caudra_terminal_host::status::PaneState;
    use crossterm::event::KeyCode;
    use flume::Sender;
    use futures_lite::future::Boxed;
    #[cfg(unix)]
    use serde_json::{from_value, json};
    #[cfg(unix)]
    use tempfile::TempDir;
    use test_case::test_case;

    use super::super::watch::{CommissionDesk, DeskError, OwnerCommission};
    #[cfg(unix)]
    use super::{
        ATTACH_FAILED, DETACHED, FORK_FAILED, ForkedOnHost, IMPLEMENT_FAILED, LINK_LOST,
        NOT_REMOTE, REOPENED, RUNS_ELSEWHERE,
    };
    use super::{
        ATTACH_USAGE, Access, AttachLister, Attachments, DETAIL_SEPARATOR, MOVE_FAILED,
        NO_ATTACHER, NO_MOVER, NOT_LISTED, ServerMover, SessionAddress, TabAttacher, completions,
    };
    #[cfg(unix)]
    use crate::agent::AgentHandles;
    #[cfg(unix)]
    use crate::app::App;
    use crate::app::Msg;
    #[cfg(unix)]
    use crate::app::step::Landed;
    #[cfg(unix)]
    use crate::app::tests::{PendingProvider, plan_app, rendered, test_app};
    use crate::components::attach_picker::state_words;
    use crate::components::command::{CommandPalette, SourceValue};
    use crate::components::commission_watch::{
        CommissionWatch, GUIDED, LIVE_VIEW_READ_ONLY_UNSUPPORTED, NO_STEERING, NOT_WATCHING, Steer,
        UNAVAILABLE, Unavailable, WatchRequest,
    };
    #[cfg(unix)]
    use crate::components::commission_watch::{UNKNOWN_MACHINE, UNTRUSTED, WHOLE_SESSION};
    #[cfg(unix)]
    use crate::components::status_bar::StatusBarHitTarget;
    use crate::components::{Action, key};
    #[cfg(unix)]
    use crate::components::{ExitRequest, PlanHandoff, Status, test_model};
    #[cfg(unix)]
    use crate::event_loop::canonical_cwd;
    use crate::event_loop::config_reload::tests::tab_roots_only;
    #[cfg(unix)]
    use crate::event_loop::tests::{captured_plan_action, change_general, plan_spawn_context};
    use crate::event_loop::tests::{
        drive_while, idle_runtime_with_context, quiet_event_loop, undrawn_terminal,
    };
    use crate::event_loop::{EventLoop, SpawnCtx};
    #[cfg(unix)]
    use crate::test_host::{
        RemoteLinks, Tab, host_tab_on, remote_opener, remote_opener_cut, serving_host,
    };
    #[cfg(unix)]
    use crate::{AppSession, RunOutcome, TabOpener, finish_run};

    const NODE: &str = "node-key";
    #[cfg(unix)]
    const BLOCKED_PROFILE: &str = "terse";
    #[cfg(unix)]
    const HOSTED_PROMPT: &str = "what the host's session holds";
    #[cfg(unix)]
    const NEVER_LANDED: &str = "the remote tab never opened";
    #[cfg(unix)]
    const ELSEWHERE: &str = "/elsewhere";
    const SERVER_REFUSAL: &str = "The terminal holding this session kept it";
    #[cfg(unix)]
    const FORK_DRAFT: &str = "the prompt the fork left out";
    #[cfg(unix)]
    const FORK_WARNING: &str = "The plan was not copied";
    #[cfg(unix)]
    const COMPOSED: &str = "what the tab was writing when its link dropped";
    const NODE_LABEL: &str = "laptop";
    const LISTED_TITLE: &str = "Fix the parser";
    const ATTACH_COMMAND: &str = "/attach";
    const LIST_REFUSAL: &str = "no hub answered";
    const PREFIX_CHARS: usize = 3;
    const PASS_DEADLINE: Duration = Duration::from_secs(5);
    #[cfg(unix)]
    const IDLE_PASSES: usize = 8;
    #[cfg(unix)]
    const HOSTED_MCP_PROMPT: &str = "review";
    #[cfg(unix)]
    const HOSTED_MCP_SERVER: &str = "docs";
    #[cfg(unix)]
    const MCP_CHANGE_UNSEEN: &str =
        "a remote tab must show its host's MCP servers and follow them when they change";
    #[cfg(unix)]
    const GUIDED_TASK: &str = "guided-task";
    #[cfg(unix)]
    const GUIDANCE: &str = "check the parser too";
    #[cfg(unix)]
    const GUIDANCE_UNLISTED: &str = "a remote tab must list its host's task guidance once it opens";
    #[cfg(unix)]
    const RESTART_LOST_ATTACHMENTS: &str =
        "an update must retain the current remote session addresses";
    #[cfg(unix)]
    const NODE_UNREACHABLE: &str = "node is unreachable";
    #[cfg(unix)]
    const IMPLEMENT_NEVER_LANDED: &str = "the host's implementation never reached the remote tab";
    #[cfg(unix)]
    const IMPLEMENT_PLAN_FILE: &str = "implementation-plan.md";

    /// A session another process runs and shows its hubs, with what it holds so far.
    #[cfg(unix)]
    struct Hosted {
        host: Arc<AcpHost>,
        handles: AgentHandles,
        app: App,
        _publication: Publication,
    }

    #[cfg(unix)]
    impl Hosted {
        fn start() -> Self {
            Self::serving(None)
        }

        /// As [`Self::start`], with `servers` as the host's MCP servers.
        fn serving(servers: Option<McpHandle>) -> Self {
            Self::opened(
                Arc::new(PendingProvider),
                |_, tab| tab.servers = servers,
                AgentConfig::default(),
            )
        }

        /// As [`Self::start`], its session answered by `provider` under `config`, with the app
        /// and tab `prepare` readied.
        fn opened(
            provider: Arc<dyn Provider>,
            prepare: impl FnOnce(&mut App, &mut Tab),
            config: AgentConfig,
        ) -> Self {
            let mut app = test_app();
            crate::push_history_message(
                app.state.session_mut(),
                Message::user(HOSTED_PROMPT.into()),
            );
            let mut tab = Tab::new(&app.storage, &app, provider);
            let host = serving_host(app.storage.clone(), test_model());
            tab.opener = host_tab_on(&host);
            prepare(&mut app, &mut tab);
            let handles = tab.open_app(&app, config);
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
            attacher_over(remote_opener(&self.host))
        }

        /// [`Self::attacher`], over links the test drops, counting each attach in `asked`.
        fn cut_attacher(&self, asked: &Arc<AtomicUsize>) -> (TabAttacher, Arc<RemoteLinks>) {
            let (opener, links) = remote_opener_cut(&self.host);
            let attacher = attacher_over(opener);
            let asked = Arc::clone(asked);
            let counted: TabAttacher = Arc::new(move |address, tab, access| {
                asked.fetch_add(1, Ordering::SeqCst);
                attacher(address, tab, access)
            });
            (counted, links)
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

    #[cfg(unix)]
    fn attacher_over(opener: TabOpener) -> TabAttacher {
        Arc::new(move |address: SessionAddress, tab, _| {
            opener(
                Open::Running {
                    session: address.session,
                },
                tab,
            )
        })
    }

    /// Runs the loop's wakes and its per-pass work, which notices a dropped link, while `busy`.
    fn drive_passes_while(event_loop: &mut EventLoop<'_>, busy: impl Fn(&EventLoop<'_>) -> bool) {
        let deadline = Instant::now() + PASS_DEADLINE;
        while busy(event_loop) && Instant::now() < deadline {
            if let Some(wake) = event_loop.next_wake(PASS_DEADLINE) {
                event_loop.handle_wake(wake).unwrap();
            }
            let _ = event_loop.drain_channels().unwrap();
        }
    }

    fn with_loop(
        attacher: Option<TabAttacher>,
        mover: Option<ServerMover>,
        run: impl FnOnce(&mut EventLoop<'_>),
    ) {
        let (runtime, mut ctx): (_, SpawnCtx) = idle_runtime_with_context();
        ctx.attachments = Attachments::new(attacher, None, mover);
        let reload = tab_roots_only(&PathBuf::from(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);
        run(&mut event_loop);
    }

    #[cfg(unix)]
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

    #[cfg(unix)]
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

    /// The permissions a remote tab starts from are in a space of this process, and its session
    /// works in one of its host.
    #[cfg(unix)]
    #[test]
    fn an_attached_tab_names_no_space() {
        let hosted = Hosted::start();
        with_loop(Some(hosted.attacher()), None, |event_loop| {
            let storage = event_loop.ctx.storage.clone();
            change_general(&storage, |general| general.paused = true);
            let space = SpaceContext::enter(&storage, None, GENERAL).unwrap();
            event_loop.ctx.permissions.enter(&space);
            attach(event_loop, &hosted.address());

            let named = [0, 1].map(|index| {
                event_loop.focused = index;
                let _ = event_loop.tick();
                let app = &mut event_loop.sessions[index].app;
                let _ = rendered(app);
                app.status_hits
                    .iter()
                    .any(|hit| hit.target == StatusBarHitTarget::Space)
            });

            assert_eq!(named, [true, false]);
        });
        hosted.stop();
    }

    /// Its host asks the space the session works in there.
    #[cfg(unix)]
    #[test]
    fn an_attached_tab_is_held_to_no_space_of_this_process() {
        let hosted = Hosted::start();
        let folder = TempDir::new().unwrap();
        with_loop(Some(hosted.attacher()), None, |event_loop| {
            let storage = event_loop.ctx.storage.clone();
            change_general(&storage, |general| {
                let limits = json!({"profiles": {"except": [BLOCKED_PROFILE]}});
                general.limits = from_value(limits).unwrap();
            });
            let enter = |space| SpaceContext::enter(&storage, None, space).unwrap();
            event_loop.ctx.permissions.enter(&enter(GENERAL));
            attach(event_loop, &hosted.address());

            let blocked = [0, 1].map(|index| {
                event_loop.sessions[index]
                    .profile_switch_needed(BLOCKED_PROFILE, &event_loop.ctx)
                    .is_err()
            });
            assert_eq!(blocked, [true, false]);

            let client = client_space(&storage, folder.path());
            let process = event_loop.ctx.permissions.project_cwd();
            for (index, space) in [(0, client), (1, GENERAL)] {
                let app = &mut event_loop.sessions[index].app;
                app.permissions.enter(&enter(space));
                app.state.session_mut().cwd = process.to_string_lossy().into_owned();
            }
            event_loop.change_working_directory(0, folder.path().to_owned());
            let step = event_loop.sessions[0].app.step.as_ref().unwrap();
            let Landed::Reserved(reserved) = step.wait() else {
                panic!("another step landed");
            };
            assert_eq!(reserved.map(|held| held.len()), Ok(2));
        });
        hosted.stop();
    }

    /// The folder belongs to the space of the other tab.
    #[cfg(unix)]
    #[test]
    fn a_tab_stays_where_it_is_when_its_host_refuses_the_folder() {
        let hosted = Hosted::start();
        let folder = TempDir::new().unwrap();
        let destination = canonical_cwd(folder.path()).unwrap();
        with_loop(Some(hosted.attacher()), None, |event_loop| {
            attach(event_loop, &hosted.address());
            let storage = event_loop.ctx.storage.clone();
            let client = client_space(&storage, &destination);
            let client = SpaceContext::enter(&storage, None, client).unwrap();
            event_loop.sessions[0].app.permissions.enter(&client);
            let process = event_loop.ctx.permissions.project_cwd();
            for runtime in &mut event_loop.sessions {
                runtime.app.state.session_mut().cwd = process.to_string_lossy().into_owned();
            }

            assert!(event_loop.change_working_directory_now(0, destination.clone()));

            let folders = [0, 1]
                .map(|index| PathBuf::from(&event_loop.sessions[index].app.state.session.cwd));
            assert_eq!(folders, [destination, process]);
        });
        hosted.stop();
    }

    #[cfg(unix)]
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

    #[cfg(unix)]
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

    #[cfg(unix)]
    fn new_session(_: &mut App) -> Action {
        Action::RequestNewSession
    }

    #[cfg(unix)]
    fn hosted_handoff(planner: &mut App, hosted: &Hosted) -> PlanHandoff {
        plan_spawn_context(planner);
        let mut handoff = captured_plan_action(planner);
        let path = PathBuf::from(&hosted.app.state.session.cwd).join(IMPLEMENT_PLAN_FILE);
        fs::write(&path, &handoff.content).unwrap();
        handoff.target = PlanTarget::Local(path);
        handoff
    }

    #[cfg(unix)]
    #[test_case(new_session; "new_session")]
    fn a_remote_tab_refuses_a_fresh_session_and_keeps_its_hosts(asked: fn(&mut App) -> Action) {
        let hosted = Hosted::start();
        let address = hosted.address();
        let mut planner = plan_app();
        let action = asked(&mut planner);

        with_loop(Some(hosted.attacher()), None, |event_loop| {
            attach(event_loop, &address);
            let mode = event_loop.sessions[1].app.state.mode;

            event_loop.dispatch(1, vec![action]);

            assert_eq!(event_loop.sessions.len(), 2);
            assert_eq!(flashed(event_loop, 1).as_deref(), Some(RUNS_ELSEWHERE));
            let remote = &event_loop.sessions[1];
            assert_eq!(remote.remote.as_ref(), Some(&address));
            assert_eq!(remote.id(), address.session);
            assert_eq!(remote.app.state.mode, mode);
            assert_eq!(
                Hosted::transcript(&remote.app),
                Hosted::transcript(&hosted.app)
            );
        });
        hosted.stop();
    }

    #[cfg(unix)]
    struct PlanHost {
        params: TabParams,
        warning: bool,
        storage: StateDir,
        host: Arc<OnceLock<Weak<AcpHost>>>,
        publications: Arc<Mutex<Vec<(NativeAttachment, Publication)>>>,
    }

    #[cfg(unix)]
    impl HostLua for PlanHost {
        fn click(&self, _: u64, _: usize) -> Resolving<bool> {
            Box::pin(async { Ok(false) })
        }

        fn adopt_fork(&self, _: ForkedSession) -> Resolving<SessionId> {
            Box::pin(async { Err(NO_HOST_LUA.into()) })
        }

        fn implement(&self, handoff: HostPlanHandoff) -> Resolving<HostImplemented> {
            let host = self.host.get().unwrap().upgrade().unwrap();
            let session = AppSession::new(&test_model().spec(), &handoff.cwd.to_string_lossy());
            let lease = Arc::new(SessionLease::acquire(&self.storage, session.id).unwrap());
            let opening = host.open_native(
                Open::Attach {
                    session: Box::new(session),
                    lease,
                    cwd: handoff.cwd.clone(),
                    plan: Some(handoff.plan.target.clone()),
                },
                self.params.clone(),
            );
            let warning = self.warning.then(|| FORK_WARNING.to_owned());
            let publications = self.publications.clone();
            Box::pin(async move {
                let attachment = opening.await.map_err(|error| error.to_string())?;
                let session = attachment
                    .events
                    .snapshot
                    .session_id
                    .expect(IMPLEMENT_NEVER_LANDED);
                let publication = host
                    .publisher()
                    .publish(session, AgentMode::Build)
                    .await
                    .map_err(|error| error.to_string())?;
                let starts = attachment.reads.tab_reports.run_starts.subscribe();
                attachment
                    .reads
                    .queue
                    .prompt(handoff.input)
                    .map_err(|error| error.to_string())?;
                while !matches!(
                    attachment
                        .events
                        .recv_async()
                        .await
                        .map_err(|error| error.to_string())?
                        .event,
                    AgentEvent::QueueItemConsumed { .. } | AgentEvent::QueueBatchConsumed { .. }
                ) {}
                starts
                    .recv_async()
                    .await
                    .map_err(|error| error.to_string())?;
                publications.lock().unwrap().push((attachment, publication));
                Ok(HostImplemented { session, warning })
            })
        }
    }

    #[cfg(unix)]
    #[test_case(false, false; "idle_tab_switches_session")]
    #[test_case(true, false; "busy_tab_opens_another_tab")]
    #[test_case(false, true; "host_warning_is_shown")]
    fn a_remote_clear_and_implement_runs_on_its_host(busy: bool, warning: bool) {
        let host = Arc::new(OnceLock::new());
        let publications = Arc::new(Mutex::new(Vec::new()));
        let hosted = Hosted::opened(
            Arc::new(PendingProvider),
            |app, tab| {
                let opener = tab.opener.clone();
                let storage = app.storage.clone();
                let host = host.clone();
                let publications = publications.clone();
                tab.opener = Arc::new(move |open, mut params| {
                    params.host_lua = Some(Arc::new(PlanHost {
                        params: params.clone(),
                        warning,
                        storage: storage.clone(),
                        host: host.clone(),
                        publications: publications.clone(),
                    }));
                    opener(open, params)
                });
            },
            AgentConfig::default(),
        );
        host.set(Arc::downgrade(&hosted.host)).unwrap();
        let address = hosted.address();
        let mut planner = plan_app();
        let handoff = hosted_handoff(&mut planner, &hosted);
        let header = handoff.header.clone();
        let content = handoff.content.clone();
        with_loop(Some(hosted.attacher()), None, |event_loop| {
            attach(event_loop, &address);
            if busy {
                let mut other = plan_app();
                plan_spawn_context(&mut other);
                let actions = event_loop.sessions[1]
                    .app
                    .finish_plan_handoff(captured_plan_action(&mut other));
                event_loop.dispatch(1, actions);
                drive_passes_while(event_loop, |event_loop| {
                    event_loop.sessions[1].app.status != Status::Streaming
                        || !event_loop.sessions[1].handles.queue.sender().is_empty()
                });
                assert_eq!(event_loop.sessions[1].app.status, Status::Streaming);
                assert!(event_loop.sessions[1].handles.queue.sender().is_empty());
                assert!(hosted.handles.queue.sender().is_processing());
            }
            event_loop.dispatch(1, vec![Action::ClearAndImplement(Box::new(handoff))]);
            drive_passes_while(event_loop, |event_loop| {
                event_loop
                    .sessions
                    .last()
                    .is_some_and(|runtime| runtime.id() == address.session)
                    && flashed(event_loop, 1).is_none()
            });
            assert_eq!(
                event_loop.sessions.len(),
                if busy { 3 } else { 2 },
                "{IMPLEMENT_NEVER_LANDED}: {:?}",
                flashed(event_loop, 1)
            );
            let index = event_loop.sessions.len() - 1;
            assert_ne!(
                event_loop.sessions[index].id(),
                address.session,
                "{IMPLEMENT_NEVER_LANDED}: {:?}",
                flashed(event_loop, 1)
            );
            assert_eq!(
                event_loop.sessions[index]
                    .remote
                    .as_ref()
                    .map(|address| address.node.as_str()),
                Some(NODE)
            );
            drive_passes_while(event_loop, |event_loop| {
                !Hosted::transcript(&event_loop.sessions[index].app).contains(&header)
                    || event_loop.sessions[index].app.status != Status::Streaming
            });
            let implemented = &event_loop.sessions[index];
            assert!(Hosted::transcript(&implemented.app).contains(&header));
            let expected = format!("{header}\n\n{content}");
            let history = implemented.app.shared_history.as_ref().unwrap().load_full();
            assert!(history.messages.iter().any(|message| {
                matches!(&message.kind, HistoryItemKind::User { text, .. } if text == &expected)
            }));
            assert!(publications.lock().unwrap().iter().any(|(attachment, _)| {
                attachment.events.snapshot.session_id == Some(implemented.id())
                    && attachment.reads.queue.sender().is_processing()
            }));
            assert_eq!(implemented.app.status, Status::Streaming);
            assert_eq!(event_loop.focused, index);
            assert_eq!(
                flashed(event_loop, index),
                warning.then(|| FORK_WARNING.to_owned())
            );
            if busy {
                assert_eq!(event_loop.sessions[1].remote.as_ref(), Some(&address));
            } else {
                assert!(!Hosted::transcript(&hosted.app).contains(&header));
            }
        });
        hosted.stop();
    }

    #[cfg(unix)]
    #[test]
    fn a_remote_clear_and_implement_refusal_keeps_the_source_tab() {
        let hosted = Hosted::start();
        let address = hosted.address();
        let mut planner = plan_app();
        let action = Action::ClearAndImplement(Box::new(hosted_handoff(&mut planner, &hosted)));
        with_loop(Some(hosted.attacher()), None, |event_loop| {
            attach(event_loop, &address);
            let mode = event_loop.sessions[1].app.state.mode;
            event_loop.dispatch(1, vec![action]);
            drive_while(event_loop, |event_loop| flashed(event_loop, 1).is_none());
            assert_eq!(
                flashed(event_loop, 1),
                Some(format!(
                    "{IMPLEMENT_FAILED}: {IMPLEMENT_INTENT} {NO_HOST_LUA}"
                ))
            );
            assert_eq!(event_loop.sessions.len(), 2);
            assert_eq!(event_loop.sessions[1].remote.as_ref(), Some(&address));
            assert_eq!(event_loop.sessions[1].app.state.mode, mode);
            assert_eq!(
                Hosted::transcript(&event_loop.sessions[1].app),
                Hosted::transcript(&hosted.app)
            );
        });
        hosted.stop();
    }

    #[cfg(unix)]
    #[test]
    fn a_remote_tabs_plain_implement_runs_on_its_host() {
        let hosted = Hosted::start();
        let address = hosted.address();
        let mut planner = plan_app();
        plan_spawn_context(&mut planner);
        let handoff = captured_plan_action(&mut planner);
        let header = handoff.header.clone();

        with_loop(Some(hosted.attacher()), None, |event_loop| {
            attach(event_loop, &address);

            let actions = event_loop.sessions[1].app.finish_plan_handoff(handoff);
            event_loop.dispatch(1, actions);
            drive_passes_while(event_loop, |_| {
                !Hosted::transcript(&hosted.app).contains(&header)
            });

            assert!(Hosted::transcript(&hosted.app).contains(&header));
            assert_eq!(event_loop.sessions.len(), 2);
            assert_eq!(event_loop.sessions[1].id(), address.session);
            assert_eq!(flashed(event_loop, 1), None);
        });
        hosted.stop();
    }

    /// R-CMCP: a remote tab offers the prompts of the MCP servers its host runs, never those of
    /// its own process.
    #[cfg(unix)]
    #[test]
    fn a_remote_tab_offers_its_hosts_mcp_prompts() {
        let servers =
            completing_stub_session(ResourceLists::default(), HOSTED_MCP_PROMPT, &[], &[]);
        let offered: Vec<String> = servers
            .reader()
            .load()
            .prompts
            .iter()
            .map(|prompt| format!("/{}", prompt.display_name))
            .collect();
        let hosted = Hosted::serving(Some(McpHandle::clone(&servers)));
        let address = hosted.address();

        with_loop(Some(hosted.attacher()), None, |event_loop| {
            attach(event_loop, &address);
            drive_passes_while(event_loop, |event_loop| {
                event_loop.sessions[1]
                    .handles
                    .mcp_reader()
                    .load()
                    .prompts
                    .is_empty()
            });
            let palette = &mut event_loop.sessions[1].app.command_palette;
            palette.sync_typed("/", false);

            assert!(!offered.is_empty());
            for prompt in &offered {
                assert!(palette.find_mcp_prompt(prompt).is_some(), "{prompt}");
            }
        });
        hosted.stop();
    }

    /// R-CMCP: a remote tab follows its host's MCP servers as they change, with nothing else on
    /// the link to carry the change.
    #[cfg(unix)]
    #[test]
    fn a_remote_tab_follows_its_hosts_mcp_servers_as_they_change() {
        let idle = RawServerConfig {
            enabled: false,
            timeout: DEFAULT_TIMEOUT_MS,
            transport: RawTransport::Stdio(RawStdioFields {
                command: Vec::new(),
                ..RawStdioFields::default()
            }),
        };
        let config = McpConfig {
            mcp: HashMap::from([(HOSTED_MCP_SERVER.to_owned(), idle)]),
            ..McpConfig::default()
        };
        let servers = start_with_config(config, &SpaceContext::detached()).unwrap();
        let hosted = Hosted::serving(Some(McpHandle::clone(&servers)));
        let address = hosted.address();
        let remote_servers = |event_loop: &EventLoop<'_>| {
            event_loop.sessions[1]
                .handles
                .mcp_reader()
                .load()
                .infos
                .len()
        };
        let mut followed = (0, 0);

        with_loop(Some(hosted.attacher()), None, |event_loop| {
            attach(event_loop, &address);
            drive_passes_while(event_loop, |event_loop| remote_servers(event_loop) == 0);
            followed.0 = remote_servers(event_loop);
            servers.reload(McpConfig::default());
            drive_passes_while(event_loop, |event_loop| remote_servers(event_loop) != 0);
            followed.1 = remote_servers(event_loop);
        });
        hosted.stop();
        smol::block_on(servers.shutdown());

        assert_eq!(followed, (1, 0), "{MCP_CHANGE_UNSEEN}");
    }

    #[cfg(unix)]
    #[test]
    fn a_shutdown_names_the_remote_tabs_and_keeps_only_its_own() {
        let hosted = Hosted::start();
        let address = hosted.address();
        let (runtime, mut ctx) = idle_runtime_with_context();
        ctx.attachments = Attachments::new(Some(hosted.attacher()), None, None);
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

    #[cfg(unix)]
    #[test_case(false; "reattaches_to_host")]
    #[test_case(true; "unreachable_node_never_becomes_local")]
    fn update_restart_restores_attached_tabs(unreachable: bool) {
        let hosted = Hosted::start();
        let address = hosted.address();
        let (runtime, mut ctx) = idle_runtime_with_context();
        ctx.attachments = Attachments::new(Some(hosted.attacher()), None, None);
        let own = runtime.id();
        let reload = tab_roots_only(&PathBuf::from(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);
        attach(&mut event_loop, &address);
        event_loop.focused_app().exit_request = ExitRequest::Update(UpdateChannel::Stable);
        let report = event_loop.shutdown(PaneState::Idle).unwrap();
        let RunOutcome::Update { tabs, attached, .. } = finish_run(report, StoredMode::Build)
        else {
            panic!("{RESTART_LOST_ATTACHMENTS}");
        };
        assert_eq!(
            tabs.iter().map(|tab| tab.session.id).collect::<Vec<_>>(),
            [own]
        );
        assert_eq!(
            attached.as_slice(),
            slice::from_ref(&address),
            "{RESTART_LOST_ATTACHMENTS}"
        );
        drop(tabs);

        let attacher: TabAttacher = if unreachable {
            Arc::new(|_, _, _| Box::pin(async { Err(NODE_UNREACHABLE.into()) }))
        } else {
            hosted.attacher()
        };
        with_loop(Some(attacher), None, |event_loop| {
            let local = event_loop.sessions[0].id();
            for address in attached {
                event_loop.attach_session(0, address);
            }
            drive_while(event_loop, |event_loop| {
                event_loop.sessions.len() == 1 && flashed(event_loop, 0).is_none()
            });
            assert_eq!(event_loop.sessions[0].id(), local);
            if unreachable {
                assert_eq!(event_loop.sessions.len(), 1);
                assert_eq!(
                    flashed(event_loop, 0),
                    Some(format!("{ATTACH_FAILED} {address}: {NODE_UNREACHABLE}"))
                );
            } else {
                assert_eq!(event_loop.sessions.len(), 2, "{NEVER_LANDED}");
                assert_eq!(event_loop.sessions[1].remote.as_ref(), Some(&address));
                assert!(Hosted::transcript(&event_loop.sessions[1].app).contains(HOSTED_PROMPT));
            }
            let stored = event_loop.workspace_tabs_snapshot().unwrap().tabs;
            assert_eq!(stored.open, [local]);
        });
        hosted.stop();
    }

    #[test]
    fn attaching_without_a_link_says_what_it_needs() {
        with_loop(None, None, |event_loop| {
            event_loop.dispatch(
                0,
                vec![Action::Attach(SessionAddress {
                    node: NODE.to_owned(),
                    session: SessionId::generate(),
                })],
            );

            assert_eq!(event_loop.sessions.len(), 1);
            assert_eq!(flashed(event_loop, 0).as_deref(), Some(NO_ATTACHER));
        });
    }

    /// Answers every ask with `listed`.
    fn lister(listed: Result<WireDirectory, String>) -> AttachLister {
        Arc::new(move || {
            let listed = listed.clone();
            Box::pin(async move { listed })
        })
    }

    /// What a hub lists when `address` is the one session the process may attach to.
    fn listing(address: &SessionAddress) -> WireDirectory {
        WireDirectory {
            nodes: vec![WireDirectoryNode {
                node: address.node.clone(),
                label: Some(NODE_LABEL.to_owned()),
                sessions: vec![WireDirectorySession {
                    session: address.session,
                    title: LISTED_TITLE.to_owned(),
                    state: Some(WirePaneState::Idle),
                }],
            }],
        }
    }

    fn with_listing_loop(
        attacher: Option<TabAttacher>,
        lister: Option<AttachLister>,
        run: impl FnOnce(&mut EventLoop<'_>),
    ) {
        let (runtime, mut ctx): (_, SpawnCtx) = idle_runtime_with_context();
        ctx.attachments = Attachments::new(attacher, lister, None);
        let reload = tab_roots_only(&PathBuf::from(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);
        let app = &mut event_loop.sessions[0].app;
        app.command_palette = CommandPalette::new(
            Arc::from([]),
            McpSnapshotReader::empty(),
            LuaCommandReader::empty(),
            app.features,
        );
        run(&mut event_loop);
    }

    fn press(event_loop: &mut EventLoop<'_>, code: KeyCode) {
        let actions = event_loop.sessions[0].handle_native_input(Msg::Key(key(code)));
        event_loop.dispatch(0, actions);
    }

    fn type_text(event_loop: &mut EventLoop<'_>, text: &str) {
        for typed in text.chars() {
            press(event_loop, KeyCode::Char(typed));
        }
    }

    #[cfg(unix)]
    #[test]
    fn attach_alone_opens_the_picker_and_its_choice_opens_in_a_remote_tab() {
        let hosted = Hosted::start();
        let address = hosted.address();

        with_listing_loop(
            Some(hosted.attacher()),
            Some(lister(Ok(listing(&address)))),
            |event_loop| {
                type_text(event_loop, ATTACH_COMMAND);
                press(event_loop, KeyCode::Enter);
                drive_while(event_loop, |event_loop| {
                    !event_loop.sessions[0].app.attach_picker.is_open()
                });
                press(event_loop, KeyCode::Enter);
                drive_while(event_loop, |event_loop| event_loop.sessions.len() == 1);

                assert_eq!(event_loop.sessions.len(), 2, "{NEVER_LANDED}");
                assert_eq!(event_loop.sessions[1].remote.as_ref(), Some(&address));
                assert!(!event_loop.sessions[0].app.attach_picker.is_open());
            },
        );
        hosted.stop();
    }

    #[test_case(None, NO_ATTACHER ; "without_a_link")]
    #[test_case(Some(lister(Err(LIST_REFUSAL.to_owned()))), &format!("{NOT_LISTED}: {LIST_REFUSAL}") ; "when_the_hubs_list_nothing")]
    fn attach_alone_says_why_it_opens_no_picker(lister: Option<AttachLister>, why: &str) {
        with_listing_loop(None, lister, |event_loop| {
            event_loop.dispatch(0, vec![Action::PickAttachable]);
            drive_while(event_loop, |event_loop| flashed(event_loop, 0).is_none());

            assert_eq!(flashed(event_loop, 0).as_deref(), Some(why));
            assert!(!event_loop.sessions[0].app.attach_picker.is_open());
        });
    }

    #[test]
    fn a_completion_describes_its_session_by_node_title_and_state() {
        let address = SessionAddress {
            node: NODE.to_owned(),
            session: SessionId::generate(),
        };

        let offered = completions(&listing(&address));

        let described = [
            NODE_LABEL,
            LISTED_TITLE,
            state_words(Some(PaneState::Idle)).unwrap(),
        ]
        .join(DETAIL_SEPARATOR);
        assert_eq!(offered, [SourceValue::new(address.to_string(), described)]);
    }

    #[test]
    fn a_typed_prefix_completes_to_a_listed_sessions_address() {
        let address = SessionAddress {
            node: NODE.to_owned(),
            session: SessionId::generate(),
        };

        with_listing_loop(None, Some(lister(Ok(listing(&address)))), |event_loop| {
            type_text(
                event_loop,
                &format!("{ATTACH_COMMAND} {}", &NODE[..PREFIX_CHARS]),
            );
            let _ = event_loop.drain_channels().unwrap();
            drive_passes_while(event_loop, |event_loop| {
                event_loop.sessions[0].app.command_palette.ghost().is_none()
            });
            press(event_loop, KeyCode::Tab);

            assert_eq!(
                event_loop.sessions[0].app.active_input_text().trim_end(),
                format!("{ATTACH_COMMAND} {address}")
            );
        });
    }

    /// Hands the session it is asked to move to the server as `landed` says, telling `asked`
    /// what it was asked.
    fn mover(
        landed: Result<SessionAddress, String>,
        asked: Sender<(SessionId, ReleaseWhen)>,
    ) -> ServerMover {
        Arc::new(move |session, when| {
            let _ = asked.send((session, when));
            let landed = landed.clone();
            Box::pin(async move { landed })
        })
    }

    #[cfg(unix)]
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
    #[cfg(unix)]
    #[test]
    fn a_fork_the_host_made_opens_in_a_remote_tab_with_its_draft_and_warning() {
        let hosted = Hosted::start();
        let fork = hosted.address();
        let source = SessionAddress {
            node: NODE.to_owned(),
            session: SessionId::generate(),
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
    #[cfg(unix)]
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

    /// A remote tab whose link dropped opens its session again in its own place: the tab shows
    /// the transcript its host holds, keeps what its composer held and where focus was, and
    /// says what happened.
    #[cfg(unix)]
    #[test]
    fn a_remote_tab_whose_link_dropped_opens_its_session_again_in_place() {
        let hosted = Hosted::start();
        let address = hosted.address();
        let asked = Arc::new(AtomicUsize::new(0));
        let (attacher, links) = hosted.cut_attacher(&asked);

        with_loop(Some(attacher), None, |event_loop| {
            attach(event_loop, &address);
            event_loop.sessions[1]
                .app
                .input_box
                .set_input(COMPOSED.into());
            event_loop.focused = 0;

            links.cut();
            drive_passes_while(event_loop, |event_loop| {
                flashed(event_loop, 1).as_deref() != Some(REOPENED)
            });

            assert_eq!(flashed(event_loop, 1).as_deref(), Some(REOPENED));
            assert_eq!(asked.load(Ordering::SeqCst), 2);
            assert_eq!((event_loop.sessions.len(), event_loop.focused), (2, 0));
            let reopened = &event_loop.sessions[1];
            assert_eq!(reopened.remote.as_ref(), Some(&address));
            assert!(!reopened.reattaching && !reopened.handles.is_finished());
            assert_eq!(reopened.app.input_box.expanded_text(), COMPOSED);
            assert_eq!(
                Hosted::transcript(&reopened.app),
                Hosted::transcript(&hosted.app)
            );
        });
        hosted.stop();
    }

    /// Whether `app` lists [`GUIDANCE`] waiting for [`GUIDED_TASK`], which its host runs.
    #[cfg(unix)]
    fn lists_guidance(app: &App) -> bool {
        app.queue
            .remote
            .as_ref()
            .and_then(|copy| copy.task_listing(GUIDED_TASK))
            .is_some_and(|listing| {
                listing
                    .items
                    .iter()
                    .map(|item| item.text.as_str())
                    .eq([GUIDANCE])
            })
    }

    /// A remote tab opened again lists its host's task guidance from the listing that follows
    /// the snapshot, as the tab did when it first opened.
    #[cfg(unix)]
    #[test]
    fn a_reopened_remote_tab_lists_task_guidance_again() {
        let hosted = Hosted::start();
        let address = hosted.address();
        let registry = hosted.app.task_guidance.clone().unwrap();
        let (steer_tx, _steer_rx) = caudra_agent::steering_queue();
        registry.observe_as_session(&Envelope {
            task: None,
            event: AgentEvent::TextDelta {
                text: GUIDANCE.into(),
            },
            subagent: Some(SubagentInfo {
                parent_tool_use_id: GUIDED_TASK.into(),
                task_id: GUIDED_TASK.into(),
                name: GUIDED_TASK.into(),
                prompt: None,
                model: None,
                thinking: None,
                fast: false,
                steer_tx: Some(steer_tx),
                control: None,
            }),
            run_id: 1,
        });
        let input = hosted.app.build_agent_input(&QueuedMessage {
            text: GUIDANCE.into(),
            images: Vec::new(),
            mentions: Vec::new(),
            commits: Vec::new(),
            paste_ranges: Vec::new(),
        });
        assert!(registry.guide(GUIDED_TASK, input, false, None).is_some());
        let asked = Arc::new(AtomicUsize::new(0));
        let (attacher, links) = hosted.cut_attacher(&asked);

        with_loop(Some(attacher), None, |event_loop| {
            attach(event_loop, &address);
            drive_passes_while(event_loop, |event_loop| {
                !lists_guidance(&event_loop.sessions[1].app)
            });
            let listed = lists_guidance(&event_loop.sessions[1].app);
            links.cut();
            drive_passes_while(event_loop, |event_loop| {
                flashed(event_loop, 1).as_deref() != Some(REOPENED)
                    || !lists_guidance(&event_loop.sessions[1].app)
            });

            assert!(listed, "{GUIDANCE_UNLISTED}");
            assert_eq!(flashed(event_loop, 1).as_deref(), Some(REOPENED));
            assert_eq!(asked.load(Ordering::SeqCst), 2);
            assert!(
                lists_guidance(&event_loop.sessions[1].app),
                "{GUIDANCE_UNLISTED}"
            );
        });
        hosted.stop();
    }

    /// A dropped tab whose host no longer serves its session stays, saying why it could not
    /// open the session again, and asks the host again only when told to attach.
    #[cfg(unix)]
    #[test]
    fn a_dropped_tab_the_host_refuses_says_why_and_asks_again_only_when_told() {
        let mut hosted = Hosted::start();
        let address = hosted.address();
        let asked = Arc::new(AtomicUsize::new(0));
        let (attacher, _links) = hosted.cut_attacher(&asked);

        with_loop(Some(attacher), None, |event_loop| {
            attach(event_loop, &address);

            hosted.handles.close();
            let lost = |event_loop: &EventLoop<'_>| {
                flashed(event_loop, 1).is_some_and(|flash| flash.starts_with(LINK_LOST))
            };
            drive_passes_while(event_loop, |event_loop| !lost(event_loop));
            for _ in 0..IDLE_PASSES {
                let _ = event_loop.drain_channels().unwrap();
            }
            let asked_once = asked.load(Ordering::SeqCst);
            event_loop.focused = 0;
            event_loop.dispatch(0, vec![Action::Attach(address.clone())]);

            assert!(lost(event_loop), "{:?}", flashed(event_loop, 1));
            assert_eq!(asked_once, 2);
            assert_eq!(asked.load(Ordering::SeqCst), 3);
            assert_eq!((event_loop.sessions.len(), event_loop.focused), (2, 1));
        });
        hosted.stop();
    }

    /// A dropped tab detached while its session opens again stays closed when the opening lands.
    #[cfg(unix)]
    #[test]
    fn a_dropped_tab_detached_before_it_opens_again_stays_closed() {
        let hosted = Hosted::start();
        let address = hosted.address();
        let asked = Arc::new(AtomicUsize::new(0));
        let (attacher, links) = hosted.cut_attacher(&asked);

        with_loop(Some(attacher), None, |event_loop| {
            attach(event_loop, &address);
            links.cut();
            drive_passes_while(event_loop, |_| asked.load(Ordering::SeqCst) < 2);
            event_loop.dispatch(1, vec![Action::Detach]);

            let reopening = event_loop
                .ctx
                .attachments
                .attached
                .recv_timeout(PASS_DEADLINE)
                .unwrap();
            assert!(reopening.opened.is_ok(), "{NEVER_LANDED}");
            event_loop.land_attachment(reopening);

            assert_eq!(asked.load(Ordering::SeqCst), 2);
            assert_eq!((event_loop.sessions.len(), event_loop.focused), (1, 0));
        });
        hosted.stop();
    }

    #[test]
    fn an_address_names_its_node_and_session_and_reads_back_as_written() {
        let session = SessionId::generate();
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

    const ASSIGNEE: &str = "builder";
    const GUIDANCE_TEXT: &str = "use the release branch";
    #[cfg(unix)]
    const WATCH_NEVER_OPENED: &str = "the commission's live view never opened";
    const NOTHING_SAID: &str = "the tab never said why the live view did not open";

    fn watched_commission(live: Option<&SessionAddress>) -> Commission {
        Commission {
            id: CommissionId::generate(),
            requester: AgentId::generate(),
            requester_route: String::new(),
            assignee: AgentId::generate(),
            key: String::new(),
            state: CommissionState::InProgress,
            approval: Approval::None,
            deadline_ms: None,
            chain: None,
            result: None,
            evidence: Vec::new(),
            reason: None,
            progress: None,
            revision: 1,
            mail_row: None,
            work: None,
            created_ms: 0,
            updated_ms: 0,
            live: live.map(|address| {
                Box::new(CommissionLive {
                    route: String::new(),
                    session: address.session.to_string(),
                    node: address.node.clone(),
                    generation: String::new(),
                    attempt: 1,
                    claimed_ms: 0,
                    finished_ms: None,
                })
            }),
        }
    }

    fn watch(commission: Commission) -> Action {
        Action::WatchCommission(Box::new(WatchRequest {
            commission: commission.id,
            seen: Some(Box::new(commission)),
            assignee: Some(ASSIGNEE.into()),
        }))
    }

    /// `attacher`, recording how each attach asked to hold its session.
    fn recording(attacher: TabAttacher, asked: &Arc<Mutex<Vec<Access>>>) -> TabAttacher {
        let asked = Arc::clone(asked);
        Arc::new(move |address, tab, access| {
            asked.lock().unwrap().push(access);
            attacher(address, tab, access)
        })
    }

    fn notices(event_loop: &mut EventLoop<'_>, index: usize) -> String {
        let chat = event_loop.sessions[index].app.main_chat();
        (0..chat.message_count())
            .filter_map(|index| chat.message_at(index))
            .map(|message| message.text.clone())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[cfg(unix)]
    #[test]
    fn watching_a_claimed_commission_opens_its_session_read_only_under_the_header() {
        let hosted = Hosted::start();
        let address = hosted.address();
        let commission = watched_commission(Some(&address));
        let id = commission.id;
        let asked = Arc::new(Mutex::new(Vec::new()));

        with_loop(
            Some(recording(hosted.attacher(), &asked)),
            None,
            |event_loop| {
                let opener = event_loop.sessions[0].id();
                event_loop.dispatch(0, vec![watch(commission)]);
                drive_while(event_loop, |event_loop| event_loop.sessions.len() == 1);

                assert_eq!(event_loop.sessions.len(), 2, "{WATCH_NEVER_OPENED}");
                assert_eq!(*asked.lock().unwrap(), [Access::Observe]);
                let tab = &event_loop.sessions[1];
                assert_eq!(tab.remote.as_ref(), Some(&address));
                let watching = tab.app.commission_watch.as_deref().unwrap();
                assert_eq!(watching.opener, opener);
                assert_eq!(
                    watching.header().to_string(),
                    format!(
                        "Remote · @{ASSIGNEE} on {UNKNOWN_MACHINE} · {id} · {UNTRUSTED} · {WHOLE_SESSION}"
                    )
                );
            },
        );
        hosted.stop();
    }

    #[test]
    fn a_commission_no_attempt_claimed_says_why_without_attaching() {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let refusing: TabAttacher = Arc::new(|_, _, _| Box::pin(async { Err(String::new()) }));
        let commission = Commission {
            state: CommissionState::Accepted,
            ..watched_commission(None)
        };

        with_loop(Some(recording(refusing, &asked)), None, |event_loop| {
            event_loop.dispatch(0, vec![watch(commission)]);
            drive_while(event_loop, |event_loop| flashed(event_loop, 0).is_none());

            assert!(asked.lock().unwrap().is_empty());
            assert_eq!(event_loop.sessions.len(), 1);
            let said = notices(event_loop, 0);
            assert!(said.contains(UNAVAILABLE), "{NOTHING_SAID}: {said}");
            assert!(said.contains(Unavailable::NotLive.reason()), "{said}");
        });
    }

    #[test]
    fn a_host_that_cannot_open_read_only_leaves_no_tab_and_says_so() {
        let address = SessionAddress {
            node: NODE.to_owned(),
            session: SessionId::generate(),
        };
        let refusing: TabAttacher =
            Arc::new(|_, _, _| Box::pin(async { Err(LIVE_VIEW_READ_ONLY_UNSUPPORTED.to_owned()) }));

        with_loop(Some(refusing), None, |event_loop| {
            event_loop.dispatch(0, vec![watch(watched_commission(Some(&address)))]);
            drive_while(event_loop, |event_loop| flashed(event_loop, 0).is_none());

            assert_eq!(event_loop.sessions.len(), 1);
            let said = notices(event_loop, 0);
            assert!(
                said.contains(LIVE_VIEW_READ_ONLY_UNSUPPORTED),
                "{NOTHING_SAID}: {said}"
            );
        });
    }

    /// The owner's hub, answering every steer and recording it.
    struct Desk {
        on_hub: bool,
        steered: Mutex<Vec<String>>,
    }

    impl CommissionDesk for Desk {
        fn on_hub(&self) -> bool {
            self.on_hub
        }

        fn show(&self, _: CommissionId) -> Boxed<Result<OwnerCommission, DeskError>> {
            Box::pin(async { Err(DeskError::NotTheHub) })
        }

        fn guide(
            &self,
            _: CommissionId,
            text: String,
            interrupt: bool,
        ) -> Boxed<Result<(), DeskError>> {
            self.steered
                .lock()
                .unwrap()
                .push(format!("{text}{}", if interrupt { "!" } else { "" }));
            Box::pin(async { Ok(()) })
        }

        fn cancel(&self, _: CommissionId, reason: String) -> Boxed<Result<(), DeskError>> {
            self.steered.lock().unwrap().push(reason);
            Box::pin(async { Ok(()) })
        }
    }

    #[test_case(true, Ok(GUIDED) ; "owner_on_the_hub")]
    #[test_case(false, Err(NO_STEERING) ; "neither_owner_nor_requester")]
    fn a_watching_tab_steers_as_the_owner_only_on_the_hub(on_hub: bool, said: Result<&str, &str>) {
        let desk = Arc::new(Desk {
            on_hub,
            steered: Mutex::default(),
        });
        let (runtime, mut ctx): (_, SpawnCtx) = idle_runtime_with_context();
        ctx.attachments = Attachments::new(None, None, None).with_desk(Some(desk.clone()));
        let reload = tab_roots_only(&PathBuf::from(&runtime.app.state.session.cwd));
        let mut terminal = undrawn_terminal();
        let mut event_loop = quiet_event_loop(&mut terminal, vec![runtime], ctx, reload);
        let opener = event_loop.sessions[0].id();
        event_loop.sessions[0].app.commission_watch = Some(Box::new(CommissionWatch {
            commission: CommissionId::generate(),
            assignee: ASSIGNEE.into(),
            machine: NODE_LABEL.into(),
            opener,
        }));

        event_loop.dispatch(
            0,
            vec![Action::SteerCommission(Steer::Guide {
                text: GUIDANCE_TEXT.into(),
                interrupt: false,
            })],
        );
        drive_while(&mut event_loop, |event_loop| {
            flashed(event_loop, 0).is_none()
        });

        let flash = flashed(&event_loop, 0).unwrap();
        match said {
            Ok(said) => {
                assert_eq!(flash, said);
                assert_eq!(*desk.steered.lock().unwrap(), [GUIDANCE_TEXT]);
            }
            Err(why) => {
                assert!(flash.ends_with(why), "{flash}");
                assert!(desk.steered.lock().unwrap().is_empty());
            }
        }
    }

    #[test]
    fn steering_a_tab_that_watches_nothing_says_how_to_watch() {
        with_loop(None, None, |event_loop| {
            event_loop.dispatch(
                0,
                vec![Action::SteerCommission(Steer::Cancel {
                    reason: GUIDANCE_TEXT.into(),
                })],
            );

            assert_eq!(flashed(event_loop, 0).as_deref(), Some(NOT_WATCHING));
        });
    }
}
