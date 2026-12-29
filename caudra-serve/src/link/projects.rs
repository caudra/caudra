//! The project registry of each node the hub manages, merged into the
//! hub's. A node opens one `projects` channel to the hub that manages it,
//! while the hub offers the `projects` feature, and closes it once another
//! hub manages it or none does. The hub takes one per remote node it
//! manages: a process sharing the hub's state shares its registry. Both
//! sides look again every [`RESCAN`], and at once on a change their process
//! makes to its registry, as a session in a new folder does. An operator's
//! decision about a node's folder goes out on the node's channel as it is
//! made.
//!
//! Where both offer the `spaces` feature, the channel also carries the
//! hub's spaces to the node. They are read after every frame that names a
//! project and go out ahead of it, so the node knows where each project
//! belongs before it takes it. The node names none before it has them. What it
//! ignores while it refuses them comes again on a new channel, which it opens
//! once they apply.

use std::collections::hash_map::Entry;
use std::collections::{BTreeSet, HashMap};
use std::io;
use std::mem::{Discriminant, discriminant};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use caudra_agent::memory::sync as memory_sync;
use caudra_agent::projects::sync::{
    self, HubProjects, NodeProjects, PROJECTS_SYNC_VERSION, ProjectsFrame, ProjectsSyncError,
    ReportedFolder, SpacesReport, read_frame, same_version, write_frame,
};
use caudra_config::global_config_path;
use caudra_link::control::{Control, Message, PROJECTS_FEATURE, SPACES_FEATURE};
use caudra_link::identity::random_id;
use caudra_link::{
    Channel, ChannelKind, CloseCode, Link, LinkError, Management, OpenHeader, Responder,
};
use caudra_storage::StateDir;
use caudra_storage::auth::now_millis;
use caudra_storage::hub_managed::hub_managed_dir;
use caudra_storage::project_identity::ProjectId;
use caudra_storage::spaces::{DaySpend, HubTree};
use futures_lite::future;
use futures_lite::io::{AsyncRead, AsyncWrite, AsyncWriteExt, split};
use tokio::sync::{Notify, mpsc, watch};
use tokio::task;
use tokio::time::{self, Instant, Interval};

use super::dial::LinkStore;
use super::{LinkHub, NodeKind, blocking};
use crate::manage::library::mirror::MirrorLock;

/// How often each side looks for changes made outside this process, such
/// as a folder that a session in the terminal bound.
const RESCAN: Duration = Duration::from_secs(30);
/// How long a node waits before it opens a channel again after one ended
/// or the hub refused it, doubling up to [`REOPEN_MAX`] until one lasted
/// longer than that.
const REOPEN_FIRST: Duration = Duration::from_secs(1);
const REOPEN_MAX: Duration = Duration::from_secs(60);
/// How many frames a hub holds of one node before it reads on.
const FRAME_BACKLOG: usize = 4;
/// How many operator decisions wait for one node's channel at most.
const PUSH_BACKLOG: usize = 64;
const SHARES_STATE: &str = "a process sharing the hub's state shares its project registry";
const NOT_MANAGED: &str = "the hub does not manage the node";
const OPEN_ALREADY: &str = "another process of the node syncs its projects";
const NO_HELLO: &str = "the projects channel did not open with a hello";
const NO_WELCOME: &str = "the hub did not welcome the projects channel";
const OUT_OF_TURN: &str = "a projects frame came out of turn";
const NO_LONGER_MANAGING: &str = "the hub no longer manages this machine";
const NO_LONGER_REFUSED: &str = "this machine takes the spaces of the hub again";

/// The hub's registry, opened by the first use, and the channel of each
/// node syncing now, by which an operator's decision reaches it.
#[derive(Default)]
pub(super) struct HubProjectSync {
    sync: OnceLock<Arc<HubProjects>>,
    channels: Mutex<HashMap<String, Open>>,
}

/// A node's open channel: what an operator's decisions go out on, and what
/// ends it once the node no longer lets the hub manage it.
struct Open {
    pushes: mpsc::Sender<ProjectsFrame>,
    close: Arc<Notify>,
}

/// What an admitted channel serves.
struct Admitted {
    syncing: Syncing,
    pushes: mpsc::Receiver<ProjectsFrame>,
    close: Arc<Notify>,
}

