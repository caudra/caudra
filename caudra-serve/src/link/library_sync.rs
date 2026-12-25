//! The hub library entries a managed node holds, kept in step with the hub
//! that manages it. A node opens one `library` channel to that hub alone,
//! while the hub offers the `library` feature, and closes it once another
//! hub manages it or none does. The hub takes one per node, from a remote
//! node it manages: a process sharing the hub's state holds the hub's own
//! copies already. The hub sends the manifest of what the node holds, again
//! each time it changes; the node asks for the files it holds no copy of,
//! applies the manifest once they came, and says how that went, which the
//! hub keeps in memory as each holder's status.
//!
//! Once its hub no longer manages it, as after a hand-over, a removal or a
//! revocation, the node empties its hub-managed directory and pauses the
//! spaces that hub gave it, all but General. A link that only dropped changes
//! neither.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{self, ErrorKind};
use std::mem;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use caudra_agent::secrets::scope::hand_over_after_hub;
use caudra_config::global_config_path;
use caudra_link::control::{Control, LIBRARY_FEATURE, Message};
use caudra_link::identity::{Locator, random_id};
use caudra_link::{
    Channel, ChannelKind, CloseCode, Link, LinkError, Management, OpenHeader, Responder,
};
use caudra_storage::StateDir;
#[cfg(caudra_computers)]
use caudra_storage::computers::ComputerStore;
use caudra_storage::hub_managed::hub_managed_dir;
use caudra_storage::sessions::{SESSIONS_DB_FILE, SessionDatabase};
use futures_lite::future;
use futures_lite::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, split};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};
use tokio::time;

use super::dial::LinkStore;
use super::hub_library::{HolderStatus, library_catalog};
use super::hub_provider_accounts::{Tenures, managed_in};
use super::library_store::{LibraryEntry, MAX_ENTRIES};
use super::{LinkHub, NodeKind, blocking};
use crate::manage::Managers;
use crate::manage::library::mirror::{
    self, Manifest, ManifestEntry, ManifestFile, ManifestState, MirrorLock, read_manifest,
};
use crate::manage::library::store::file_digest;
#[cfg(caudra_computers)]
use crate::node::SELF_NODE;

/// What a `library` channel's frames speak, which the node's hello names.
/// The hub closes a channel whose hello names another.
pub(crate) const LIBRARY_SYNC_VERSION: u64 = 2;
/// The most bytes one frame carries.
pub(super) const MAX_LIBRARY_FRAME: usize = 4 * 1024 * 1024;
/// About how many bytes of entries one manifest page, or of names one want
/// page, carries at most.
const PAGE_BYTES: usize = 1024 * 1024;
/// What one wanted file costs beyond its entry id and path.
const WANTED_BYTES: usize = 32;
/// How many bytes of a file one frame carries, before base64.
const FILE_CHUNK: usize = 1024 * 1024;
/// How many files one manifest names at most, over all its entries.
const MAX_MANIFEST_FILES: usize = 65_536;
const MIB: u64 = 1024 * 1024;
/// How many MiB of files a node holds of one hub at most, which it fetches
/// into memory before it applies them.
const MAX_ASSIGNED_MIB: u64 = 256;
const MAX_ASSIGNED_BYTES: u64 = MAX_ASSIGNED_MIB * MIB;
/// How many bytes of ids, names, revisions, paths and digests one manifest
/// carries at most, over all its pages.
const MAX_MANIFEST_METADATA: usize = 16 * 1024 * 1024;
/// How much of a node's reason the hub keeps.
const MAX_FAILURE_CHARS: usize = 512;
/// How long a node waits before it opens a channel again after one ended
/// or the hub refused it, doubling up to [`REOPEN_MAX`].
const REOPEN_FIRST: Duration = Duration::from_secs(1);
const REOPEN_MAX: Duration = Duration::from_secs(60);
/// How many frames a hub holds of one node before it reads on, each at most
/// [`MAX_LIBRARY_FRAME`] bytes.
const FRAME_BACKLOG: usize = 4;
const LENGTH_BYTES: usize = 4;
const SHARES_STATE: &str = "a process sharing the hub's state holds the hub's own library";
const NOT_MANAGED: &str = "the hub does not manage the node";
const OPEN_ALREADY: &str = "another process of the node syncs its library";
const NO_HELLO: &str = "the library channel did not open with a hello";
const OTHER_VERSION: &str = "the node speaks another version of library sync";
const OUT_OF_TURN: &str = "a library frame came out of turn";
const NOT_ASSIGNED: &str = "the node wanted a file the manifest does not name";
const NOT_WANTED: &str = "the hub sent a file the node did not want";
const NOT_BASE64: &str = "the hub sent file content that is not base64";
const FILE_OVERRUN: &str = "the hub sent file content past its offset or size";
const OTHER_HUB: &str = "the manifest names another hub";
const MANIFEST_TOO_LONG: &str = "the manifest names more entries or files than a node takes";
const CLOSED_INSIDE: &str = "the library channel closed inside a frame";
const NOT_MANAGING: &str = "the hub that sent the manifest does not manage this node";

/// Why a node takes none of a manifest.
#[derive(Debug, thiserror::Error)]
#[error("the hub assigned more than {MAX_ASSIGNED_MIB} MiB of files")]
struct TooLarge;

/// One frame of a `library` channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum LibraryFrame {
    /// Node, first: the version of library sync it speaks.
    Hello { v: u64 },
    /// Hub: one page of manifest `seq`, the entries the node holds, by the
    /// hub's id. The last page is `last`.
    Manifest {
        seq: u64,
        hub: String,
        entries: Vec<ManifestEntry>,
        last: bool,
    },
    /// Node: one page of the files of manifest `seq` it holds no copy of.
    Want { seq: u64, files: Vec<Wanted> },
    /// Hub: `data`, in base64, at `offset` of a wanted file.
    File {
        seq: u64,
        entry: String,
        path: String,
        offset: u64,
        data: String,
    },
    /// Hub: it sent each file of one want page of manifest `seq`, but those
    /// it no longer keeps.
    Sent { seq: u64 },
    /// Node: it holds what manifest `seq` names now.
    Applied { seq: u64 },
    /// Node: it could not apply manifest `seq`, and why.
    Failed { seq: u64, error: String },
}

/// A file a node asks for, by its entry's id and its path in the entry.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Wanted {
    pub entry: String,
    pub path: String,
}

