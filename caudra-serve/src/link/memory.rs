//! Global memory collections kept in step between the hub and the nodes it
//! shares them with. A node opens one `memory` channel to each paired hub
//! that offers the `memory` feature, while its `[link] services` lists
//! `memory`, and closes it once they leave it out. The hub takes one per
//! node at a time, while it grants the node the `memory` scope. A process sharing the hub's state has nothing
//! to sync. Both sides wake on every change this process makes to a global
//! collection, and look again every [`RESCAN`] for the rest.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use caudra_agent::memory::sync::{
    self, ForgetNote, HubSync, MEMORY_SYNC_VERSION, NodeSync, SyncError, SyncFrame, collections,
    read_frame, write_frame,
};
use caudra_config::LinkService;
use caudra_link::control::{Control, MEMORY_FEATURE, Message};
use caudra_link::identity::random_id;
use caudra_link::{Channel, ChannelKind, CloseCode, Link, OpenHeader, Responder};
use caudra_storage::StateDir;
use caudra_storage::memory_collections::Collection;
use futures_lite::future;
use futures_lite::io::{AsyncRead, AsyncWrite, AsyncWriteExt, split};
use tokio::sync::{mpsc, watch};
use tokio::task::{self, JoinHandle};
use tokio::time::{self, Instant, Interval};

use super::dial::Hub;
use super::policy::{LiveNodePolicy, PolicySnapshot};
use super::{LinkHub, NodeKind};
use crate::access::{Action, Requester, Resource, Target, authorize};

/// How often each side looks for changes made outside this process, such
/// as a note edited in an editor, or a collection accepted from the
/// command line.
pub(crate) const RESCAN: Duration = Duration::from_secs(30);
const FRAME_BACKLOG: usize = 64;
const MEMORY_OFF: &str = "this server shares no memory collections";
const SHARES_STATE: &str = "a process sharing the server's state has no memory to sync";
const MEMORY_UNLINKED: &str = "the process is not linked";
const MEMORY_OPEN_ALREADY: &str = "another process of the node syncs its memory";
const NO_HELLO: &str = "the memory channel did not open with a hello";
const NO_WELCOME: &str = "the hub did not welcome the memory channel";
const OTHER_VERSION: &str = "the other side speaks another version of memory sync";
const OUT_OF_TURN: &str = "a memory frame came out of turn";
const NO_COLLECTION: &str = "the frame names no valid collection";

/// The hub's sync, and the nodes with a memory channel open now.
pub(super) struct HubMemory {
    sync: Arc<HubSync>,
    syncing: Mutex<HashSet<String>>,
}

/// Node `node`'s one memory channel, which the hub refuses another while it
/// is held.
struct Syncing {
    memory: Arc<HubMemory>,
    node: String,
}

impl Drop for Syncing {
    fn drop(&mut self) {
        self.memory
            .syncing
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.node);
    }
}

impl LinkHub {
    /// Keeps the global memory collections this server shares in step with
    /// the nodes they are shared with. A journal that does not open leaves
    /// every memory channel refused, and the rest of the server unaffected.
    pub(crate) fn share_memory(&self) {
        let memory = match HubSync::open(self.store.clone()) {
            Ok(sync) => HubMemory {
                sync: Arc::new(sync),
                syncing: Mutex::default(),
            },
            Err(error) => {
                tracing::warn!(%error, "the server shares no memory collections");
                return;
            }
        };
        if self.memory.set(Arc::new(memory)).is_err() {
            tracing::warn!("the server's link hub was asked to share memory twice");
        }
    }

    pub(crate) fn memory_sync(&self) -> Option<Arc<HubSync>> {
        self.memory.get().map(|memory| Arc::clone(&memory.sync))
    }

    /// Whether node `id` has its memory channel open.
    #[cfg(test)]
    pub(crate) fn syncs_memory(&self, id: &str) -> bool {
        self.memory.get().is_some_and(|memory| {
            memory
                .syncing
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains(id)
        })
    }

    /// Forgets the memberships of node `id` and the Forgets it owes, as its
    /// revocation does.
    pub(super) fn drop_memory_node(&self, id: &str) {
        if let Some(memory) = self.memory.get()
            && let Err(error) = memory.sync.drop_node(id)
        {
            tracing::warn!(node = %id, %error, "a revoked node's memory memberships stay");
        }
    }