impl HubProjectSync {
    fn channels(&self) -> MutexGuard<'_, HashMap<String, Open>> {
        self.channels.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The hub's registry, opened on first use. Blocks.
    fn sync(&self, state: &StateDir) -> Result<Arc<HubProjects>, ProjectsSyncError> {
        if let Some(sync) = self.sync.get() {
            return Ok(Arc::clone(sync));
        }
        let opened = HubProjects::open(state)?;
        Ok(Arc::clone(self.sync.get_or_init(|| Arc::new(opened))))
    }
}

/// Node `node`'s one projects channel, which the hub refuses another while
/// it is held.
struct Syncing {
    links: Arc<LinkHub>,
    node: String,
}

impl Drop for Syncing {
    fn drop(&mut self) {
        self.links.project_sync.channels().remove(&self.node);
    }
}

impl LinkHub {
    /// Serves a `projects` channel node `id` opened, unless the node is this
    /// machine, the hub does not manage it, or another of its processes
    /// syncs already. It carries spaces only when the node `takes_spaces`.
    pub(super) async fn open_projects(
        self: Arc<Self>,
        id: String,
        kind: NodeKind,
        takes_spaces: bool,
        responder: Responder,
        control: Control,
    ) {
        let admitted = match self.admit_projects(&id, kind) {
            Ok(admitted) => admitted,
            Err(reason) => {
                tracing::debug!(node = %id, %reason, "refused a projects channel");
                let _ = responder.refuse(CloseCode::PolicyDenied);
                return;
            }
        };
        let links = Arc::clone(&self);
        let sync = match blocking(move || links.project_sync.sync(&links.store)).await {
            Ok(Ok(sync)) => sync,
            Ok(Err(error)) => {
                tracing::warn!(node = %id, %error, "the hub's project registry did not open");
                let _ = responder.refuse(CloseCode::PolicyDenied);
                return;
            }
            Err(_) => return,
        };
        match responder.accept().await {
            Ok(channel) => serve_hub(sync, channel, admitted, takes_spaces, control).await,
            Err(error) => tracing::debug!(node = %id, %error, "a projects channel did not open"),
        }
    }

    /// Admits node `id`'s channel while the node's management is read, so
    /// [`LinkHub::close_projects`] ends any channel admitted before it
    /// changes.
    fn admit_projects(
        self: &Arc<Self>,
        id: &str,
        kind: NodeKind,
    ) -> Result<Admitted, &'static str> {
        if kind == NodeKind::Local {
            return Err(SHARES_STATE);
        }
        let linked = self.linked();
        let managed = linked
            .get(id)
            .is_some_and(|node| node.management == Management::Managing);
        if !managed {
            return Err(NOT_MANAGED);
        }
        let (sender, pushes) = mpsc::channel(PUSH_BACKLOG);
        let close = Arc::new(Notify::new());
        match self.project_sync.channels().entry(id.to_owned()) {
            Entry::Occupied(_) => return Err(OPEN_ALREADY),
            Entry::Vacant(vacant) => vacant.insert(Open {
                pushes: sender,
                close: Arc::clone(&close),
            }),
        };
        drop(linked);
        Ok(Admitted {
            syncing: Syncing {
                links: Arc::clone(self),
                node: id.to_owned(),
            },
            pushes,
            close,
        })
    }

    /// Ends node `id`'s projects channel, as when the node stops letting
    /// this hub manage it.
    pub(super) fn close_projects(&self, id: &str) {
        if let Some(open) = self.project_sync.channels().get(id) {
            open.close.notify_one();
        }
    }

    /// Binds folder `local_id` of node `node` to `project`, as the hub's
    /// operator decided, on the node's open channel. False when none is
    /// open, or its backlog is full. Blocks.
    pub(crate) fn bind_node_folder(
        &self,
        node: &str,
        local_id: &str,
        project: ProjectId,
    ) -> Result<bool, ProjectsSyncError> {
        let frame = self
            .project_sync
            .sync(&self.store)?
            .bind(local_id, project)?;
        Ok(self.push_projects(node, frame))
    }

    /// Refuses every project for folder `local_id` of node `node`, as the
    /// hub's operator decided, on the node's open channel. False when none
    /// is open, or its backlog is full.
    pub(crate) fn unbind_node_folder(&self, node: &str, local_id: &str) -> bool {
        let frame = ProjectsFrame::Unbind {
            local_id: local_id.to_owned(),
        };
        self.push_projects(node, frame)
    }

    fn push_projects(&self, node: &str, frame: ProjectsFrame) -> bool {
        self.project_sync
            .channels()
            .get(node)
            .is_some_and(|open| open.pushes.try_send(frame).is_ok())
    }

    /// Forgets the folders node `id` reported, as its revocation or removal
    /// does. Blocks.
    pub(super) fn drop_projects_node(&self, id: &str) -> Result<(), ProjectsSyncError> {
        sync::forget_node(&self.store, id)?;
        Ok(())
    }

    /// Whether node `id` has its projects channel open.
    #[cfg(test)]
    pub(crate) fn syncs_projects(&self, id: &str) -> bool {
        self.project_sync.channels().contains_key(id)
    }
}