#[derive(Debug, thiserror::Error)]
pub(super) enum SyncError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("library frame is not valid: {0}")]
    Json(#[from] serde_json::Error),
    #[error("library frame of {0} bytes is empty or too large")]
    Length(usize),
    #[error("{0}")]
    Protocol(&'static str),
    #[error("the hub library did not read: {0}")]
    Library(String),
}

impl From<LinkError> for SyncError {
    fn from(error: LinkError) -> Self {
        Self::Io(io::Error::other(error))
    }
}

impl SyncError {
    /// Whether the far end broke the protocol, which closes the channel as
    /// such rather than as one that ended.
    fn broke_protocol(&self) -> bool {
        matches!(self, Self::Json(_) | Self::Length(_) | Self::Protocol(_))
    }
}

fn library_error(error: impl ToString) -> SyncError {
    SyncError::Library(error.to_string())
}

/// Reads the next frame, `None` once the channel ends. A frame over
/// [`MAX_LIBRARY_FRAME`] breaks the protocol.
pub(super) async fn read_frame(
    reader: &mut (impl AsyncRead + Unpin),
) -> Result<Option<LibraryFrame>, SyncError> {
    let mut length = [0; LENGTH_BYTES];
    if reader.read(&mut length[..1]).await? == 0 {
        return Ok(None);
    }
    reader.read_exact(&mut length[1..]).await?;
    let length = u32::from_be_bytes(length) as usize;
    if length == 0 || length > MAX_LIBRARY_FRAME {
        return Err(SyncError::Length(length));
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).await.map_err(|error| {
        if error.kind() == ErrorKind::UnexpectedEof {
            SyncError::Protocol(CLOSED_INSIDE)
        } else {
            error.into()
        }
    })?;
    Ok(Some(serde_json::from_slice(&body)?))
}

/// Writes `frame`, refused as [`SyncError::Length`] before anything is
/// written when it is over [`MAX_LIBRARY_FRAME`].
pub(super) async fn write_frame(
    writer: &mut (impl AsyncWrite + Unpin),
    frame: &LibraryFrame,
) -> Result<(), SyncError> {
    let body = serde_json::to_vec(frame)?;
    let length = u32::try_from(body.len())
        .ok()
        .filter(|length| *length as usize <= MAX_LIBRARY_FRAME)
        .ok_or(SyncError::Length(body.len()))?;
    let mut framed = Vec::with_capacity(LENGTH_BYTES + body.len());
    framed.extend_from_slice(&length.to_be_bytes());
    framed.extend_from_slice(&body);
    writer.write_all(&framed).await?;
    writer.flush().await?;
    Ok(())
}

/// Splits `items` into pages of about [`PAGE_BYTES`] each, as `cost` weighs
/// one, with at least one page.
fn paged<T>(items: Vec<T>, cost: impl Fn(&T) -> usize) -> Vec<Vec<T>> {
    let mut pages = Vec::new();
    let mut page = Vec::new();
    let mut bytes = 0;
    for item in items {
        let item_bytes = cost(&item);
        if !page.is_empty() && bytes + item_bytes > PAGE_BYTES {
            pages.push(mem::take(&mut page));
            bytes = 0;
        }
        bytes += item_bytes;
        page.push(item);
    }
    pages.push(page);
    pages
}

/// Closes channel `id` on `control` when `ended` says it broke the
/// protocol.
fn ended(ended: Result<(), SyncError>, id: u32, control: &Control) {
    match ended {
        Ok(()) => {}
        Err(error) if error.broke_protocol() => {
            tracing::warn!(%error, "closed a library channel that broke its protocol");
            close_broken(control, id);
        }
        Err(SyncError::Library(error)) => {
            tracing::warn!(%error, "ended a library channel: the hub library did not read");
        }
        Err(error) => tracing::debug!(%error, "a library channel ended"),
    }
}

pub(super) fn close_broken(control: &Control, id: u32) {
    let _ = control.send(Message::ChannelClosed {
        channel: id.to_string(),
        code: CloseCode::ProtocolError,
    });
}

/// The library channels open now, and what each node last said of the
/// manifest it was sent, which lasts until the hub stops.
pub(super) struct HubLibrarySync {
    syncing: Mutex<HashSet<String>>,
    reports: Mutex<HashMap<String, Report>>,
    /// Moves each time a channel opens or ends, or a node reports.
    reported: watch::Sender<u64>,
    /// Each file sent, in order.
    #[cfg(test)]
    sent_files: Mutex<Vec<Wanted>>,
}

/// What node said of the manifests it was sent while the hub managed it in
/// `tenure`.
#[derive(Debug, Clone)]
struct Report {
    tenure: Locator,
    /// The revision of each entry it holds, by the entry's id.
    held: BTreeMap<String, String>,
    /// The entries of the last manifest it could not apply, and why.
    failed: Option<(BTreeMap<String, String>, String)>,
}

/// The library channels open, and the nodes' reports, as one listing reads
/// them.
pub(super) struct SyncReports {
    syncing: HashSet<String>,
    reports: HashMap<String, Report>,
}

impl SyncReports {
    /// How far `node`, managed in `tenure`, is with `entry`: `current` once
    /// it holds the entry's revision, `failed` while it could not apply it,
    /// `pending` while its library channel is open, else `offline`. With the
    /// node's reason when it failed.
    pub(super) fn of(
        &self,
        node: &str,
        tenure: Option<&Locator>,
        entry: &LibraryEntry,
    ) -> (HolderStatus, Option<String>) {
        let holds = |held: &BTreeMap<String, String>| held.get(&entry.id) == Some(&entry.revision);
        let report = self
            .reports
            .get(node)
            .filter(|report| Some(&report.tenure) == tenure);
        if report.is_some_and(|report| holds(&report.held)) {
            return (HolderStatus::Current, None);
        }
        if let Some((_, error)) = report
            .and_then(|report| report.failed.as_ref())
            .filter(|(failed, _)| holds(failed))
        {
            return (HolderStatus::Failed, Some(error.clone()));
        }
        match self.syncing.contains(node) {
            true => (HolderStatus::Pending, None),
            false => (HolderStatus::Offline, None),
        }
    }
}

impl HubLibrarySync {
    pub(super) fn new() -> Self {
        Self {
            syncing: Mutex::default(),
            reports: Mutex::default(),
            reported: watch::Sender::new(0),
            #[cfg(test)]
            sent_files: Mutex::default(),
        }
    }

    fn syncing(&self) -> MutexGuard<'_, HashSet<String>> {
        self.syncing.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn reports(&self) -> MutexGuard<'_, HashMap<String, Report>> {
        self.reports.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn moved(&self) {
        self.reported.send_modify(|generation| *generation += 1);
    }

    pub(super) fn reports_now(&self) -> SyncReports {
        SyncReports {
            syncing: self.syncing().clone(),
            reports: self.reports().clone(),
        }
    }

    /// Keeps what `node`, managed in `tenure`, said of the manifest that
    /// named `entries`: applied, or failed with its reason.
    fn report(
        &self,
        node: &str,
        tenure: &Locator,
        entries: BTreeMap<String, String>,
        outcome: Result<(), String>,
    ) {
        {
            let mut reports = self.reports();
            let report = reports
                .entry(node.to_owned())
                .and_modify(|report| {
                    if report.tenure != *tenure {
                        report.held.clear();
                        report.failed = None;
                        report.tenure = tenure.clone();
                    }
                })
                .or_insert_with(|| Report {
                    tenure: tenure.clone(),
                    held: BTreeMap::new(),
                    failed: None,
                });
            match outcome {
                Ok(()) => {
                    report.held = entries;
                    report.failed = None;
                }
                Err(error) => {
                    let error = error.chars().take(MAX_FAILURE_CHARS).collect();
                    report.failed = Some((entries, error));
                }
            }
        }
        self.moved();
    }
}

/// Node `node`'s one library channel, which the hub refuses another while
/// it is held.
struct Syncing {
    links: Arc<LinkHub>,
    node: String,
}

impl Drop for Syncing {
    fn drop(&mut self) {
        self.links.library_sync.syncing().remove(&self.node);
        self.links.library_sync.moved();
    }
}

impl LinkHub {
    /// Serves a `library` channel node `id` opened, unless the node is this
    /// machine, the hub does not manage it, or another of its processes
    /// syncs already.
    pub(super) async fn open_library(
        self: Arc<Self>,
        id: String,
        kind: NodeKind,
        responder: Responder,
        control: Control,
    ) {
        let syncing = match self.admit_library(&id, kind) {
            Ok(syncing) => syncing,
            Err(reason) => {
                tracing::debug!(node = %id, %reason, "refused a library channel");
                let _ = responder.refuse(CloseCode::PolicyDenied);
                return;
            }
        };
        match responder.accept().await {
            Ok(channel) => serve_library(&syncing, channel, control).await,
            Err(error) => tracing::debug!(node = %id, %error, "a library channel did not open"),
        }
    }

    fn admit_library(self: &Arc<Self>, id: &str, kind: NodeKind) -> Result<Syncing, &'static str> {
        if kind == NodeKind::Local {
            return Err(SHARES_STATE);
        }
        let managed = self
            .linked()
            .get(id)
            .is_some_and(|node| node.management == Management::Managing);
        if !managed {
            return Err(NOT_MANAGED);
        }
        if !self.library_sync.syncing().insert(id.to_owned()) {
            return Err(OPEN_ALREADY);
        }
        self.library_sync.moved();
        Ok(Syncing {
            links: Arc::clone(self),
            node: id.to_owned(),
        })
    }

    /// Whether node `id` has its library channel open.
    #[cfg(test)]
    pub(crate) fn syncs_library(&self, id: &str) -> bool {
        self.library_sync.syncing().contains(id)
    }

    /// Moves each time a library channel opens or ends, or a node reports.
    #[cfg(test)]
    pub(crate) fn library_reported(&self) -> watch::Receiver<u64> {
        self.library_sync.reported.subscribe()
    }

    /// The revision of each entry node `id` last said it holds, by id.
    #[cfg(test)]
    pub(crate) fn library_held(&self, id: &str) -> Option<BTreeMap<String, String>> {
        self.library_sync
            .reports()
            .get(id)
            .map(|report| report.held.clone())
    }

    /// Each file the hub sent a node since it last asked, in order.
    #[cfg(test)]
    pub(crate) fn take_sent_library_files(&self) -> Vec<(String, String)> {
        mem::take(&mut *self.library_sync.sent_files.lock().unwrap())
            .into_iter()
            .map(|Wanted { entry, path }| (entry, path))
            .collect()
    }
}

