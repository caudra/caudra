//! The project registry of each node the hub manages, merged into the
//! hub's. A node opens one `projects` channel to the hub that manages it,
//! while the hub offers the `projects` feature, and closes it once another
//! hub manages it or none does. The hub takes one per remote node it
//! manages: a process sharing the hub's state shares its registry. Both
//! sides look again every [`RESCAN`], the hub at once on a change this
//! process makes to its registry, and an operator's decision about a
//! node's folder goes out on the node's channel as it is made.

use std::collections::hash_map::Entry;
use std::collections::{BTreeSet, HashMap};
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use caudra_agent::projects::sync::{
    self, HubProjects, NodeProjects, PROJECTS_SYNC_VERSION, ProjectsFrame, ProjectsSyncError,
    ReportedFolder, read_frame, same_version, write_frame,
};
use caudra_link::control::{Control, Message, PROJECTS_FEATURE};
use caudra_link::identity::random_id;
use caudra_link::{
    Channel, ChannelKind, CloseCode, Link, LinkError, Management, OpenHeader, Responder,
};
use caudra_storage::StateDir;
use caudra_storage::auth::now_millis;
use caudra_storage::project_identity::ProjectId;
use futures_lite::future;
use futures_lite::io::{AsyncRead, AsyncWrite, AsyncWriteExt, split};
use tokio::sync::{Notify, mpsc, watch};
use tokio::task;
use tokio::time::{self, Instant, Interval};

use super::dial::LinkStore;
use super::{LinkHub, NodeKind, blocking};

/// How often each side looks for changes made outside this process, such
/// as a folder a session bound.
const RESCAN: Duration = Duration::from_secs(30);
/// How long a node waits before it opens a channel again after one ended
/// or the hub refused it, doubling up to [`REOPEN_MAX`].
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
    /// syncs already.
    pub(super) async fn open_projects(
        self: Arc<Self>,
        id: String,
        kind: NodeKind,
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
            Ok(channel) => serve_hub(sync, channel, admitted, control).await,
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

async fn serve_hub(sync: Arc<HubProjects>, channel: Channel, admitted: Admitted, control: Control) {
    let id = channel.id();
    let (reader, mut writer) = split(channel);
    let (frames, reading) = incoming(reader);
    let mut hub = HubChannel {
        sync,
        node: admitted.syncing.node.clone(),
        reported: None,
        sent: None,
    };
    let serving = hub.serve(frames, admitted.pushes, &admitted.close, &mut writer);
    let served = future::or(reading, serving).await;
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
    node: String,
    /// What the node last reported, which what it is sent follows.
    reported: Option<Arc<Reported>>,
    /// The registry the node was last sent.
    sent: Option<ProjectsFrame>,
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
        let mut rescans = rescans();
        loop {
            tokio::select! {
                frame = frames.recv() => match frame {
                    Some(frame) => self.receive(frame?, writer).await?,
                    None => return Ok(()),
                },
                Some(frame) = pushes.recv() => write_frame(writer, &frame).await?,
                () = close.notified() => return Ok(()),
                () = &mut changed => {
                    changed = sync::changed();
                    self.push(writer).await?;
                }
                _ = rescans.tick() => self.push(writer).await?,
            }
        }
    }

    async fn receive(
        &mut self,
        frame: ProjectsFrame,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), ProjectsSyncError> {
        let node = self.node.clone();
        match frame {
            ProjectsFrame::Offer { projects } => {
                let answers = off(&self.sync, move |sync| {
                    sync.offer(&node, &projects, now_millis())
                })
                .await?;
                for answer in &answers {
                    write_frame(writer, answer).await?;
                }
                Ok(())
            }
            ProjectsFrame::Report { held, folders } => {
                let reported = Arc::new(Reported { held, folders });
                self.reported = Some(Arc::clone(&reported));
                let registry = off(&self.sync, move |sync| {
                    sync.report(&node, &reported.held, &reported.folders, now_millis())
                })
                .await?;
                self.send(registry, writer).await
            }
            _ => Err(ProjectsSyncError::Protocol(OUT_OF_TURN)),
        }
    }

    /// Sends the node the registry again, once it reported and when it
    /// changed since it was last sent.
    async fn push(
        &mut self,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), ProjectsSyncError> {
        let Some(reported) = self.reported.clone() else {
            return Ok(());
        };
        let registry = off(&self.sync, move |sync| {
            sync.registry(&reported.held, &reported.folders)
        })
        .await?;
        self.send(registry, writer).await
    }

    async fn send(
        &mut self,
        registry: ProjectsFrame,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), ProjectsSyncError> {
        if self.sent.as_ref() == Some(&registry) {
            return Ok(());
        }
        write_frame(writer, &registry).await?;
        self.sent = Some(registry);
        Ok(())
    }
}