/// Runs `work` on a blocking thread, as each call reads and writes the
/// registry.
async fn off<S: Send + Sync + 'static, T: Send + 'static>(
    on: &Arc<S>,
    work: impl FnOnce(&S) -> Result<T, ProjectsSyncError> + Send + 'static,
) -> Result<T, ProjectsSyncError> {
    let on = Arc::clone(on);
    task::spawn_blocking(move || work(&on))
        .await
        .map_err(|error| ProjectsSyncError::Io(io::Error::other(error)))?
}

/// The frames `reader` reads, each as it arrives, ending after the first
/// error, and what reads them, which never resolves.
fn incoming<T>(
    mut reader: impl AsyncRead + Unpin,
) -> (
    mpsc::Receiver<Result<ProjectsFrame, ProjectsSyncError>>,
    impl Future<Output = T>,
) {
    let (sender, frames) = mpsc::channel(FRAME_BACKLOG);
    let reading = async move {
        while let Some(read) = read_frame(&mut reader).await.transpose() {
            let last = read.is_err();
            if sender.send(read).await.is_err() || last {
                break;
            }
        }
        drop(sender);
        future::pending().await
    };
    (frames, reading)
}

fn rescans() -> Interval {
    time::interval_at(Instant::now() + RESCAN, RESCAN)
}

/// Closes channel `id` on `control` when `ended` says the other side broke
/// the protocol.
fn ended<T>(ended: &Result<T, ProjectsSyncError>, id: u32, control: &Control) {
    match ended {
        Err(error) if error.broke_protocol() => {
            tracing::warn!(%error, "closed a projects channel that broke its protocol");
            let _ = control.send(Message::ChannelClosed {
                channel: id.to_string(),
                code: CloseCode::ProtocolError,
            });
        }
        Err(error) => tracing::debug!(%error, "a projects channel ended"),
        Ok(_) => {}
    }
}

/// The last frame sent of each kind that replaces the one before it.
#[derive(Default)]
struct Latest(HashMap<Discriminant<ProjectsFrame>, ProjectsFrame>);

impl Latest {
    /// Sends `frame` unless the other side has the same one already.
    async fn send(
        &mut self,
        frame: ProjectsFrame,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), ProjectsSyncError> {
        let kind = discriminant(&frame);
        if self.0.get(&kind) == Some(&frame) {
            return Ok(());
        }
        write_frame(writer, &frame).await?;
        self.0.insert(kind, frame);
        Ok(())
    }
}

async fn serve_hub(
    sync: Arc<HubProjects>,
    channel: Channel,
    admitted: Admitted,
    takes_spaces: bool,
    control: Control,
) {
    let id = channel.id();
    let (reader, mut writer) = split(channel);
    let (frames, reading) = incoming(reader);
    let Admitted {
        syncing,
        pushes,
        close,
    } = admitted;
    let mut hub = HubChannel {
        sync,
        syncing,
        takes_spaces,
        answered: false,
        reported: None,
        spaces: Arc::default(),
        sent: Latest::default(),
    };
    let serving = hub.serve(frames, pushes, &close, &mut writer);
    let served = future::or(reading, serving).await;
    hub.leave();
    ended(&served, id, &control);
}