/// The frames `reader` reads, each as it arrives, ending after the first
/// error, and what reads them, which never resolves.
fn incoming(
    mut reader: impl AsyncRead + Unpin,
) -> (
    mpsc::Receiver<Result<LibraryFrame, SyncError>>,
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

async fn serve_library(syncing: &Syncing, channel: Channel, control: Control) {
    let id = channel.id();
    let (reader, mut writer) = split(channel);
    let (frames, reading) = incoming(reader);
    let mut hub = HubChannel {
        links: Arc::clone(&syncing.links),
        node: syncing.node.clone(),
        seq: 0,
        sent: None,
    };
    let served = future::or(reading, hub.serve(frames, &mut writer)).await;
    if !served.as_ref().is_err_and(SyncError::broke_protocol) {
        let _ = writer.close().await;
    }
    ended(served, id, &control);
}

/// The manifest sent last, and the tenure it was sent in.
struct Sent {
    tenure: Locator,
    manifest: Manifest,
}

/// The hub's end of one node's library channel.
struct HubChannel {
    links: Arc<LinkHub>,
    node: String,
    /// The number of the manifest sent last.
    seq: u64,
    sent: Option<Sent>,
}

/// The manifest of what node `node` holds, the entries it was given and
/// those every node the hub manages holds, and the tenure the hub manages
/// it in, `None` once it does not.
fn node_manifest(links: &LinkHub, node: &str) -> Result<Option<(Locator, Manifest)>, SyncError> {
    let Some(tenure) = managed_in(links, node).map_err(library_error)? else {
        return Ok(None);
    };
    let catalog = library_catalog(links).map_err(library_error)?;
    let tenures = Tenures::from([(node.to_owned(), tenure.clone())]);
    let (_, held) = links
        .hub_provider_accounts
        .held(&tenures)
        .map_err(library_error)?;
    let mut ids = held
        .get(node)
        .map(|held| held.library.clone())
        .unwrap_or_default();
    let assigned: BTreeSet<String> = ids.iter().cloned().collect();
    ids.extend(
        catalog
            .stored
            .all_nodes
            .iter()
            .filter(|id| !assigned.contains(*id))
            .cloned(),
    );
    let manifest = links
        .hub_library
        .manifest(&links.own_id().to_string(), &catalog, &ids)
        .map_err(library_error)?;
    Ok(Some((tenure, manifest)))
}

impl HubChannel {
    async fn serve(
        &mut self,
        mut frames: mpsc::Receiver<Result<LibraryFrame, SyncError>>,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), SyncError> {
        let mut changes = self.links.hub_library.changes();
        let Some(LibraryFrame::Hello { v }) = frames.recv().await.transpose()? else {
            return Err(SyncError::Protocol(NO_HELLO));
        };
        if v != LIBRARY_SYNC_VERSION {
            return Err(SyncError::Protocol(OTHER_VERSION));
        }
        changes.borrow_and_update();
        if !self.push(writer).await? {
            return Ok(());
        }
        loop {
            tokio::select! {
                frame = frames.recv() => match frame {
                    Some(frame) => self.receive(frame?, writer).await?,
                    None => return Ok(()),
                },
                changed = changes.changed() => {
                    if changed.is_err() || !self.push(writer).await? {
                        return Ok(());
                    }
                }
            }
        }
    }

    /// Sends the manifest of what the node holds now, unless it was sent
    /// last. False once the hub no longer manages the node, which ends the
    /// channel.
    async fn push(&mut self, writer: &mut (impl AsyncWrite + Unpin)) -> Result<bool, SyncError> {
        let (links, node) = (Arc::clone(&self.links), self.node.clone());
        let Some((tenure, manifest)) = blocking(move || node_manifest(&links, &node)).await??
        else {
            tracing::debug!(node = %self.node, "ended a library channel: the hub no longer manages the node");
            return Ok(false);
        };
        if self
            .sent
            .as_ref()
            .is_some_and(|sent| sent.tenure == tenure && sent.manifest == manifest)
        {
            return Ok(true);
        }
        self.seq += 1;
        let pages = paged(manifest.entries.clone(), |entry| {
            serde_json::to_vec(entry).map_or(0, |bytes| bytes.len())
        });
        let count = pages.len();
        for (index, entries) in pages.into_iter().enumerate() {
            let page = LibraryFrame::Manifest {
                seq: self.seq,
                hub: manifest.hub.clone(),
                entries,
                last: index + 1 == count,
            };
            write_frame(writer, &page).await?;
        }
        tracing::debug!(node = %self.node, seq = self.seq, entries = manifest.entries.len(), "sent a node the manifest of its library");
        self.sent = Some(Sent { tenure, manifest });
        Ok(true)
    }

    async fn receive(
        &mut self,
        frame: LibraryFrame,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), SyncError> {
        match frame {
            LibraryFrame::Want { seq, files } => self.want(seq, files, writer).await,
            LibraryFrame::Applied { seq } => {
                if self.current(seq)? {
                    self.report(Ok(()));
                }
                Ok(())
            }
            LibraryFrame::Failed { seq, error } => {
                if self.current(seq)? {
                    self.report(Err(error));
                }
                Ok(())
            }
            _ => Err(SyncError::Protocol(OUT_OF_TURN)),
        }
    }

    /// Whether `seq` names the manifest sent last: an older one is stale,
    /// and a later one, or any before the first, out of turn.
    fn current(&self, seq: u64) -> Result<bool, SyncError> {
        if self.sent.is_none() || seq > self.seq {
            return Err(SyncError::Protocol(OUT_OF_TURN));
        }
        Ok(seq == self.seq)
    }

    fn report(&self, outcome: Result<(), String>) {
        let Some(sent) = &self.sent else {
            return;
        };
        match &outcome {
            Ok(()) => {
                tracing::info!(node = %self.node, seq = self.seq, entries = sent.manifest.entries.len(), "a node holds the library entries it was given");
            }
            Err(error) => {
                tracing::warn!(node = %self.node, seq = self.seq, %error, "a node could not take the library entries it was given");
            }
        }
        let entries = sent
            .manifest
            .entries
            .iter()
            .map(|entry| (entry.id.clone(), entry.revision.clone()))
            .collect();
        self.links
            .library_sync
            .report(&self.node, &sent.tenure, entries, outcome);
    }

    /// Sends each file of `files`, which the manifest sent last names, in
    /// chunks, then that they were sent. A file whose revision the library
    /// no longer keeps is skipped: the change that dropped it sends a new
    /// manifest.
    async fn want(
        &mut self,
        seq: u64,
        files: Vec<Wanted>,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), SyncError> {
        if !self.current(seq)? {
            return Ok(());
        }
        let Some(sent) = &self.sent else {
            return Err(SyncError::Protocol(OUT_OF_TURN));
        };
        let mut by_entry: BTreeMap<String, (ManifestEntry, BTreeSet<String>)> = BTreeMap::new();
        for Wanted { entry, path } in files {
            let named = sent
                .manifest
                .entries
                .iter()
                .find(|named| named.id == entry)
                .filter(|named| named.files.iter().any(|file| file.path == path))
                .ok_or(SyncError::Protocol(NOT_ASSIGNED))?;
            by_entry
                .entry(entry)
                .or_insert_with(|| (named.clone(), BTreeSet::new()))
                .1
                .insert(path);
        }
        for (entry, paths) in by_entry.into_values() {
            let (links, read) = (Arc::clone(&self.links), entry.clone());
            let files = match blocking(move || links.hub_library.entry_files(&read)).await? {
                Ok(files) => files,
                Err(error) => {
                    tracing::warn!(node = %self.node, entry = %entry.id, %error, "skipped the files of a library entry that no longer read");
                    continue;
                }
            };
            for file in files.iter().filter(|file| paths.contains(&file.path)) {
                for (index, chunk) in file.bytes.chunks(FILE_CHUNK).enumerate() {
                    let frame = LibraryFrame::File {
                        seq,
                        entry: entry.id.clone(),
                        path: file.path.clone(),
                        offset: (index * FILE_CHUNK) as u64,
                        data: STANDARD.encode(chunk),
                    };
                    write_frame(writer, &frame).await?;
                }
                #[cfg(test)]
                self.links
                    .library_sync
                    .sent_files
                    .lock()
                    .unwrap()
                    .push(Wanted {
                        entry: entry.id.clone(),
                        path: file.path.clone(),
                    });
            }
        }
        write_frame(writer, &LibraryFrame::Sent { seq }).await
    }
}

/// Empties the hub-managed library of the state `store` keeps unless a hub
/// may keep what it holds, as [`settle_locked`] says, and answers the hub
/// that manages the node with its tenure, `None` when none does.
pub(super) fn settle_library(store: &LinkStore) -> Result<Option<(String, Locator)>, LinkError> {
    let root = hub_managed_dir(store.root());
    let lock = MirrorLock::take(&root).map_err(io::Error::other)?;
    settle_locked(store, &root, &lock)
}

/// Runs `change` of which hub manages the node with the hub-managed library
/// held, then settles it, so a node no hub manages keeps no hub's copies
/// even when no node process runs. A settle that fails only warns: the
/// change landed, and the next start settles again.
pub(super) fn changing_management<T>(
    store: &LinkStore,
    change: impl FnOnce() -> Result<T, LinkError>,
) -> Result<T, LinkError> {
    let root = hub_managed_dir(store.root());
    let lock = MirrorLock::take(&root).map_err(io::Error::other)?;
    let changed = change()?;
    if let Err(error) = settle_locked(store, &root, &lock) {
        tracing::warn!(%error, root = %root.display(), "could not empty the hub-managed library after management changed");
    }
    Ok(changed)
}

/// Empties `root` unless its manifest reads and names the hub that manages
/// the node, or this machine's own hub while none manages it: a root with
/// no readable manifest, as a sync cut short or a newer build leaves, holds
/// nothing a hub may keep. The spaces another hub gave the node are released,
/// as [`caudra_storage::spaces::Spaces::release`] says, and the secrets of the
/// spaces a hub deleted go to their heirs.
fn settle_locked(
    store: &LinkStore,
    root: &Path,
    lock: &MirrorLock,
) -> Result<Option<(String, Locator)>, LinkError> {
    let managing = store
        .managers()
        .managing()?
        .map(|(hub, enrollment)| (hub, enrollment.tenure().clone()));
    let managing_hub = managing.as_ref().map(|(hub, _)| hub.as_str());
    if store.root().join(SESSIONS_DB_FILE).is_file() {
        let state = StateDir::from_path(store.root().to_owned());
        match SessionDatabase::open_state(&state) {
            Ok(database) => {
                if let Err(error) = database.spaces().release(managing_hub) {
                    tracing::warn!(%error, "could not release the spaces of a hub that no longer manages this machine");
                }
                if let Some(config) = global_config_path() {
                    hand_over_after_hub(&database, &config);
                }
            }
            Err(error) => {
                tracing::warn!(%error, "could not open the spaces of this machine");
            }
        }
        #[cfg(caudra_computers)]
        match ComputerStore::open(&state) {
            Ok(mut computers) => {
                if let Err(error) = computers.detach_unmanaged(SELF_NODE, managing_hub) {
                    tracing::warn!(%error,"cannot detach unmanaged template mirrors");
                }
            }
            Err(error) => tracing::warn!(%error,"cannot open template mirrors"),
        }
    }
    let own = store.identity().public().node_id().to_string();
    let written_by = match read_manifest(root) {
        ManifestState::Current(manifest) => Some(manifest.hub),
        ManifestState::Absent | ManifestState::Unreadable(_) => None,
    };
    let kept = written_by.as_deref().is_some_and(|hub| match managing_hub {
        Some(managing) => hub == managing,
        None => hub == own,
    });
    if !kept {
        tracing::debug!(
            ?written_by,
            ?managing_hub,
            "settling the hub-managed library: no hub that may keep it wrote it"
        );
        mirror::wipe(lock, root).map_err(io::Error::other)?;
    }
    #[cfg(test)]
    store.library_settled().send_modify(|settled| *settled += 1);
    Ok(managing)
}

/// Keeps the hub-managed library in step with hub `hub` over `link` while
/// the hub offers the `library` feature and manages this node, empties it
/// once another hub manages the node or none does, and opens the channel
/// again a while after it ends or the hub refuses it. Never resolves.
pub(super) async fn keep_library(link: &Link, store: &Arc<LinkStore>, hub: &str) -> LinkError {
    let offered = matches!(
        link.ready().await,
        Ok(negotiated) if negotiated.peer.features.contains(LIBRARY_FEATURE)
    );
    let mut changes = store.management_changes();
    let mut reopen = REOPEN_FIRST;
    loop {
        changes.borrow_and_update();
        let settling = Arc::clone(store);
        let managing = match blocking(move || settle_library(&settling)).await {
            Ok(Ok(managing)) => managing,
            Ok(Err(error)) | Err(error) => {
                tracing::debug!(%hub, %error, "could not read which hub manages this node");
                None
            }
        };
        let tenure = match managing {
            Some((managing, tenure)) if offered && managing == hub => tenure,
            _ => {
                if changes.changed().await.is_err() {
                    break;
                }
                continue;
            }
        };
        match sync_over(link, store, hub, tenure, &mut reopen, &mut changes).await {
            Ok(Synced::Moved) => continue,
            Ok(Synced::Ended) => {}
            Err(error) => tracing::debug!(%hub, %error, "the library channel to the hub ended"),
        }
        tokio::select! {
            () = time::sleep(reopen) => {}
            changed = changes.changed() => if changed.is_err() { break },
        }
        reopen = (reopen * 2).min(REOPEN_MAX);
    }
    future::pending().await
}

/// How a library channel ended without breaking.
enum Synced {
    /// The hub closed it.
    Ended,
    /// Which hub manages the node may have changed, and the node closed it.
    Moved,
}

/// Opens a library channel over `link` and syncs over it, while `hub`
/// manages the node in `tenure`, until it ends or `changes` says which hub
/// manages the node may have changed, setting `reopen` back to its first
/// wait once the hub took it.
async fn sync_over(
    link: &Link,
    store: &LinkStore,
    hub: &str,
    tenure: Locator,
    reopen: &mut Duration,
    changes: &mut watch::Receiver<u64>,
) -> Result<Synced, SyncError> {
    let request = random_id().map_err(io::Error::other)?;
    let header = OpenHeader::new(
        ChannelKind::Library,
        request.to_string(),
        store.identity().public().node_id().to_string(),
    );
    let channel = link.open(header).await?;
    let id = channel.id();
    *reopen = REOPEN_FIRST;
    let (mut reader, mut writer) = split(channel);
    let mut node = NodeChannel {
        hub: hub.to_owned(),
        tenure,
        root: hub_managed_dir(store.root()),
        managers: store.managers(),
        latest: 0,
        pages: None,
        fetching: None,
        fetched: HashMap::new(),
    };
    let served: Result<Synced, SyncError> = future::or(
        async {
            node.serve(&mut reader, &mut writer).await?;
            Ok(Synced::Ended)
        },
        async {
            match changes.changed().await {
                Ok(()) => Ok(Synced::Moved),
                Err(_) => future::pending().await,
            }
        },
    )
    .await;
    match &served {
        Err(error) if error.broke_protocol() => {
            tracing::warn!(%hub, %error, "closed the library channel to a hub that broke its protocol");
            close_broken(&link.control(), id);
        }
        _ => {
            let _ = writer.close().await;
        }
    }
    served
}

/// The pages of one manifest received so far.
struct Pages {
    seq: u64,
    entries: Vec<ManifestEntry>,
    files: usize,
    /// The bytes of ids, names, revisions, paths and digests they carry.
    metadata: usize,
}

/// The files of manifest `seq` asked for, and the want pages not yet
/// answered.
struct Fetching {
    seq: u64,
    manifest: Manifest,
    files: BTreeMap<(String, String), Incoming>,
    pages_left: usize,
}

/// A file as it arrives.
struct Incoming {
    size: u64,
    digest: String,
    bytes: Vec<u8>,
}

/// A node's end of its library channel.
struct NodeChannel {
    hub: String,
    /// The tenure the hub managed the node in as the channel opened, which
    /// every apply needs to still hold.
    tenure: Locator,
    root: PathBuf,
    managers: Managers,
    /// The number of the last manifest received whole.
    latest: u64,
    pages: Option<Pages>,
    fetching: Option<Fetching>,
    /// The files fetched and not yet applied, by digest.
    fetched: HashMap<String, Vec<u8>>,
}

/// Whether `hub` manages the node whose pins `managers` reads in `tenure`.
pub(super) fn enrolled(managers: &Managers, hub: &str, tenure: &Locator) -> Result<(), String> {
    match managers.enrollment(hub) {
        Ok(Some(enrollment)) if enrollment.tenure() == tenure => Ok(()),
        Ok(_) => Err(NOT_MANAGING.to_owned()),
        Err(error) => Err(error.to_string()),
    }
}

/// What a node mirrors: `desired`, while its hub manages the node in
/// `tenure`.
struct Mirroring {
    root: PathBuf,
    managers: Managers,
    tenure: Locator,
    desired: Manifest,
}

impl Mirroring {
    /// The files of `desired` the root lacks, once it is a manifest a node
    /// takes and while its hub manages the node.
    fn wanted(&self) -> Result<Vec<(String, ManifestFile)>, String> {
        let wanted =
            mirror::wanted(&self.root, &self.desired).map_err(|error| error.to_string())?;
        enrolled(&self.managers, &self.desired.hub, &self.tenure)?;
        Ok(wanted)
    }

    /// Brings the root to `desired` from the files `fetched` holds, by
    /// digest, with the hub-managed library held, landing nothing unless
    /// its hub still manages the node in the same tenure as it lands.
    fn apply(&self, fetched: &HashMap<String, Vec<u8>>) -> Result<(), String> {
        let lock = MirrorLock::take(&self.root).map_err(|error| error.to_string())?;
        mirror::apply(
            &lock,
            &self.root,
            &self.desired,
            |_, file| {
                fetched
                    .get(&file.digest)
                    .cloned()
                    .ok_or_else(|| ErrorKind::NotFound.into())
            },
            || enrolled(&self.managers, &self.desired.hub, &self.tenure),
        )
        .map_err(|error| error.to_string())
    }
}

/// The bytes of ids, names, revisions, paths and digests `entry` carries.
fn metadata_bytes(entry: &ManifestEntry) -> usize {
    let files = entry
        .files
        .iter()
        .map(|file| file.path.len().saturating_add(file.digest.len()))
        .fold(0_usize, usize::saturating_add);
    [
        entry.id.len(),
        entry.name.len(),
        entry.revision.len(),
        files,
    ]
    .into_iter()
    .fold(0, usize::saturating_add)
}

impl NodeChannel {
    fn mirroring(&self, desired: Manifest) -> Mirroring {
        Mirroring {
            root: self.root.clone(),
            managers: Arc::clone(&self.managers),
            tenure: self.tenure.clone(),
            desired,
        }
    }

    async fn serve(
        &mut self,
        reader: &mut (impl AsyncRead + Unpin),
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), SyncError> {
        let hello = LibraryFrame::Hello {
            v: LIBRARY_SYNC_VERSION,
        };
        write_frame(writer, &hello).await?;
        while let Some(frame) = read_frame(reader).await? {
            self.receive(frame, writer).await?;
        }
        Ok(())
    }

    async fn receive(
        &mut self,
        frame: LibraryFrame,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), SyncError> {
        match frame {
            LibraryFrame::Manifest {
                seq,
                hub,
                entries,
                last,
            } => self.page(seq, hub, entries, last, writer).await,
            LibraryFrame::File {
                seq,
                entry,
                path,
                offset,
                data,
            } => self.file(seq, entry, path, offset, &data),
            LibraryFrame::Sent { seq } => self.sent(seq, writer).await,
            _ => Err(SyncError::Protocol(OUT_OF_TURN)),
        }
    }

    /// Gathers a manifest's pages, and once the last came takes it up. A
    /// manifest over [`MAX_ENTRIES`] entries, [`MAX_MANIFEST_FILES`] files
    /// or [`MAX_MANIFEST_METADATA`] bytes of names closes the channel.
    async fn page(
        &mut self,
        seq: u64,
        hub: String,
        entries: Vec<ManifestEntry>,
        last: bool,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), SyncError> {
        if hub != self.hub {
            return Err(SyncError::Protocol(OTHER_HUB));
        }
        let mut pages = match self.pages.take() {
            Some(pages) if pages.seq == seq => pages,
            None if seq > self.latest => Pages {
                seq,
                entries: Vec::new(),
                files: 0,
                metadata: 0,
            },
            _ => return Err(SyncError::Protocol(OUT_OF_TURN)),
        };
        for entry in &entries {
            pages.files = pages.files.saturating_add(entry.files.len());
            pages.metadata = pages.metadata.saturating_add(metadata_bytes(entry));
        }
        pages.entries.extend(entries);
        if pages.entries.len() > MAX_ENTRIES
            || pages.files > MAX_MANIFEST_FILES
            || pages.metadata > MAX_MANIFEST_METADATA
        {
            return Err(SyncError::Protocol(MANIFEST_TOO_LONG));
        }
        if !last {
            self.pages = Some(pages);
            return Ok(());
        }
        self.latest = seq;
        self.fetching = None;
        self.manifest(seq, Manifest::new(hub, pages.entries), writer)
            .await
    }

    /// Asks for the files of manifest `seq` the node holds no copy of, or
    /// applies it when it holds them all.
    async fn manifest(
        &mut self,
        seq: u64,
        manifest: Manifest,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), SyncError> {
        let files = || manifest.entries.iter().flat_map(|entry| &entry.files);
        let total = files().try_fold(0_u64, |total, file| total.checked_add(file.size));
        if total.is_none_or(|total| total > MAX_ASSIGNED_BYTES) {
            return self.failed(seq, TooLarge.to_string(), writer).await;
        }
        let digests: HashSet<&str> = files().map(|file| file.digest.as_str()).collect();
        self.fetched
            .retain(|digest, _| digests.contains(digest.as_str()));
        let mirroring = self.mirroring(manifest.clone());
        let wanted = match blocking(move || mirroring.wanted()).await? {
            Ok(wanted) => wanted,
            Err(error) => return self.failed(seq, error, writer).await,
        };
        let wanted: Vec<(String, ManifestFile)> = wanted
            .into_iter()
            .filter(|(_, file)| !self.fetched.contains_key(&file.digest))
            .collect();
        if wanted.is_empty() {
            return self.apply(seq, manifest, writer).await;
        }
        let files = wanted
            .iter()
            .map(|(entry, file)| {
                let incoming = Incoming {
                    size: file.size,
                    digest: file.digest.clone(),
                    bytes: Vec::new(),
                };
                ((entry.clone(), file.path.clone()), incoming)
            })
            .collect();
        let asked = wanted
            .into_iter()
            .map(|(entry, file)| Wanted {
                entry,
                path: file.path,
            })
            .collect();
        let pages = paged(asked, |wanted| {
            wanted.entry.len() + wanted.path.len() + WANTED_BYTES
        });
        self.fetching = Some(Fetching {
            seq,
            manifest,
            files,
            pages_left: pages.len(),
        });
        for files in pages {
            write_frame(writer, &LibraryFrame::Want { seq, files }).await?;
        }
        Ok(())
    }

    fn fetching(&mut self, seq: u64) -> Result<&mut Fetching, SyncError> {
        self.fetching
            .as_mut()
            .filter(|fetching| fetching.seq == seq)
            .ok_or(SyncError::Protocol(OUT_OF_TURN))
    }

    /// Takes `data` at `offset` of a file asked for.
    fn file(
        &mut self,
        seq: u64,
        entry: String,
        path: String,
        offset: u64,
        data: &str,
    ) -> Result<(), SyncError> {
        let incoming = self
            .fetching(seq)?
            .files
            .get_mut(&(entry, path))
            .ok_or(SyncError::Protocol(NOT_WANTED))?;
        let data = STANDARD
            .decode(data)
            .map_err(|_| SyncError::Protocol(NOT_BASE64))?;
        let held = incoming.bytes.len() as u64;
        if offset != held || held + data.len() as u64 > incoming.size {
            return Err(SyncError::Protocol(FILE_OVERRUN));
        }
        incoming.bytes.extend_from_slice(&data);
        Ok(())
    }

    /// Takes the end of one want page, and once every page ended applies
    /// the manifest with the files that came whole.
    async fn sent(
        &mut self,
        seq: u64,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), SyncError> {
        let fetching = self.fetching(seq)?;
        fetching.pages_left = fetching.pages_left.saturating_sub(1);
        if fetching.pages_left > 0 {
            return Ok(());
        }
        let Some(fetching) = self.fetching.take() else {
            return Err(SyncError::Protocol(OUT_OF_TURN));
        };
        for incoming in fetching.files.into_values() {
            if incoming.bytes.len() as u64 == incoming.size
                && file_digest(&incoming.bytes) == incoming.digest
            {
                self.fetched.insert(incoming.digest, incoming.bytes);
            }
        }
        self.apply(seq, fetching.manifest, writer).await
    }

    async fn apply(
        &mut self,
        seq: u64,
        manifest: Manifest,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), SyncError> {
        let (mirroring, fetched) = (self.mirroring(manifest), mem::take(&mut self.fetched));
        let (applied, fetched) = blocking(move || {
            let applied = mirroring.apply(&fetched);
            (applied, fetched)
        })
        .await?;
        match applied {
            Ok(()) => write_frame(writer, &LibraryFrame::Applied { seq }).await,
            Err(error) => {
                self.fetched = fetched;
                self.failed(seq, error, writer).await
            }
        }
    }

    async fn failed(
        &mut self,
        seq: u64,
        error: String,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), SyncError> {
        tracing::warn!(hub = %self.hub, seq, %error, "could not take the library entries the hub gave this node");
        write_frame(writer, &LibraryFrame::Failed { seq, error }).await
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashMap};
    use std::sync::Arc;

    use caudra_link::HubTrust;
    use caudra_link::identity::random_id;
    use caudra_storage::hub_managed::hub_managed_dir;
    use caudra_storage::id::LibraryEntryId;
    use futures_lite::future;
    use test_case::test_case;

    use super::{
        HolderStatus, HubLibrarySync, LIBRARY_SYNC_VERSION, LibraryEntry, LibraryFrame,
        MAX_LIBRARY_FRAME, MAX_MANIFEST_METADATA, ManifestEntry, ManifestFile, NOT_MANAGING,
        NodeChannel, SyncError, TooLarge, read_frame, write_frame,
    };
    use crate::manage::library::mirror::MirrorError;
    use crate::manage::library::store::{Kind, LibraryError, MAX_COMMAND_BYTES};
    use crate::test_server::private_dir;

    const HUB: &str = "hub";
    const OTHER_HUB_ID: &str = "other";
    const ENTRY: &str = "entry";
    const NAME: &str = "review";
    const REVISION: &str = "first";
    const LATER_REVISION: &str = "second";
    const PATH: &str = "SKILL.md";
    const NODE: &str = "node";
    const REASON: &str = "the disk is full";
    const FIRST_SEQ: u64 = 1;
    const COMMAND_PATH: &str = "review.md";
    const DIGEST_DIGITS: usize = 64;
    /// A path long enough that a few pages of them pass the metadata budget,
    /// each page still one frame.
    const LONG_PATH_BYTES: usize = MAX_LIBRARY_FRAME / 2;

    fn framed(frames: &[LibraryFrame]) -> Vec<u8> {
        let mut bytes = Vec::new();
        for frame in frames {
            future::block_on(write_frame(&mut bytes, frame)).unwrap();
        }
        bytes
    }

    fn frames_in(mut bytes: &[u8]) -> Vec<LibraryFrame> {
        let mut frames = Vec::new();
        while let Some(frame) = future::block_on(read_frame(&mut bytes)).unwrap() {
            frames.push(frame);
        }
        frames
    }

    fn manifest(seq: u64, hub: &str) -> LibraryFrame {
        LibraryFrame::Manifest {
            seq,
            hub: hub.to_owned(),
            entries: Vec::new(),
            last: true,
        }
    }

    /// A page of manifest [`FIRST_SEQ`] of [`HUB`] that holds `entries`.
    fn page(entries: Vec<ManifestEntry>, last: bool) -> LibraryFrame {
        LibraryFrame::Manifest {
            seq: FIRST_SEQ,
            hub: HUB.to_owned(),
            entries,
            last,
        }
    }

    fn digest() -> String {
        "0".repeat(DIGEST_DIGITS)
    }

    fn manifest_file(path: &str, size: u64) -> ManifestFile {
        ManifestFile {
            path: path.to_owned(),
            size,
            digest: digest(),
            executable: false,
        }
    }

    /// An entry of `kind`, with an id the hub would mint, holding `files`.
    fn listed(id: &str, kind: Kind, files: Vec<ManifestFile>) -> ManifestEntry {
        ManifestEntry {
            id: id.to_owned(),
            kind,
            name: NAME.to_owned(),
            revision: digest(),
            files,
        }
    }

    /// What a node no hub manages says to a hub that said `said`, and how
    /// its end of the channel ended.
    async fn served(said: &[u8]) -> (Result<(), SyncError>, Vec<LibraryFrame>) {
        let state = private_dir();
        let mut node = NodeChannel {
            hub: HUB.to_owned(),
            tenure: random_id().unwrap(),
            root: hub_managed_dir(state.path()),
            managers: Arc::new(HubTrust::open(state.path()).unwrap()),
            latest: 0,
            pages: None,
            fetching: None,
            fetched: HashMap::new(),
        };
        let mut written = Vec::new();
        let ended = node.serve(&mut &said[..], &mut written).await;
        (ended, frames_in(&written))
    }

    #[test_case(LibraryFrame::Sent { seq: FIRST_SEQ } ; "sent_before_any_want")]
    #[test_case(LibraryFrame::Want { seq: FIRST_SEQ, files: Vec::new() } ; "a_frame_only_a_node_sends")]
    #[test_case(LibraryFrame::File { seq: FIRST_SEQ, entry: ENTRY.to_owned(), path: PATH.to_owned(), offset: 0, data: String::new() } ; "a_file_never_wanted")]
    #[test_case(manifest(0, HUB) ; "a_manifest_older_than_the_last")]
    #[test_case(manifest(FIRST_SEQ, OTHER_HUB_ID) ; "a_manifest_of_another_hub")]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_hub_frame_out_of_turn_ends_the_nodes_channel(said: LibraryFrame) {
        let (ended, written) = served(&framed(&[said])).await;

        assert!(matches!(ended, Err(SyncError::Protocol(_))), "{ended:?}");
        assert_eq!(
            written,
            [LibraryFrame::Hello {
                v: LIBRARY_SYNC_VERSION
            }]
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_hub_frame_too_large_ends_the_nodes_channel() {
        let too_large = MAX_LIBRARY_FRAME + 1;
        let said = u32::try_from(too_large).unwrap().to_be_bytes();

        let (ended, _) = served(&said).await;

        assert!(matches!(ended, Err(SyncError::Length(length)) if length == too_large));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_node_refuses_the_manifest_of_a_hub_that_does_not_manage_it() {
        let (ended, written) = served(&framed(&[manifest(FIRST_SEQ, HUB)])).await;

        assert!(ended.is_ok(), "{ended:?}");
        assert_eq!(
            written,
            [
                LibraryFrame::Hello {
                    v: LIBRARY_SYNC_VERSION
                },
                LibraryFrame::Failed {
                    seq: FIRST_SEQ,
                    error: NOT_MANAGING.to_owned()
                },
            ]
        );
    }

    /// What a node says of a manifest it can take none of: a refusal that
    /// names why, before it asks whether the hub manages it.
    async fn refusal_of(entries: Vec<ManifestEntry>) -> String {
        let (ended, written) = served(&framed(&[page(entries, true)])).await;

        assert!(ended.is_ok(), "{ended:?}");
        match written.as_slice() {
            [
                LibraryFrame::Hello { .. },
                LibraryFrame::Failed { seq, error },
            ] => {
                assert_eq!(*seq, FIRST_SEQ);
                assert_ne!(error, NOT_MANAGING);
                error.clone()
            }
            written => panic!("{written:?}"),
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn sizes_that_overflow_are_refused() {
        let id = LibraryEntryId::generate().to_string();
        let files = vec![
            manifest_file(PATH, u64::MAX),
            manifest_file(COMMAND_PATH, u64::MAX),
        ];

        let refusal = refusal_of(vec![listed(&id, Kind::Skill, files)]).await;

        assert_eq!(refusal, TooLarge.to_string());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_file_over_its_kinds_limit_is_refused_before_it_is_wanted() {
        let id = LibraryEntryId::generate().to_string();
        let files = vec![manifest_file(COMMAND_PATH, MAX_COMMAND_BYTES + 1)];

        let refusal = refusal_of(vec![listed(&id, Kind::Command, files)]).await;

        let expected = MirrorError::Invalid {
            id,
            source: LibraryError::TooLarge(Kind::Command),
        };
        assert_eq!(refusal, expected.to_string());
    }

    #[test_case("../x" ; "parent")]
    #[test_case("/abs" ; "absolute")]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_path_outside_its_skill_is_refused(path: &str) {
        let id = LibraryEntryId::generate().to_string();
        let files = vec![manifest_file(PATH, 1), manifest_file(path, 1)];

        let refusal = refusal_of(vec![listed(&id, Kind::Skill, files)]).await;

        let expected = MirrorError::Invalid {
            id,
            source: LibraryError::InvalidPath,
        };
        assert_eq!(refusal, expected.to_string());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_manifest_past_its_metadata_budget_ends_the_nodes_channel() {
        let pages = MAX_MANIFEST_METADATA / LONG_PATH_BYTES + 1;
        let frames: Vec<LibraryFrame> = (0..pages)
            .map(|index| {
                let id = LibraryEntryId::generate().to_string();
                let files = vec![manifest_file(&"a".repeat(LONG_PATH_BYTES), 1)];
                page(vec![listed(&id, Kind::Skill, files)], index + 1 == pages)
            })
            .collect();

        let (ended, written) = served(&framed(&frames)).await;

        assert!(matches!(ended, Err(SyncError::Protocol(_))), "{ended:?}");
        assert_eq!(written.len(), 1, "{written:?}");
    }

    #[test]
    fn a_frame_too_large_is_never_written() {
        let frame = LibraryFrame::Failed {
            seq: FIRST_SEQ,
            error: "x".repeat(MAX_LIBRARY_FRAME),
        };
        let mut written = Vec::new();

        let refused = future::block_on(write_frame(&mut written, &frame));

        assert!(matches!(refused, Err(SyncError::Length(_))));
        assert!(written.is_empty());
    }

    fn entry(revision: &str) -> LibraryEntry {
        LibraryEntry {
            id: ENTRY.to_owned(),
            kind: Kind::Skill,
            name: NAME.to_owned(),
            description: None,
            revision: revision.to_owned(),
            #[cfg(not(unix))]
            executables: Default::default(),
        }
    }

    #[derive(Debug, Clone, Copy)]
    enum Told {
        Nothing,
        Applied,
        Failed,
    }

    #[test_case(Told::Applied, true, true, REVISION, HolderStatus::Current ; "current_once_it_applied_the_revision")]
    #[test_case(Told::Applied, false, true, REVISION, HolderStatus::Current ; "current_while_offline")]
    #[test_case(Told::Applied, true, true, LATER_REVISION, HolderStatus::Pending ; "pending_until_it_applied_an_edit")]
    #[test_case(Told::Applied, false, true, LATER_REVISION, HolderStatus::Offline ; "offline_with_an_edit_it_never_heard")]
    #[test_case(Told::Applied, true, false, REVISION, HolderStatus::Pending ; "pending_once_managed_in_another_tenure")]
    #[test_case(Told::Failed, true, true, REVISION, HolderStatus::Failed ; "failed_while_it_could_not_apply")]
    #[test_case(Told::Failed, true, true, LATER_REVISION, HolderStatus::Pending ; "pending_once_edited_after_a_failure")]
    #[test_case(Told::Nothing, true, true, REVISION, HolderStatus::Pending ; "pending_before_any_report")]
    #[test_case(Told::Nothing, false, true, REVISION, HolderStatus::Offline ; "offline_before_any_report")]
    fn a_holders_status_follows_its_last_report(
        told: Told,
        open: bool,
        same_tenure: bool,
        listed: &str,
        expected: HolderStatus,
    ) {
        let sync = HubLibrarySync::new();
        let tenure = random_id().unwrap();
        let entries = BTreeMap::from([(ENTRY.to_owned(), REVISION.to_owned())]);
        match told {
            Told::Nothing => {}
            Told::Applied => sync.report(NODE, &tenure, entries, Ok(())),
            Told::Failed => sync.report(NODE, &tenure, entries, Err(REASON.to_owned())),
        }
        if open {
            sync.syncing().insert(NODE.to_owned());
        }
        let listed_in = match same_tenure {
            true => tenure,
            false => random_id().unwrap(),
        };

        let (status, reason) = sync
            .reports_now()
            .of(NODE, Some(&listed_in), &entry(listed));

        assert_eq!(status, expected);
        assert_eq!(
            reason.as_deref(),
            (expected == HolderStatus::Failed).then_some(REASON)
        );
    }
}