    /// Serves a `memory` channel node `id` opened, unless the server shares
    /// no memory, the node is this machine, the hub does not grant it the
    /// `memory` scope, or another of its processes syncs already. The node
    /// opens none while its `[link] services` leave `memory` out.
    pub(super) async fn open_memory(
        self: Arc<Self>,
        id: String,
        kind: NodeKind,
        responder: Responder,
        control: Control,
    ) {
        let syncing = match self.admit_memory(&id, kind) {
            Ok(syncing) => syncing,
            Err(reason) => {
                tracing::debug!(node = %id, %reason, "refused a memory channel");
                let _ = responder.refuse(CloseCode::PolicyDenied);
                return;
            }
        };
        let label = self.mail_node(&id, kind).await.label;
        match responder.accept().await {
            Ok(channel) => serve_memory(&syncing, label, channel, control).await,
            Err(error) => tracing::debug!(node = %id, %error, "a memory channel did not open"),
        }
    }

    fn admit_memory(&self, id: &str, kind: NodeKind) -> Result<Syncing, String> {
        let memory = self.memory.get().ok_or(MEMORY_OFF)?;
        if kind == NodeKind::Local {
            return Err(SHARES_STATE.to_owned());
        }
        {
            let linked = self.linked();
            let node = linked.get(id).ok_or(MEMORY_UNLINKED)?;
            let target = Target {
                id,
                scopes: &node.scopes,
            };
            authorize(
                Requester::Node(id),
                target,
                Resource::Memory,
                Action::Change,
            )
            .map_err(|refusal| refusal.to_string())?;
        }
        let claimed = memory
            .syncing
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id.to_owned());
        if !claimed {
            return Err(MEMORY_OPEN_ALREADY.to_owned());
        }
        Ok(Syncing {
            memory: Arc::clone(memory),
            node: id.to_owned(),
        })
    }
}

/// Runs `work` on the sync on a blocking thread, as each call reads and
/// writes files and the journal.
async fn off<S: Send + Sync + 'static, T: Send + 'static>(
    on: &Arc<S>,
    work: impl FnOnce(&S) -> Result<T, SyncError> + Send + 'static,
) -> Result<T, SyncError> {
    let on = Arc::clone(on);
    task::spawn_blocking(move || work(&on))
        .await
        .map_err(|error| SyncError::Io(io::Error::other(error)))?
}