/// The ids and folders a node reported.
struct Reported {
    held: Vec<ProjectId>,
    folders: Vec<ReportedFolder>,
}

/// The hub's end of one node's projects channel.
struct HubChannel {
    sync: Arc<HubProjects>,
    syncing: Syncing,
    takes_spaces: bool,
    /// Whether the hub answered an offer of the node, so that the spaces it
    /// sends have the homes of the node's own projects.
    answered: bool,
    /// What the node last reported, which what it is sent follows.
    reported: Option<Arc<Reported>>,
    /// What the node last said of its spaces.
    spaces: Arc<SpacesReport>,
    sent: Latest,
}

impl HubChannel {
    async fn serve(
        &mut self,
        mut frames: mpsc::Receiver<Result<ProjectsFrame, ProjectsSyncError>>,
        mut pushes: mpsc::Receiver<ProjectsFrame>,
        close: &Notify,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), ProjectsSyncError> {
        let Some(ProjectsFrame::Hello { v }) = frames.recv().await.transpose()? else {
            return Err(ProjectsSyncError::Protocol(NO_HELLO));
        };
        same_version(v)?;
        let welcome = ProjectsFrame::Welcome {
            v: PROJECTS_SYNC_VERSION,
        };
        write_frame(writer, &welcome).await?;
        let mut changed = sync::changed();
        self.send_spaces(writer).await?;
        let mut rescans = rescans();
        loop {
            tokio::select! {
                frame = frames.recv() => match frame {
                    Some(frame) => self.receive(frame?, writer).await?,
                    None => return Ok(()),
                },
                Some(frame) = pushes.recv() => {
                    self.send_spaces(writer).await?;
                    write_frame(writer, &frame).await?;
                }
                () = close.notified() => return Ok(()),
                () = &mut changed => {
                    changed = sync::changed();
                    self.push(writer).await?;
                }
                _ = rescans.tick() => {
                    self.take_homes().await?;
                    self.push(writer).await?;
                }
            }
        }
    }

    async fn receive(
        &mut self,
        frame: ProjectsFrame,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), ProjectsSyncError> {
        let node = self.syncing.node.clone();
        match frame {
            ProjectsFrame::Offer { projects } => {
                let spaces = Arc::clone(&self.spaces);
                let answers = off(&self.sync, move |sync| {
                    sync.offer(&node, &projects, &spaces.projects, now_millis())
                })
                .await?;
                self.send_spaces(writer).await?;
                for answer in &answers {
                    write_frame(writer, answer).await?;
                }
                self.answered = true;
                Ok(())
            }
            ProjectsFrame::Report { held, folders } => {
                let reported = Arc::new(Reported { held, folders });
                self.reported = Some(Arc::clone(&reported));
                let registry = off(&self.sync, move |sync| {
                    sync.report(&node, &reported.held, &reported.folders, now_millis())
                })
                .await?;
                self.answer(registry, writer).await
            }
            ProjectsFrame::SpacesReport(report) => {
                self.spaces = Arc::new(report);
                self.take_homes().await?;
                self.syncing.links.note_spaces(&node, &self.spaces);
                Ok(())
            }
            ProjectsFrame::Spent { days } => {
                off(&self.sync, move |sync| sync.take_spent(&node, &days)).await
            }
            _ => Err(ProjectsSyncError::Protocol(OUT_OF_TURN)),
        }
    }

    /// Holds sessions back from a node that left before it applied the spaces it
    /// was sent last. A version that does not know one of their limits leaves
    /// like that, and keeps to the ones before.
    fn leave(&self) {
        let sent = self.sent.0.values().find_map(|frame| match frame {
            ProjectsFrame::Spaces(spaces) => Some(spaces.tree.revision()),
            _ => None,
        });
        if let Some(sent) = sent {
            self.syncing.links.doubt_spaces(&self.syncing.node, sent);
        }
    }

    /// Gives what the node made, and its agents, the spaces it last reported.
    async fn take_homes(&self) -> Result<(), ProjectsSyncError> {
        let (node, spaces) = (self.syncing.node.clone(), Arc::clone(&self.spaces));
        off(&self.sync, move |sync| sync.take_homes(&node, &spaces)).await
    }