/// Merges this node's projects into hub `hub`'s registry over `link` while
/// the hub offers the `projects` feature and manages this node, opening the
/// channel again a while after it ends or the hub refuses it. Never
/// resolves.
pub(super) async fn keep_projects(link: &Link, store: &Arc<LinkStore>, hub: &str) -> LinkError {
    let offered = matches!(
        link.ready().await,
        Ok(negotiated) if negotiated.peer.features.contains(PROJECTS_FEATURE)
    );
    if offered {
        keep_in_step(link, store, hub).await;
    }
    future::pending().await
}

async fn keep_in_step(link: &Link, store: &Arc<LinkStore>, hub: &str) {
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
        match sync_over(link, store, &opened, &mut reopen, &mut changes).await {
            Ok(Synced::Moved) => continue,
            Ok(Synced::Ended) => {}
            Err(error) => tracing::debug!(%hub, %error, "the projects channel to the hub ended"),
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
    match blocking(move || NodeProjects::open(&state, issuer)).await {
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
/// `changes` says which hub manages the node may have changed, setting
/// `reopen` back to its first wait once the hub took it.
async fn sync_over(
    link: &Link,
    store: &LinkStore,
    sync: &Arc<NodeProjects>,
    reopen: &mut Duration,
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
    *reopen = REOPEN_FIRST;
    let (reader, mut writer) = split(channel);
    let (frames, reading) = incoming(reader);
    let mut node = NodeChannel {
        sync: Arc::clone(sync),
        in_flight: BTreeSet::new(),
        reported: None,
    };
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
    /// The projects offered and not yet answered.
    in_flight: BTreeSet<ProjectId>,
    /// The report the hub was last sent.
    reported: Option<ProjectsFrame>,
}

impl NodeChannel {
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
        self.wake(writer).await?;
        let mut rescans = rescans();
        loop {
            tokio::select! {
                frame = frames.recv() => match frame {
                    Some(frame) => self.receive(frame?, writer).await?,
                    None => return Ok(()),
                },
                _ = rescans.tick() => self.wake(writer).await?,
            }
        }
    }

    /// Offers every project no hub holds yet that is not in flight, then
    /// reports.
    async fn wake(
        &mut self,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), ProjectsSyncError> {
        loop {
            let skip = self.in_flight.clone();
            let projects = off(&self.sync, move |sync| sync.offer(&skip)).await?;
            if projects.is_empty() {
                break;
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
        let report = off(&self.sync, NodeProjects::report).await?;
        if self.reported.as_ref() == Some(&report) {
            return Ok(());
        }
        write_frame(writer, &report).await?;
        self.reported = Some(report);
        Ok(())
    }

    async fn receive(
        &mut self,
        frame: ProjectsFrame,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), ProjectsSyncError> {
        if let Some(settled) = off(&self.sync, move |sync| sync.take(frame, now_millis())).await? {
            self.in_flight.remove(&settled);
            sync::tell_changed();
        }
        self.report(writer).await
    }
}