/// The frames `reader` reads, each as it arrives, ending after the first
/// error, and what reads them, which never resolves.
fn incoming(
    mut reader: impl AsyncRead + Unpin,
) -> (
    mpsc::Receiver<Result<SyncFrame, SyncError>>,
    impl Future<Output = Result<(), SyncError>>,
) {
    let (sender, frames) = mpsc::channel(FRAME_BACKLOG);
    let reading = async move {
        loop {
            let read = read_frame(&mut reader).await.transpose();
            let last = !matches!(read, Some(Ok(_)));
            if let Some(read) = read
                && sender.send(read).await.is_err()
            {
                break;
            }
            if last {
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

fn collection(name: &str) -> Result<Collection, SyncError> {
    Collection::new(name).map_err(|_| SyncError::Protocol(NO_COLLECTION))
}

/// Closes channel `id` on `control` when `ended` says it broke the
/// protocol.
fn ended(ended: Result<(), SyncError>, id: u32, control: &Control) {
    match ended {
        Ok(()) => {}
        Err(SyncError::Io(error)) => tracing::debug!(%error, "a memory channel ended"),
        Err(error) => {
            tracing::warn!(%error, "closed a memory channel that broke its protocol");
            let _ = control.send(Message::ChannelClosed {
                channel: id.to_string(),
                code: CloseCode::ProtocolError,
            });
        }
    }
}

async fn serve_memory(syncing: &Syncing, label: String, channel: Channel, control: Control) {
    let id = channel.id();
    let (reader, mut writer) = split(channel);
    let (frames, reading) = incoming(reader);
    let mut hub = HubChannel {
        sync: Arc::clone(&syncing.memory.sync),
        node: syncing.node.clone(),
        label,
        accepted: BTreeSet::new(),
        offered: BTreeSet::new(),
        heads: HashMap::new(),
        told: HashSet::new(),
    };
    ended(
        future::or(reading, hub.serve(frames, &mut writer)).await,
        id,
        &control,
    );
}

/// The hub's end of one node's memory channel.
struct HubChannel {
    sync: Arc<HubSync>,
    node: String,
    label: String,
    accepted: BTreeSet<String>,
    offered: BTreeSet<String>,
    /// The newest version of each collection the node was sent, once it
    /// sent its manifest.
    heads: HashMap<Collection, u64>,
    /// The Forgets sent on this channel.
    told: HashSet<u64>,
}

impl HubChannel {
    async fn serve(
        &mut self,
        mut frames: mpsc::Receiver<Result<SyncFrame, SyncError>>,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), SyncError> {
        let mut changed = sync::changed();
        let Some(SyncFrame::Hello { v, accepted }) = frames.recv().await.transpose()? else {
            return Err(SyncError::Protocol(NO_HELLO));
        };
        self.hello(v, accepted, writer).await?;
        let mut rescans = rescans();
        loop {
            tokio::select! {
                frame = frames.recv() => match frame {
                    Some(frame) => self.receive(frame?, writer).await?,
                    None => return Ok(()),
                },
                () = &mut changed => {
                    changed = sync::changed();
                    self.push(writer).await?;
                }
                _ = rescans.tick() => self.push(writer).await?,
            }
        }
    }

    fn synced(&self) -> BTreeSet<Collection> {
        collections(&self.offered.intersection(&self.accepted).cloned().collect())
    }

    async fn hello(
        &mut self,
        v: u64,
        accepted: BTreeSet<String>,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), SyncError> {
        if v != MEMORY_SYNC_VERSION {
            return Err(SyncError::Protocol(OTHER_VERSION));
        }
        self.accepted = accepted;
        self.welcome(writer).await
    }

    async fn welcome(&mut self, writer: &mut (impl AsyncWrite + Unpin)) -> Result<(), SyncError> {
        let (node, accepted) = (self.node.clone(), self.accepted.clone());
        let welcome = off(&self.sync, move |sync| sync.welcome(&node, &accepted)).await?;
        if let SyncFrame::Welcome {
            offered, forgets, ..
        } = &welcome
        {
            self.offered.clone_from(offered);
            self.told = forgets.iter().map(|forget| forget.id).collect();
        }
        let synced = self.synced();
        self.heads
            .retain(|collection, _| synced.contains(collection));
        write_frame(writer, &welcome).await
    }

    /// Sends what changed since the node was last sent anything: a new
    /// welcome when its memberships changed, else the Forgets it owes, then
    /// every note changed in the collections it synced.
    async fn push(&mut self, writer: &mut (impl AsyncWrite + Unpin)) -> Result<(), SyncError> {
        let node = self.node.clone();
        let offered = off(&self.sync, move |sync| sync.offered(&node)).await?;
        if offered != self.offered {
            return self.welcome(writer).await;
        }
        let (node, synced) = (self.node.clone(), self.synced());
        let forgets = off(&self.sync, move |sync| {
            for collection in &synced {
                sync.refresh(collection)?;
            }
            let names = synced.iter().map(Collection::to_string).collect();
            sync.forgets(&node, &names)
        })
        .await?;
        for forget in forgets {
            if self.told.insert(forget.id) {
                write_frame(writer, &SyncFrame::Forget(forget)).await?;
            }
        }
        for (collection, head) in self.heads.clone() {
            let read = collection.clone();
            let (newest, notes) =
                off(&self.sync, move |sync| sync.notes_after(&read, head)).await?;
            for note in &notes {
                write_frame(writer, note).await?;
            }
            self.heads.insert(collection, newest);
        }
        Ok(())
    }

    async fn receive(
        &mut self,
        frame: SyncFrame,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), SyncError> {
        let node = self.node.clone();
        match frame {
            SyncFrame::Hello { v, accepted } => self.hello(v, accepted, writer).await,
            SyncFrame::Manifest {
                collection: name,
                versions,
            } => {
                let collection = collection(&name)?;
                if !self.synced().contains(&collection) {
                    return Ok(());
                }
                let read = collection.clone();
                let answer = off(&self.sync, move |sync| {
                    sync.manifest(&node, &read, &versions)
                })
                .await?;
                match answer {
                    Ok((head, notes)) => {
                        for note in &notes {
                            write_frame(writer, note).await?;
                        }
                        self.heads.insert(collection, head);
                    }
                    Err(reason) => {
                        tracing::debug!(node = %self.node, %reason, "ignored a memory manifest");
                    }
                }
                Ok(())
            }
            SyncFrame::Change {
                id,
                collection: name,
                name: note,
                base,
                body,
            } => {
                let collection = collection(&name)?;
                let label = self.label.clone();
                let answer = off(&self.sync, move |sync| {
                    sync.change(&node, &label, &collection, &note, base, body.as_deref())
                })
                .await?;
                match answer {
                    Ok(notes) => {
                        for note in &notes {
                            write_frame(writer, note).await?;
                        }
                        write_frame(writer, &SyncFrame::Applied { id }).await
                    }
                    Err(reason) => write_frame(writer, &SyncFrame::Refused { id, reason }).await,
                }
            }
            SyncFrame::Forget(ForgetNote {
                id,
                collection: name,
                name: note,
            }) => {
                let collection = collection(&name)?;
                let answer = off(&self.sync, move |sync| {
                    sync.forget(&node, &collection, &note)
                })
                .await?;
                match answer {
                    Ok(()) => write_frame(writer, &SyncFrame::Applied { id }).await,
                    Err(reason) => write_frame(writer, &SyncFrame::Refused { id, reason }).await,
                }
            }
            SyncFrame::Forgotten { id } => {
                off(&self.sync, move |sync| sync.forgotten(&node, id)).await
            }
            _ => Err(SyncError::Protocol(OUT_OF_TURN)),
        }
    }
}

/// A process's way to keep the collections its machine accepted in step
/// with each paired hub that offers them.
pub(crate) struct NodeMemory {
    state: StateDir,
}

impl NodeMemory {
    pub(crate) fn new(state: StateDir) -> Self {
        Self { state }
    }

    /// Keeps the collections accepted from `hub` in step over `link`, a
    /// link to it just made, until the task ends with the link. A hub this
    /// machine shares state with has nothing to sync.
    pub(crate) fn open(
        &self,
        hub: &Hub,
        link: &Link,
        controller: String,
        policy: &LiveNodePolicy,
    ) -> Option<JoinHandle<()>> {
        let Hub::Paired { id, .. } = hub else {
            return None;
        };
        Some(tokio::spawn(keep_in_step(
            self.state.clone(),
            id.clone(),
            link.clone(),
            controller,
            policy.subscribe(),
        )))
    }
}

fn listed(snapshot: &PolicySnapshot) -> bool {
    snapshot.policy.services.contains(&LinkService::Memory)
}

/// Resolves once `policies` no longer lists the memory service.
async fn unlisted(policies: &mut watch::Receiver<Arc<PolicySnapshot>>) {
    while policies.changed().await.is_ok() {
        if !listed(&policies.borrow_and_update()) {
            return;
        }
    }
    future::pending().await
}

/// Syncs over `link` to hub `hub` while the hub offers memory sync and the
/// node's policy lists the service, opening the channel again a while
/// after it ends or the hub refuses it.
async fn keep_in_step(
    state: StateDir,
    hub: String,
    link: Link,
    controller: String,
    mut policies: watch::Receiver<Arc<PolicySnapshot>>,
) {
    match link.ready().await {
        Ok(negotiated) if negotiated.peer.features.contains(MEMORY_FEATURE) => {}
        _ => return,
    }
    let sync = match task::spawn_blocking(move || NodeSync::open(state, hub)).await {
        Ok(Ok(sync)) => Arc::new(sync),
        Ok(Err(error)) => {
            tracing::warn!(%error, "this machine syncs no memory collections");
            return;
        }
        Err(_) => return,
    };
    loop {
        if listed(&policies.borrow_and_update()) {
            if let Err(error) = sync_over(&sync, &link, &controller, &mut policies).await {
                tracing::debug!(%error, "the memory channel to the hub ended");
            }
            tokio::select! {
                () = time::sleep(RESCAN) => continue,
                changed = policies.changed() => if changed.is_err() { return },
            }
        } else if policies.changed().await.is_err() {
            return;
        }
    }
}

/// Opens a memory channel over `link` and syncs over it until it ends, or
/// until `policies` no longer lists the service, which closes it.
async fn sync_over(
    sync: &Arc<NodeSync>,
    link: &Link,
    controller: &str,
    policies: &mut watch::Receiver<Arc<PolicySnapshot>>,
) -> Result<(), SyncError> {
    let request = random_id().map_err(io::Error::other)?;
    let header = OpenHeader::new(
        ChannelKind::Memory,
        request.to_string(),
        controller.to_owned(),
    );
    let channel = link.open(header).await.map_err(io::Error::other)?;
    let (reader, mut writer) = split(channel);
    let (frames, reading) = incoming(reader);
    let mut node = NodeChannel {
        sync: Arc::clone(sync),
        accepted: BTreeSet::new(),
        synced: BTreeSet::new(),
        sent: HashSet::new(),
    };
    let served = future::or(reading, async {
        tokio::select! {
            served = node.serve(frames, &mut writer) => served,
            () = unlisted(policies) => Ok(()),
        }
    })
    .await;
    let _ = writer.close().await;
    served
}

/// A node's end of its memory channel.
struct NodeChannel {
    sync: Arc<NodeSync>,
    accepted: BTreeSet<String>,
    /// The collections both accepted here and offered by the hub.
    synced: BTreeSet<Collection>,
    /// The queued changes sent on this channel and not yet answered.
    sent: HashSet<u64>,
}

impl NodeChannel {
    async fn serve(
        &mut self,
        mut frames: mpsc::Receiver<Result<SyncFrame, SyncError>>,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), SyncError> {
        let mut changed = sync::changed();
        self.hello(writer).await?;
        let Some(SyncFrame::Welcome {
            v,
            offered,
            forgets,
        }) = frames.recv().await.transpose()?
        else {
            return Err(SyncError::Protocol(NO_WELCOME));
        };
        self.welcome(v, offered, forgets, writer).await?;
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

    async fn hello(&mut self, writer: &mut (impl AsyncWrite + Unpin)) -> Result<(), SyncError> {
        self.accepted = off(&self.sync, NodeSync::accepted).await?;
        let hello = SyncFrame::Hello {
            v: MEMORY_SYNC_VERSION,
            accepted: self.accepted.clone(),
        };
        write_frame(writer, &hello).await
    }

    /// Takes the hub's welcome: applies the Forgets it owes before anything
    /// else, then asks for what it lacks of each collection it syncs.
    async fn welcome(
        &mut self,
        v: u64,
        offered: BTreeSet<String>,
        forgets: Vec<ForgetNote>,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), SyncError> {
        if v != MEMORY_SYNC_VERSION {
            return Err(SyncError::Protocol(OTHER_VERSION));
        }
        self.synced = collections(&offered.intersection(&self.accepted).cloned().collect());
        off(&self.sync, move |sync| sync.offered(&offered)).await?;
        for forget in forgets {
            self.forget(forget, writer).await?;
        }
        self.manifests(writer).await
    }

    async fn forget(
        &mut self,
        forget: ForgetNote,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), SyncError> {
        let id = forget.id;
        off(&self.sync, move |sync| sync.forget(&forget)).await?;
        write_frame(writer, &SyncFrame::Forgotten { id }).await
    }

    /// Queues what changed here in each collection it syncs, and sends the
    /// hub its manifest, which the hub answers with what it lacks.
    async fn manifests(&mut self, writer: &mut (impl AsyncWrite + Unpin)) -> Result<(), SyncError> {
        for collection in self.synced.clone() {
            let manifest = off(&self.sync, move |sync| {
                sync.collect(&collection)?;
                sync.manifest(&collection)
            })
            .await?;
            write_frame(writer, &manifest).await?;
        }
        Ok(())
    }

    async fn wake(&mut self, writer: &mut (impl AsyncWrite + Unpin)) -> Result<(), SyncError> {
        let accepted = off(&self.sync, NodeSync::accepted).await?;
        if accepted != self.accepted {
            return self.hello(writer).await;
        }
        self.manifests(writer).await
    }

    async fn receive(
        &mut self,
        frame: SyncFrame,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), SyncError> {
        match frame {
            SyncFrame::Welcome {
                v,
                offered,
                forgets,
            } => self.welcome(v, offered, forgets, writer).await,
            SyncFrame::Note {
                collection: name,
                name: note,
                version,
                body,
            } => {
                let collection = collection(&name)?;
                if !self.synced.contains(&collection) {
                    return Ok(());
                }
                off(&self.sync, move |sync| {
                    sync.apply(&collection, &note, version, body.as_deref())
                })
                .await
            }
            SyncFrame::Synced { collection: name } => {
                let collection = collection(&name)?;
                if !self.synced.contains(&collection) {
                    return Ok(());
                }
                for (id, change) in off(&self.sync, move |sync| sync.outbox(&collection)).await? {
                    if self.sent.insert(id) {
                        write_frame(writer, &change).await?;
                    }
                }
                Ok(())
            }
            SyncFrame::Forget(forget) => self.forget(forget, writer).await,
            SyncFrame::Applied { id } => self.answered(id).await,
            SyncFrame::Refused { id, reason } => {
                tracing::warn!(id, %reason, "the hub refused a memory change, which is dropped");
                self.answered(id).await
            }
            _ => Err(SyncError::Protocol(OUT_OF_TURN)),
        }
    }

    async fn answered(&mut self, id: u64) -> Result<(), SyncError> {
        self.sent.remove(&id);
        off(&self.sync, move |sync| sync.sent(id)).await
    }
}