    /// Sends the node the registry and the spaces again when they changed since
    /// they were last sent, once it reported. A node that refuses the spaces
    /// ignores the answer to its offer and reports nothing until they apply, so
    /// it gets those from that answer on.
    async fn push(
        &mut self,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), ProjectsSyncError> {
        let Some(reported) = self.reported.clone() else {
            return match self.answered {
                true => self.send_spaces(writer).await,
                false => Ok(()),
            };
        };
        let registry = off(&self.sync, move |sync| {
            sync.registry(&reported.held, &reported.folders)
        })
        .await?;
        self.answer(registry, writer).await
    }

    async fn answer(
        &mut self,
        registry: ProjectsFrame,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), ProjectsSyncError> {
        self.send_spaces(writer).await?;
        self.sent.send(registry, writer).await
    }

    /// Sends the node the spaces and what was spent in them, where they
    /// changed.
    async fn send_spaces(
        &mut self,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), ProjectsSyncError> {
        if !self.takes_spaces {
            return Ok(());
        }
        let node = self.syncing.node.clone();
        let (spaces, spent) = off(&self.sync, move |sync| sync.spaces(&node, now_millis())).await?;
        self.sent.send(spaces, writer).await?;
        match spent {
            Some(spent) => self.sent.send(spent, writer).await,
            None => Ok(()),
        }
    }
}

/// Merges this node's projects into hub `hub`'s registry over `link` while
/// the hub offers the `projects` feature and manages this node, opening the
/// channel again a while after it ends or the hub refuses it. Never
/// resolves.
pub(super) async fn keep_projects(link: &Link, store: &Arc<LinkStore>, hub: &str) -> LinkError {
    if let Ok(negotiated) = link.ready().await
        && negotiated.peer.features.contains(PROJECTS_FEATURE)
    {
        let takes_spaces = negotiated.selected.features.contains(SPACES_FEATURE);
        keep_in_step(link, store, hub, takes_spaces).await;
    }
    future::pending().await
}

async fn keep_in_step(link: &Link, store: &Arc<LinkStore>, hub: &str, takes_spaces: bool) {
    let mut changes = store.management_changes();
    let mut sync = None;
    let mut reopen = REOPEN_FIRST;
    loop {
        changes.borrow_and_update();
        if !managed_by(store, hub).await {
            if changes.changed().await.is_err() {
                return;
            }
            continue;
        }
        let Some(opened) = opened(&mut sync, store, hub).await else {
            return;
        };
        let opening = Instant::now();
        match sync_over(link, store, &opened, takes_spaces, &mut changes).await {
            Ok(Synced::Moved) => continue,
            Ok(Synced::Ended) => {}
            Err(error) => tracing::debug!(%hub, %error, "the projects channel to the hub ended"),
        }
        if opening.elapsed() > REOPEN_MAX {
            reopen = REOPEN_FIRST;
        }
        tokio::select! {
            () = time::sleep(reopen) => {}
            changed = changes.changed() => if changed.is_err() { return },
        }
        reopen = (reopen * 2).min(REOPEN_MAX);
    }
}

async fn managed_by(store: &LinkStore, hub: &str) -> bool {
    let managers = store.managers();
    matches!(
        blocking(move || managers.managing()).await,
        Ok(Ok(Some((managing, _)))) if managing == hub
    )
}

/// The node's registry, opened the first time a hub manages the node.
async fn opened(
    sync: &mut Option<Arc<NodeProjects>>,
    store: &LinkStore,
    hub: &str,
) -> Option<Arc<NodeProjects>> {
    if let Some(sync) = sync {
        return Some(Arc::clone(sync));
    }
    let state = StateDir::from_path(store.root().to_path_buf());
    let issuer = hub.to_owned();
    match blocking(move || NodeProjects::open(&state, issuer, global_config_path())).await {
        Ok(Ok(opened)) => Some(Arc::clone(sync.insert(Arc::new(opened)))),
        Ok(Err(error)) => {
            tracing::warn!(%hub, %error, "this node merges no projects into its hub");
            None
        }
        Err(_) => None,
    }
}

/// How a projects channel ended without breaking.
enum Synced {
    /// The hub closed it.
    Ended,
    /// Which hub manages the node may have changed, and the node closed it.
    Moved,
}

