//! Global memory collections kept in step between the hub and the nodes it
//! shares them with. A node opens one `memory` channel to each paired hub
//! that offers the `memory` feature, while its `[link] services` lists
//! `memory`, and closes it once they leave it out. The hub takes one per
//! node at a time, while it grants the node the `memory` scope. A process
//! sharing the hub's state has nothing to sync. Both sides wake on every
//! change this process makes to a global collection, and look again every
//! [`RESCAN`] for the rest.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use caudra_agent::memory::sync::{
    self, Held, HubSync, MEMORY_SYNC_VERSION, NodeChange, NodeSync, Plan, Planned, Refusal,
    SyncError, SyncFrame, collections, read_frame, write_frame,
};
use caudra_config::LinkService;
use caudra_link::control::{Control, MEMORY_FEATURE, Message};
use caudra_link::identity::random_id;
use caudra_link::{Channel, ChannelKind, CloseCode, Link, OpenHeader, Responder};
use caudra_storage::StateDir;
use caudra_storage::memory_collections::Collection;
use caudra_storage::memory_journal::MemoryJournal;
use caudra_storage::memory_sync::{Answer, Settle};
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
const MEMORY_UNSUPPORTED: &str = "memory sync runs on Linux and macOS only";
const SHARES_STATE: &str = "a process sharing the server's state has no memory to sync";
const MEMORY_UNLINKED: &str = "the process is not linked";
const MEMORY_OPEN_ALREADY: &str = "another process of the node syncs its memory";
const NO_HELLO: &str = "the memory channel did not open with a hello";
const NO_WELCOME: &str = "the hub did not welcome the memory channel";
const OTHER_VERSION: &str = "the other side speaks another version of memory sync";
const OUT_OF_TURN: &str = "a memory frame came out of turn";
const NO_COLLECTION: &str = "the frame names no valid collection";
const MANIFEST_TOO_LONG: &str = "a memory manifest named more notes than the hub takes";
/// How many notes one manifest names at most, over all its pages.
pub(super) const MAX_MANIFEST_NOTES: usize = 65_536;
/// How many bytes of note names one manifest carries at most, over all its
/// pages.
const MAX_MANIFEST_BYTES: usize = 16 * 1024 * 1024;
/// How many planned frames the hub reads the notes of at a time.
const FRAME_BATCH: usize = 64;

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

    /// Drops node `id`'s memberships and the answers kept for its changes,
    /// as its revocation does.
    pub(super) fn drop_memory_node(&self, id: &str) {
        let dropped = match self.memory.get() {
            Some(memory) => memory.sync.drop_node(id),
            None => MemoryJournal::open(&self.store)
                .and_then(|journal| journal.drop_sync_node(id))
                .map_err(SyncError::from),
        };
        if let Err(error) = dropped {
            tracing::warn!(node = %id, %error, "a revoked node's memory memberships stay");
        }
    }

    /// Serves a `memory` channel node `id` opened, unless the server shares
    /// no memory or runs on neither Linux nor macOS, the node is this machine, the hub does not grant it the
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
        if !cfg!(unix) {
            return Err(MEMORY_UNSUPPORTED.to_owned());
        }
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
/// error, and what reads them, which never resolves. A frame too large to
/// read is skipped.
fn incoming(
    mut reader: impl AsyncRead + Unpin,
) -> (
    mpsc::Receiver<Result<SyncFrame, SyncError>>,
    impl Future<Output = Result<(), SyncError>>,
) {
    let (sender, frames) = mpsc::channel(FRAME_BACKLOG);
    let reading = async move {
        loop {
            let read = match read_frame(&mut reader).await.transpose() {
                Some(Err(SyncError::Length(bytes))) => {
                    tracing::warn!(bytes, "skipped a memory frame too large to read");
                    continue;
                }
                read => read,
            };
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

/// Writes `frame`, or skips it with a warning when it does not fit one
/// frame, so one oversized note never ends the channel. False when skipped.
async fn send(
    writer: &mut (impl AsyncWrite + Unpin),
    frame: &SyncFrame,
) -> Result<bool, SyncError> {
    match write_frame(writer, frame).await {
        Ok(()) => Ok(true),
        Err(SyncError::Length(bytes)) => {
            tracing::warn!(bytes, "skipped a memory frame too large to send");
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

/// Keeps the channel open past an error that touches one note only, such
/// as a note file reached through a symbolic link.
fn per_note(done: Result<(), SyncError>) -> Result<(), SyncError> {
    match done {
        Err(SyncError::Memory(error)) => {
            tracing::warn!(%error, "a memory note did not sync");
            Ok(())
        }
        done => done,
    }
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
        manifests: HashMap::new(),
    };
    ended(
        future::or(reading, hub.serve(frames, &mut writer)).await,
        id,
        &control,
    );
}

/// The pages of one manifest received so far, and the bytes of names they
/// carried.
#[derive(Default)]
struct Pages {
    held: BTreeMap<String, Held>,
    missing: BTreeSet<String>,
    bytes: usize,
}

/// The hub's end of one node's memory channel.
struct HubChannel {
    sync: Arc<HubSync>,
    node: String,
    label: String,
    accepted: BTreeSet<String>,
    offered: BTreeSet<String>,
    /// The newest version of each collection the node was sent, once it
    /// sent its manifest, and the epoch of the membership it was sent
    /// under, which ends what it is sent once it changes.
    heads: HashMap<Collection, Head>,
    manifests: HashMap<Collection, Pages>,
}

/// What a node was sent of one collection.
#[derive(Debug, Clone, Copy)]
struct Head {
    version: u64,
    epoch: u64,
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
        let node = self.node.clone();
        let welcome = off(&self.sync, move |sync| sync.welcome(&node)).await?;
        if let SyncFrame::Welcome { offered, .. } = &welcome {
            self.offered.clone_from(offered);
        }
        let synced = self.synced();
        self.heads
            .retain(|collection, _| synced.contains(collection));
        self.manifests
            .retain(|collection, _| synced.contains(collection));
        write_frame(writer, &welcome).await
    }

    /// Sends what changed since the node was last sent anything: a new
    /// welcome when its memberships changed, else every Forget, tombstone
    /// and note above what each collection it synced was sent.
    async fn push(&mut self, writer: &mut (impl AsyncWrite + Unpin)) -> Result<(), SyncError> {
        let node = self.node.clone();
        let offered = off(&self.sync, move |sync| sync.offered(&node)).await?;
        if offered != self.offered {
            return self.welcome(writer).await;
        }
        for (collection, head) in self.heads.clone() {
            let read = collection.clone();
            let (newest, planned) = off(&self.sync, move |sync| {
                sync.refresh(&read)?;
                sync.notes_after(&read, head.version)
            })
            .await?;
            if !self
                .send_planned(&collection, head.epoch, planned, writer)
                .await?
            {
                return self.membership_ended(&collection, writer).await;
            }
            self.heads.insert(
                collection,
                Head {
                    version: newest,
                    epoch: head.epoch,
                },
            );
        }
        Ok(())
    }

    /// Forgets what was sent of `collection`, whose membership changed in
    /// the middle of a send, and welcomes the node again with what it is
    /// offered now.
    async fn membership_ended(
        &mut self,
        collection: &Collection,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), SyncError> {
        tracing::debug!(node = %self.node, %collection, "stopped a memory send: the membership changed");
        self.heads.remove(collection);
        self.welcome(writer).await
    }

    /// Sends `planned` of `collection`, reading the notes of a few frames at
    /// a time, each batch only while the node's membership is still the
    /// one of epoch `epoch`. False when it ended first.
    async fn send_planned(
        &self,
        collection: &Collection,
        epoch: u64,
        planned: Vec<Planned>,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<bool, SyncError> {
        let planned = Arc::new(planned);
        for start in (0..planned.len()).step_by(FRAME_BATCH) {
            let (node, read, batch) = (self.node.clone(), collection.clone(), Arc::clone(&planned));
            let frames = off(&self.sync, move |sync| {
                let end = (start + FRAME_BATCH).min(batch.len());
                sync.frames(&node, epoch, &read, &batch[start..end])
            })
            .await?;
            let Some(frames) = frames else {
                return Ok(false);
            };
            for frame in &frames {
                send(writer, frame).await?;
            }
        }
        Ok(true)
    }

    async fn receive(
        &mut self,
        frame: SyncFrame,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), SyncError> {
        match frame {
            SyncFrame::Hello { v, accepted } => self.hello(v, accepted, writer).await,
            SyncFrame::Manifest {
                collection: name,
                held,
                missing,
                done,
            } => {
                self.manifest(collection(&name)?, held, missing, done, writer)
                    .await
            }
            SyncFrame::Change {
                id,
                low,
                collection: name,
                name: note,
                base,
                body,
            } => {
                let change = NodeChange {
                    id,
                    low,
                    collection: collection(&name)?,
                    name: note,
                    base,
                    body,
                    forget: false,
                };
                self.change(change, writer).await
            }
            SyncFrame::Forget {
                id,
                low,
                collection: name,
                name: note,
                base,
            } => {
                let change = NodeChange {
                    id,
                    low,
                    collection: collection(&name)?,
                    name: note,
                    base,
                    body: None,
                    forget: true,
                };
                self.change(change, writer).await
            }
            _ => Err(SyncError::Protocol(OUT_OF_TURN)),
        }
    }

    /// Gathers a manifest's pages, and once the last came answers what the
    /// node lacks, then that it was sent. A collection the node does not
    /// sync gets nothing, and a manifest over [`MAX_MANIFEST_NOTES`] notes
    /// or [`MAX_MANIFEST_BYTES`] of names closes the channel. A missing note
    /// its page does not hold counts for nothing.
    async fn manifest(
        &mut self,
        collection: Collection,
        held: BTreeMap<String, Held>,
        mut missing: BTreeSet<String>,
        done: bool,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), SyncError> {
        if !self.synced().contains(&collection) {
            return Ok(());
        }
        missing.retain(|name| held.contains_key(name));
        let pages = self.manifests.entry(collection.clone()).or_default();
        pages.bytes += held.keys().chain(&missing).map(String::len).sum::<usize>();
        pages.held.extend(held);
        pages.missing.extend(missing);
        let (notes, bytes) = self
            .manifests
            .values()
            .fold((0, 0), |(notes, bytes), pages| {
                (notes + pages.held.len(), bytes + pages.bytes)
            });
        if notes > MAX_MANIFEST_NOTES || bytes > MAX_MANIFEST_BYTES {
            return Err(SyncError::Protocol(MANIFEST_TOO_LONG));
        }
        if !done {
            return Ok(());
        }
        let Pages { held, missing, .. } = self.manifests.remove(&collection).unwrap_or_default();
        let (node, read) = (self.node.clone(), collection.clone());
        let answer = off(&self.sync, move |sync| {
            sync.manifest(&node, &read, &held, &missing)
        })
        .await?;
        match answer {
            Ok(Plan {
                head,
                epoch,
                planned,
            }) => {
                if !self
                    .send_planned(&collection, epoch, planned, writer)
                    .await?
                {
                    return self.membership_ended(&collection, writer).await;
                }
                let synced = SyncFrame::Synced {
                    collection: collection.to_string(),
                };
                write_frame(writer, &synced).await?;
                self.heads.insert(
                    collection,
                    Head {
                        version: head,
                        epoch,
                    },
                );
            }
            Err(code) => {
                tracing::debug!(node = %self.node, ?code, "ignored a memory manifest");
            }
        }
        Ok(())
    }

    /// Takes a change or Forget from the node, refused for a collection it
    /// does not both accept and get offered.
    async fn change(
        &mut self,
        change: NodeChange,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), SyncError> {
        if !self.synced().contains(&change.collection) {
            let refused = SyncFrame::Refused {
                id: change.id,
                code: Refusal::NotMember,
            };
            return write_frame(writer, &refused).await;
        }
        let (node, label) = (self.node.clone(), self.label.clone());
        let frames = off(&self.sync, move |sync| sync.change(&node, &label, &change)).await?;
        for frame in &frames {
            send(writer, frame).await?;
        }
        Ok(())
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
/// after it ends or the hub refuses it. Nothing syncs off Linux and macOS.
async fn keep_in_step(
    state: StateDir,
    hub: String,
    link: Link,
    controller: String,
    mut policies: watch::Receiver<Arc<PolicySnapshot>>,
) {
    if !cfg!(unix) {
        return;
    }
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
        in_flight: HashMap::new(),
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

/// A change sent on this channel and not yet answered.
struct InFlight {
    collection: Collection,
    forget: bool,
}

/// A node's end of its memory channel.
struct NodeChannel {
    sync: Arc<NodeSync>,
    accepted: BTreeSet<String>,
    /// The collections both accepted here and offered by the hub.
    synced: BTreeSet<Collection>,
    /// The queued changes sent on this channel and not yet answered. Only
    /// answers to these count.
    in_flight: HashMap<u64, InFlight>,
}

impl NodeChannel {
    async fn serve(
        &mut self,
        mut frames: mpsc::Receiver<Result<SyncFrame, SyncError>>,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), SyncError> {
        let mut changed = sync::changed();
        self.hello(writer).await?;
        let Some(SyncFrame::Welcome { v, offered }) = frames.recv().await.transpose()? else {
            return Err(SyncError::Protocol(NO_WELCOME));
        };
        self.welcome(v, offered, writer).await?;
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
        let hello = off(&self.sync, NodeSync::hello).await?;
        if let SyncFrame::Hello { accepted, .. } = &hello {
            self.accepted.clone_from(accepted);
        }
        write_frame(writer, &hello).await
    }

    /// Takes the hub's welcome, then sends the manifest of each collection
    /// it syncs, which the hub answers with what it lacks, Forgets first.
    async fn welcome(
        &mut self,
        v: u64,
        offered: BTreeSet<String>,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), SyncError> {
        if v != MEMORY_SYNC_VERSION {
            return Err(SyncError::Protocol(OTHER_VERSION));
        }
        self.synced = collections(&offered.intersection(&self.accepted).cloned().collect());
        off(&self.sync, move |sync| sync.offered(&offered)).await?;
        self.manifests(writer).await
    }

    /// Queues what changed here in each collection it syncs, and sends the
    /// hub its manifest. A collection whose folder is missing sends none,
    /// so nothing is applied to it or sent from it until it is back.
    async fn manifests(&mut self, writer: &mut (impl AsyncWrite + Unpin)) -> Result<(), SyncError> {
        for collection in self.synced.clone() {
            let pages = off(&self.sync, move |sync| {
                sync.collect(&collection)?;
                sync.manifest(&collection)
            })
            .await?;
            for page in pages.into_iter().flatten() {
                write_frame(writer, &page).await?;
            }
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
            SyncFrame::Welcome { v, offered } => self.welcome(v, offered, writer).await,
            SyncFrame::Forgotten {
                collection: name,
                name: note,
                version,
            } => {
                let collection = collection(&name)?;
                if !self.synced.contains(&collection) {
                    return Ok(());
                }
                per_note(
                    off(&self.sync, move |sync| {
                        sync.forgotten(&collection, &note, version)
                    })
                    .await,
                )
            }
            SyncFrame::Note {
                collection: name,
                name: note,
                version,
                erased,
                body,
            } => {
                let collection = collection(&name)?;
                if !self.synced.contains(&collection) {
                    return Ok(());
                }
                per_note(
                    off(&self.sync, move |sync| {
                        sync.apply(&collection, &note, version, erased, body.as_deref())
                    })
                    .await,
                )
            }
            SyncFrame::Synced { collection: name } => {
                let collection = collection(&name)?;
                if !self.synced.contains(&collection) {
                    return Ok(());
                }
                self.send_outbox(collection, writer).await
            }
            SyncFrame::Applied {
                id,
                version,
                sibling,
            } => {
                self.answered(id, Ok(Answer { version, sibling }), writer)
                    .await
            }
            SyncFrame::Refused { id, code } => self.answered(id, Err(code), writer).await,
            _ => Err(SyncError::Protocol(OUT_OF_TURN)),
        }
    }

    /// Sends the changes of `collection` not yet in flight, oldest first.
    /// A Forget waits until every change of the collection sent before it
    /// is answered, and once it is sent nothing more of the collection goes
    /// until it is answered.
    async fn send_outbox(
        &mut self,
        collection: Collection,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), SyncError> {
        let read = collection.clone();
        let queued = off(&self.sync, move |sync| sync.outbox(&read)).await?;
        let mut waiting = self
            .in_flight
            .values()
            .any(|sent| sent.collection == collection);
        for change in queued {
            if let Some(sent) = self.in_flight.get(&change.id) {
                if sent.forget {
                    return Ok(());
                }
                continue;
            }
            if change.forget && waiting {
                return Ok(());
            }
            let (id, forget) = (change.id, change.forget);
            let read = collection.clone();
            let Some(frame) = off(&self.sync, move |sync| sync.freeze(&read, id)).await? else {
                continue;
            };
            if !send(writer, &frame).await? {
                let read = collection.clone();
                off(&self.sync, move |sync| {
                    sync.settle(&read, id, &Settle::Dropped)
                })
                .await?;
                continue;
            }
            self.in_flight.insert(
                id,
                InFlight {
                    collection: collection.clone(),
                    forget,
                },
            );
            waiting = true;
            if forget {
                return Ok(());
            }
        }
        Ok(())
    }

    /// Takes the answer to change `id`, when it is one this channel sent:
    /// taken, or refused. A refused change [`Refusal::kept`] keeps waits for
    /// the next wake; any other is dropped.
    async fn answered(
        &mut self,
        id: u64,
        answer: Result<Answer, Refusal>,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), SyncError> {
        let Some(sent) = self.in_flight.remove(&id) else {
            return Ok(());
        };
        let settle = match answer {
            Ok(answer) => Settle::Taken(answer),
            Err(code) if code.kept(sent.forget) => {
                tracing::info!(
                    id,
                    ?code,
                    forget = sent.forget,
                    "the hub cannot take a memory change yet"
                );
                return Ok(());
            }
            Err(code) => {
                tracing::warn!(
                    id,
                    ?code,
                    "the hub refused a memory change, which is dropped"
                );
                Settle::Dropped
            }
        };
        let read = sent.collection.clone();
        if !off(&self.sync, move |sync| sync.settle(&read, id, &settle)).await? {
            tracing::debug!(
                id,
                "a memory change's collection is no longer accepted from the hub"
            );
        }
        self.send_outbox(sent.collection, writer).await
    }
}