/// Opens a projects channel over `link` and syncs over it until it ends or
/// `changes` says which hub manages the node may have changed.
async fn sync_over(
    link: &Link,
    store: &Arc<LinkStore>,
    sync: &Arc<NodeProjects>,
    takes_spaces: bool,
    changes: &mut watch::Receiver<u64>,
) -> Result<Synced, ProjectsSyncError> {
    let request = random_id().map_err(io::Error::other)?;
    let header = OpenHeader::new(
        ChannelKind::Projects,
        request.to_string(),
        store.identity().public().node_id().to_string(),
    );
    let channel = link.open(header).await.map_err(io::Error::other)?;
    let id = channel.id();
    let (reader, mut writer) = split(channel);
    let (frames, reading) = incoming(reader);
    let mut node = NodeChannel::new(Arc::clone(sync), Arc::clone(store), takes_spaces);
    let served = future::or(
        reading,
        future::or(
            async {
                node.serve(frames, &mut writer).await?;
                Ok(Synced::Ended)
            },
            async {
                match changes.changed().await {
                    Ok(()) => Ok(Synced::Moved),
                    Err(_) => future::pending().await,
                }
            },
        ),
    )
    .await;
    ended(&served, id, &link.control());
    let _ = writer.close().await;
    served
}

/// A node's end of its projects channel.
struct NodeChannel {
    sync: Arc<NodeProjects>,
    store: Arc<LinkStore>,
    /// Whether the hub sends its spaces and takes frames about them.
    takes_spaces: bool,
    /// The spaces the hub last sent, and what it last said was spent.
    tree: Option<Arc<HubTree>>,
    spent: Arc<Vec<DaySpend>>,
    /// What became of them.
    installed: Arc<SpacesReport>,
    /// The projects offered and not yet answered.
    in_flight: BTreeSet<ProjectId>,
    sent: Latest,
}

impl NodeChannel {
    fn new(sync: Arc<NodeProjects>, store: Arc<LinkStore>, takes_spaces: bool) -> Self {
        Self {
            sync,
            store,
            takes_spaces,
            tree: None,
            spent: Arc::default(),
            installed: Arc::default(),
            in_flight: BTreeSet::new(),
            sent: Latest::default(),
        }
    }

    async fn serve(
        &mut self,
        mut frames: mpsc::Receiver<Result<ProjectsFrame, ProjectsSyncError>>,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), ProjectsSyncError> {
        let hello = ProjectsFrame::Hello {
            v: PROJECTS_SYNC_VERSION,
        };
        write_frame(writer, &hello).await?;
        let Some(ProjectsFrame::Welcome { v }) = frames.recv().await.transpose()? else {
            return Err(ProjectsSyncError::Protocol(NO_WELCOME));
        };
        same_version(v)?;
        let mut changed = sync::changed();
        self.wake(writer).await?;
        let mut rescans = rescans();
        loop {
            tokio::select! {
                frame = frames.recv() => match frame {
                    Some(frame) => self.receive(frame?, writer).await?,
                    None => return Ok(()),
                },
                () = &mut changed => {
                    changed = sync::changed();
                    self.wake(writer).await?;
                }
                _ = rescans.tick() => self.wake(writer).await?,
            }
        }
    }

    /// Whether this machine applied spaces the hub sent on this channel.
    fn applied(&self) -> bool {
        self.installed.applied.is_some()
    }

    /// Offers every project no hub holds yet that is not in flight, once the
    /// hub heard which space each is in, then reports. Until the spaces of the
    /// hub are here the report would leave out all but General, and the hub
    /// forgets a folder that a report leaves out.
    async fn wake(
        &mut self,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), ProjectsSyncError> {
        if self.takes_spaces && self.tree.is_none() {
            return Ok(());
        }
        loop {
            let (skip, applied) = (self.in_flight.clone(), self.applied());
            let projects = off(&self.sync, move |sync| sync.offer(&skip, applied)).await?;
            self.install(writer).await?;
            if projects.is_empty() {
                if applied == self.applied() {
                    break;
                }
                continue;
            }
            self.in_flight
                .extend(projects.iter().map(|offered| offered.project.id));
            write_frame(writer, &ProjectsFrame::Offer { projects }).await?;
        }
        self.report(writer).await
    }

    /// Reports what this node holds when it changed since it last did,
    /// once every offer is answered.
    async fn report(
        &mut self,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), ProjectsSyncError> {
        if !self.in_flight.is_empty() {
            return Ok(());
        }
        let applied = self.applied();
        let report = off(&self.sync, move |sync| sync.report(applied)).await?;
        self.sent.send(report, writer).await
    }

    /// Applies what the hub last said of its spaces, also again when this
    /// machine changed since, and tells it what became of them and what was
    /// spent here. Fails when they apply after they were refused, because the
    /// hub sends what this machine ignored meanwhile only on a new channel.
    async fn install(
        &mut self,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), ProjectsSyncError> {
        if !self.takes_spaces {
            return Ok(());
        }
        let tree = self.tree.clone();
        let (hub_spent, last) = (Arc::clone(&self.spent), Arc::clone(&self.installed));
        let (installed, spent) = self
            .managed(move |sync| {
                let installed = sync.install(tree.as_deref(), &hub_spent, &last)?;
                Ok((installed, sync.spent(now_millis())?))
            })
            .await?;
        if installed.applied != self.installed.applied {
            memory_sync::tell_changed();
        }
        let refused_before = self.installed.refused.is_some();
        self.installed = Arc::new(installed.clone());
        self.sent
            .send(ProjectsFrame::SpacesReport(installed), writer)
            .await?;
        if refused_before && self.installed.refused.is_none() {
            return Err(io::Error::other(NO_LONGER_REFUSED).into());
        }
        match spent {
            Some(spent) => self.sent.send(spent, writer).await,
            None => Ok(()),
        }
    }

    /// Runs `work` while the hub manages this machine, which cannot change
    /// until it is done.
    async fn managed<T: Send + 'static>(
        &self,
        work: impl FnOnce(&NodeProjects) -> Result<T, ProjectsSyncError> + Send + 'static,
    ) -> Result<T, ProjectsSyncError> {
        let store = Arc::clone(&self.store);
        off(&self.sync, move |sync| {
            let _held =
                MirrorLock::take(&hub_managed_dir(store.root())).map_err(io::Error::other)?;
            match store.managers().managing().map_err(io::Error::other)? {
                Some((hub, _)) if hub == sync.hub() => work(sync),
                _ => Err(io::Error::other(NO_LONGER_MANAGING).into()),
            }
        })
        .await
    }

    async fn receive(
        &mut self,
        frame: ProjectsFrame,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), ProjectsSyncError> {
        match frame {
            ProjectsFrame::Spaces(tree) => {
                self.tree = Some(Arc::new(tree));
                match self.applied() {
                    true => self.install(writer).await,
                    false => self.wake(writer).await,
                }
            }
            ProjectsFrame::Spent { days } => {
                self.spent = Arc::new(days);
                self.install(writer).await
            }
            frame => {
                let tree = self.tree.clone();
                let settled = self
                    .managed(move |sync| sync.take(&frame, tree.as_deref(), now_millis()))
                    .await?;
                if let Some(settled) = settled {
                    self.in_flight.remove(&settled);
                    if self.in_flight.is_empty() {
                        sync::tell_changed();
                    }
                }
                self.report(writer).await
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use caudra_storage::sessions::SessionDatabase;

    use super::*;
    use crate::test_server::private_dir;

    const HUB: &str = "hub";

    #[tokio::test]
    async fn a_hub_that_no_longer_manages_installs_nothing() {
        let directory = private_dir();
        let root = directory.path().canonicalize().unwrap();
        let state = StateDir::from_path(root.clone());
        let store = Arc::new(LinkStore::open(&root).unwrap());
        let sync = Arc::new(NodeProjects::open(&state, HUB.to_owned(), None).unwrap());

        let received = NodeChannel::new(sync, store, true)
            .receive(ProjectsFrame::Spaces(HubTree::default()), &mut Vec::new())
            .await;

        assert!(received.is_err());
        let database = SessionDatabase::open_state(&state).unwrap();
        assert_eq!(database.spaces().managed_by().unwrap(), None);
    }
}
