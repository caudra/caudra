//! Global memory collections kept in step between a hub and its nodes.
//!
//! The hub holds each collection it shares and numbers every change to it,
//! Forgets included, with the collection's own version sequence. Sharing a
//! collection with a node is the hub's decision alone: the node mirrors
//! every collection the hub shares with it into its own
//! `<state>/global/<collection>/memories/`, takes the hub's row of it, and
//! queues the changes made there, with the version each was based on, in an
//! outbox in its state directory. Once the hub stops sharing a collection
//! with a node, the node's mirror of it goes. Notes are matched by name. The
//! files stay the truth on both sides, and each side keeps its own journal
//! and summary tree; a write the sync makes is journaled as
//! [`EntryOrigin::Synced`](caudra_storage::memory_journal::EntryOrigin::Synced).
//! A node never changes the row of a collection the hub shares; it may ask
//! the hub to create a new one, which the hub shares with that node alone.
//!
//! Every write the sync makes to a note file is one memory group: its intent
//! is committed first, and the file, the journal and the sync's own rows
//! change in one transaction that checks, at the moment of the write, that
//! the file still holds what the sync expects and that the hub or the
//! membership still allows it. A write cut short is put back before the
//! folder is read again; a write whose file or authority moved changes
//! nothing and waits for the next round.
//!
//! On every link the hub welcomes the node with the row of each collection
//! it shares with it, and the node asks for the collections it created
//! since, then collects its changes and sends the version and the latest
//! applied Forget of each note it knows. The hub answers with every Forget
//! the node has not applied, then tombstones, then notes, and the node sends
//! its outbox last, one change of a note at a time. A Forget erases every
//! version of a note up to its own; a later version is a new note that no
//! earlier Forget touches. A file missing from a mirror, or a mirror folder
//! that is not there at all, deletes nothing: only a delete made on purpose
//! travels, as a tombstone.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::mem;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use caudra_storage::StateDir;
use caudra_storage::anchored::AnchoredDir;
use caudra_storage::fault::{self, Fault};
use caudra_storage::id::SpaceId;
use caudra_storage::memory_collections::{
    Collection, CollectionDraft, CollectionKind, CollectionMeta, CollectionStoreError,
    CreateRefusal, CreatedBy, GLOBAL_DIR, on_change,
};
use caudra_storage::memory_groups::{BodyChange, Holds};
use caudra_storage::memory_journal::{
    Forgot, MAX_ENTRY_BODY_BYTES, MemoryJournal, MemoryJournalError, body_hash,
};
use caudra_storage::memory_sync::{
    Answer, AppliedOp, Collected, Erasure, Membership, Mirrored, NoteMeta, Outgoing, Queued,
    Settle, Sibling, SyncLedger, SyncedNote,
};
use caudra_storage::project_identity::Target;
use caudra_storage::project_registry::ProjectRegistryError;
use caudra_storage::spaces::{GENERAL, ItemKind, SpaceError, SpaceTree};
use event_listener::{Event, EventListener};
use futures_lite::io::{self, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::{debug, warn};

use super::store::{
    MemoryError, MemoryStore, NoteFile, Source, collection_dir, journal_body, note_name,
};

/// What a `memory` channel's frames speak. Either side closes a channel
/// whose hello or welcome names another.
pub const MEMORY_SYNC_VERSION: u64 = 2;
/// A note of the journal's largest size, every byte escaped.
pub const MAX_MEMORY_FRAME: usize = 8 * 1024 * 1024;
/// How many notes one manifest frame names at most.
pub const MANIFEST_PAGE: usize = 1024;
/// About how many bytes of names one manifest frame carries at most, as
/// the frame encodes them.
const MANIFEST_PAGE_BYTES: usize = 1024 * 1024;
/// What one manifest entry costs beyond its name, its two versions written
/// out in full.
const MANIFEST_ENTRY_BYTES: usize = 64;
/// How many bytes of text a node queues for one collection before it waits
/// for the hub to take some.
const MAX_OUTBOX_BYTES: u64 = 64 * 1024 * 1024;
/// How much of a note's file name and of a node's label a conflict
/// sibling's name keeps.
const MAX_SIBLING_STEM: usize = 96;
const MAX_SIBLING_LABEL: usize = 32;
/// How many names a conflict sibling tries before the change waits.
const MAX_SIBLING_ATTEMPTS: usize = 64;
const LENGTH_BYTES: usize = 4;
const CONFLICT_MARK: &str = ".conflict-";
const MARKDOWN_SUFFIX: &str = ".md";
const FOLDER_SEPARATOR: char = '/';
const CONFLICT_TIME: &str = "%Y%m%dt%H%M%Sz";
const LABEL_FALLBACK: &str = "node";
const CLOSED_INSIDE: &str = "the memory channel closed inside a frame";

/// Moves each time this process changes a global collection's notes.
static CHANGED: Event = Event::new();

/// Resolves once this process next changes a global collection's notes.
pub fn changed() -> EventListener {
    CHANGED.listen()
}

/// Wakes every channel of this process to sync now, as a change to the
/// notes, the members, or a shared collection's row does.
pub fn tell_changed() {
    CHANGED.notify(usize::MAX);
}

/// The journal name `name` is, when this machine reads it as exactly that
/// name. A name another node sent that reads as a different one, such as a
/// name holding a `\`, which Windows reads as a folder separator, names no
/// note here.
fn exact_note_name(name: &str) -> Option<String> {
    note_name(name).ok().filter(|read| read == name)
}

#[derive(Debug, Error)]
pub enum SyncError {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("memory frame is not valid: {0}")]
    Json(#[from] serde_json::Error),
    #[error("memory frame of {0} bytes is empty or too large")]
    Length(usize),
    #[error("{0}")]
    Protocol(&'static str),
    #[error(transparent)]
    Memory(#[from] MemoryError),
    #[error(transparent)]
    Journal(#[from] MemoryJournalError),
    #[error(transparent)]
    Collections(Box<CollectionStoreError>),
    #[error("this machine accepted {0} from a hub, so it cannot also share it with nodes")]
    Accepted(String),
    #[error("no free name for a conflict sibling of {0}")]
    NoSibling(String),
}

impl From<CollectionStoreError> for SyncError {
    fn from(error: CollectionStoreError) -> Self {
        Self::Collections(Box::new(error))
    }
}

/// Why the hub refused a change. A node keeps a refused change to try
/// again when the refusal is `unavailable`, and a refused Forget unless the
/// refusal is `invalid`; it drops the rest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    /// The hub does not share the collection with the node.
    NotMember,
    /// The change was made over a version a Forget erased.
    Forgotten,
    /// The collection's folder on the hub is missing, reached through a
    /// symbolic link, or its note is changing there right now.
    Unavailable,
    /// The note's name or size is not one the hub takes, or the change's id
    /// names another change or one the hub let go of.
    Invalid,
    #[serde(other)]
    Unknown,
}

impl Refusal {
    /// Whether a change refused so is kept to send again later: a Forget
    /// always is, unless it can never be taken. For a collection this node
    /// has `left`, that is once the hub no longer knows it was a member.
    pub fn kept(self, forget: bool, left: bool) -> bool {
        match self {
            Self::Unavailable => true,
            Self::Invalid => false,
            Self::NotMember => forget && !left,
            _ => forget,
        }
    }
}

/// Why the hub kept a collection it was asked to delete.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kept {
    /// The collection every project falls back to.
    Fallback,
    /// It holds notes, and the delete was not asked to take them too.
    HoldsNotes,
    /// This machine mirrors it from a hub of its own.
    Mirrored,
}

/// What a node knows of one note: the hub version it holds, and the latest
/// hub Forget of the name it applied.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Held {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub erased: Option<u64>,
}

/// A shared collection's row as the hub tells the nodes it shares it with,
/// and as a node asks the hub to create one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedMeta {
    pub epoch: u64,
    pub name: String,
    pub description: String,
    pub belongs: String,
    pub excludes: String,
    pub sensitive: bool,
    pub everywhere: bool,
    pub targets: Vec<Target>,
    pub created_by: CreatedBy,
    /// The node the collection came from; `None` for the hub.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_node: Option<String>,
    pub created_ms: i64,
    pub updated_ms: i64,
    pub revision: u64,
    /// The space the collection belongs to; `None` for General.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space: Option<SpaceId>,
}

impl SharedMeta {
    /// `row`, collection `collection`'s, as it travels from a machine with
    /// `spaces`. Both must be of one moment, because a collection that the
    /// spaces do not list counts as one of General.
    pub fn of(collection: &Collection, row: CollectionMeta, spaces: &SpaceTree) -> Self {
        let space = spaces.home(ItemKind::Memory, collection.as_str());
        Self {
            name: collection.to_string(),
            epoch: 0,
            description: row.description,
            belongs: row.belongs,
            excludes: row.excludes,
            sensitive: row.sensitive,
            everywhere: row.everywhere,
            targets: row.targets,
            created_by: row.created_by,
            origin_node: row.origin_node,
            created_ms: row.created_ms,
            updated_ms: row.updated_ms,
            revision: row.revision,
            space: (space != GENERAL).then_some(space),
        }
    }

    fn draft(&self) -> CollectionDraft {
        CollectionDraft {
            description: self.description.clone(),
            belongs: self.belongs.clone(),
            excludes: self.excludes.clone(),
            sensitive: self.sensitive,
            everywhere: self.everywhere,
            targets: self.targets.clone(),
        }
    }

    /// The row a node keeps of the collection, `None` for a name no
    /// collection can have.
    fn row(&self) -> Option<(Collection, CollectionMeta)> {
        let collection = Collection::new(&self.name).ok()?;
        let row = CollectionMeta {
            scope: collection.scope(),
            kind: CollectionKind::Shared,
            description: self.description.clone(),
            belongs: self.belongs.clone(),
            excludes: self.excludes.clone(),
            sensitive: self.sensitive,
            everywhere: self.everywhere,
            targets: self.targets.clone(),
            created_by: self.created_by,
            origin_node: self.origin_node.clone(),
            created_ms: self.created_ms,
            updated_ms: self.updated_ms,
            operator_edited_ms: None,
            revision: self.revision,
            used_here: true,
        };
        Some((collection, row))
    }
}

/// One frame of a `memory` channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SyncFrame {
    /// Node: the version of the frames it speaks.
    Hello { v: u64 },
    /// Hub: the row of every collection it shares with the node. A
    /// collection the node mirrored from the hub that it leaves out is no
    /// longer shared.
    Welcome {
        v: u64,
        collections: Vec<SharedMeta>,
    },
    /// Hub: a collection's row changed, or the hub shares it with the node
    /// from now on.
    Meta { collection: SharedMeta },
    /// Hub: it no longer shares the collection with the node.
    Removed { collection: String },
    /// Node: create this collection, and share it with this node.
    Create { collection: SharedMeta },
    /// Hub: it created the collection a node asked for, and shares it with
    /// that node alone; its row follows.
    Created { collection: String, epoch: u64 },
    /// Hub: it did not create the collection a node asked for.
    NotCreated {
        collection: String,
        reason: CreateRefusal,
    },
    /// Node: one page of what it knows of each note of a collection, with
    /// the notes whose file went, which the hub sends again. The last page
    /// is `done`.
    Manifest {
        collection: String,
        held: BTreeMap<String, Held>,
        missing: BTreeSet<String>,
        done: bool,
    },
    /// Hub: every version of the note up to `version` is forgotten.
    Forgotten {
        collection: String,
        name: String,
        version: u64,
    },
    /// Hub: a note as it stands, a tombstone when `body` is `None`.
    /// `erased` is the note's latest Forget, which a node applies first.
    Note {
        collection: String,
        name: String,
        version: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        erased: Option<u64>,
        body: Option<String>,
    },
    /// Hub: every note the manifest of `collection` lacked was sent.
    Synced { collection: String },
    /// Node: an edit made over version `base`, or a delete when `body` is
    /// `None`. `low` is its oldest change still waiting for an answer.
    Change {
        epoch: u64,
        id: u64,
        low: u64,
        collection: String,
        name: String,
        base: Option<u64>,
        body: Option<String>,
    },
    /// Node: a note forgotten here, which it held at version `base`.
    Forget {
        epoch: u64,
        id: u64,
        low: u64,
        collection: String,
        name: String,
        base: Option<u64>,
    },
    /// Hub: it took change `id`, which gave its note `version`; `None` when
    /// the change made no version of its own note, as when it was kept as
    /// conflict sibling `sibling`.
    Applied {
        id: u64,
        version: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sibling: Option<Sibling>,
    },
    /// Hub: it refused change `id`.
    Refused { id: u64, code: Refusal },
}

/// Reads the next frame, `None` once the channel ends. A frame over
/// [`MAX_MEMORY_FRAME`] is read past and answered as [`SyncError::Length`],
/// so the next frame reads whole.
pub async fn read_frame(
    reader: &mut (impl AsyncRead + Unpin),
) -> Result<Option<SyncFrame>, SyncError> {
    let mut length = [0; LENGTH_BYTES];
    if reader.read(&mut length[..1]).await? == 0 {
        return Ok(None);
    }
    reader.read_exact(&mut length[1..]).await?;
    let length = u32::from_be_bytes(length) as usize;
    if length == 0 || length > MAX_MEMORY_FRAME {
        let skipped = io::copy(reader.take(length as u64), &mut io::sink()).await?;
        if skipped < length as u64 {
            return Err(SyncError::Protocol(CLOSED_INSIDE));
        }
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
/// written when it is over [`MAX_MEMORY_FRAME`].
pub async fn write_frame(
    writer: &mut (impl AsyncWrite + Unpin),
    frame: &SyncFrame,
) -> Result<(), SyncError> {
    let body = serde_json::to_vec(frame)?;
    let length = u32::try_from(body.len())
        .ok()
        .filter(|length| *length as usize <= MAX_MEMORY_FRAME)
        .ok_or(SyncError::Length(body.len()))?;
    let mut framed = Vec::with_capacity(LENGTH_BYTES + body.len());
    framed.extend_from_slice(&length.to_be_bytes());
    framed.extend_from_slice(&body);
    writer.write_all(&framed).await?;
    writer.flush().await?;
    Ok(())
}

/// `collection`'s store, when the sync may touch it: a folder in the state
/// directory, reached through no symbolic link, that is there.
fn synced_store(
    state: &StateDir,
    collection: &Collection,
) -> Result<Option<Arc<MemoryStore>>, MemoryError> {
    let store = MemoryStore::global(state, collection)?;
    let usable = matches!(store.source(), Source::Anchored(_)) && store.available();
    if !usable {
        debug!(%collection, "a memory collection whose folder is missing or reached through a link does not sync now");
    }
    Ok(usable.then_some(store))
}

/// Deletes `collection`'s folder, unless the global directory is reached
/// through a symbolic link, which the sync never follows.
pub(crate) fn remove_folder(state: &StateDir, collection: &Collection) -> io::Result<()> {
    remove_folder_at(state.persistent_path(), collection)
}

/// [`remove_folder`] below the persistent state directory `persistent`.
pub(crate) fn remove_folder_at(persistent: &Path, collection: &Collection) -> io::Result<()> {
    let global = persistent.join(GLOBAL_DIR);
    if fs::symlink_metadata(&global).is_ok_and(|meta| meta.file_type().is_symlink()) {
        warn!(%collection, "a memory collection's folder reached through a link stays");
        return Ok(());
    }
    match fs::remove_dir_all(global.join(collection.as_str())) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        removed => removed,
    }
}

/// Creates `collection` on this machine as `draft` describes it, with its
/// folder, so notes can be written to it at once, and asks the first hub
/// this machine syncs memory with to create it too and share it with this
/// machine. The ask waits while no hub links, and the collection's notes
/// sync once the hub created it.
pub fn request_create(
    state: &StateDir,
    collection: &Collection,
    draft: &CollectionDraft,
    created_by: CreatedBy,
    space: SpaceId,
) -> Result<CollectionMeta, SyncError> {
    let created = MemoryJournal::open(state)?
        .collections()
        .request(collection, draft, created_by, space)?;
    fs::create_dir_all(collection_dir(state, collection))?;
    tell_changed();
    Ok(created)
}

/// Creates `collection` in `space` as `draft` describes it, for a learner or
/// dreamer: through [`request_create`] on a node, which mirrors collections
/// from a hub that must create it too, and directly, with its folder, on a
/// hub or a machine that syncs with none.
pub fn create_collection(
    state: &StateDir,
    collection: &Collection,
    draft: &CollectionDraft,
    created_by: CreatedBy,
    space: SpaceId,
) -> Result<CollectionMeta, SyncError> {
    let journal = MemoryJournal::open(state)?;
    if journal.mirrors_any()? {
        drop(journal);
        return request_create(state, collection, draft, created_by, space);
    }
    let created = journal
        .collections()
        .create(collection, draft, created_by, space)?;
    fs::create_dir_all(collection_dir(state, collection))?;
    Ok(created)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `done`, the sync of note `name` alone, with an error that touches that
/// note only, such as a file the sync cannot read or write, logged and
/// passed over, so one note never holds up the rest.
fn one_note(name: &str, done: Result<bool, SyncError>) -> Result<bool, SyncError> {
    match done {
        Err(SyncError::Memory(
            error @ (MemoryError::Io(_)
            | MemoryError::InvalidName { .. }
            | MemoryError::TooLarge { .. }),
        )) => {
            warn!(note = %name, %error, "a memory note did not sync and waits for the next round");
            Ok(false)
        }
        done => done,
    }
}

/// The hash both sides compare a note's text by: that of the text as the
/// journal keeps it.
pub fn text_hash(text: &str) -> [u8; 32] {
    body_hash(journal_body(text))
}

/// What a replay of a change must match to get the recorded answer.
fn digest(
    collection: &Collection,
    name: &str,
    base: Option<u64>,
    body: Option<&str>,
    forget: bool,
) -> [u8; 32] {
    let key = serde_json::json!([collection.as_str(), name, base, body, forget]);
    body_hash(&key.to_string())
}

fn refused(id: u64, code: Refusal) -> Vec<SyncFrame> {
    vec![SyncFrame::Refused { id, code }]
}

fn answered(id: u64, answer: Answer) -> Vec<SyncFrame> {
    vec![SyncFrame::Applied {
        id,
        version: answer.version,
        sibling: answer.sibling,
    }]
}

/// The longest prefix of `text` within `bytes`, cut at a character.
fn clipped(text: &str, bytes: usize) -> &str {
    let mut end = bytes.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// The stem every conflict sibling of `name` made by node `label` at `time`
/// starts with: `<folder>/<stem>.conflict-<node>-<time>`. Only the file name
/// is clipped, so the sibling stays in the note's folder and its name never
/// starts with a dot.
fn sibling_stem(name: &str, label: &str, time: &str) -> String {
    let stem = name.strip_suffix(MARKDOWN_SUFFIX).unwrap_or(name);
    let (folder, file) = match stem.rsplit_once(FOLDER_SEPARATOR) {
        Some((folder, file)) => (Some(folder), file),
        None => (None, stem),
    };
    let node: String = label
        .chars()
        .map(|char| match char.is_ascii_alphanumeric() {
            true => char.to_ascii_lowercase(),
            false => '-',
        })
        .collect();
    let node = match clipped(&node, MAX_SIBLING_LABEL).trim_matches('-') {
        "" => LABEL_FALLBACK,
        node => node,
    };
    let file = clipped(file, MAX_SIBLING_STEM);
    let sibling = format!("{file}{CONFLICT_MARK}{node}-{time}");
    match folder {
        Some(folder) => format!("{folder}{FOLDER_SEPARATOR}{sibling}"),
        None => sibling,
    }
}

/// `<stem>.md`, `<stem>-2.md`, ... up to [`MAX_SIBLING_ATTEMPTS`] names.
fn sibling_names(stem: &str) -> impl Iterator<Item = String> + '_ {
    (1..=MAX_SIBLING_ATTEMPTS).map(move |count| match count {
        1 => format!("{stem}{MARKDOWN_SUFFIX}"),
        count => format!("{stem}-{count}{MARKDOWN_SUFFIX}"),
    })
}

/// One manifest page as a node fills it, and the bytes it carries.
#[derive(Default)]
struct ManifestPage {
    held: BTreeMap<String, Held>,
    missing: BTreeSet<String>,
    bytes: usize,
}

impl ManifestPage {
    fn frame(self, collection: &Collection, done: bool) -> SyncFrame {
        SyncFrame::Manifest {
            collection: collection.to_string(),
            held: self.held,
            missing: self.missing,
            done,
        }
    }
}

/// How many bytes `name` takes in a frame, escapes included.
fn encoded_len(name: &str) -> usize {
    serde_json::to_string(name).map_or(name.len(), |encoded| encoded.len())
}

/// A change a node sent, as the hub takes it.
pub struct NodeChange {
    pub epoch: u64,
    pub id: u64,
    pub low: u64,
    pub collection: Collection,
    pub name: String,
    pub base: Option<u64>,
    /// The new text; `None` for a delete, and for a Forget.
    pub body: Option<String>,
    pub forget: bool,
}

/// What a manifest is answered with: the collection's head, the epoch of
/// the node's membership the answer goes out under, and the frames planned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub head: u64,
    pub epoch: u64,
    pub planned: Vec<Planned>,
}

/// A frame the hub plans to send, its text read only as it goes out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Planned {
    Forgotten { name: String, version: u64 },
    Note(String),
}

/// `rows` in the order a node applies them: every Forget `forget` picks,
/// then the tombstones and notes `wanted` picks.
fn plan(
    mut rows: Vec<NoteMeta>,
    forget: impl Fn(&NoteMeta) -> Option<u64>,
    wanted: impl Fn(&NoteMeta) -> bool,
) -> Vec<Planned> {
    // Older hubs persisted mixed-case versions. Reconcile publishes the
    // renamed files as new notes, never restore or advertise the old keys.
    rows.retain(|row| exact_note_name(&row.name).is_some());
    let mut planned: Vec<Planned> = rows
        .iter()
        .filter_map(|row| {
            forget(row).map(|version| Planned::Forgotten {
                name: row.name.clone(),
                version,
            })
        })
        .collect();
    let (tombstones, notes): (Vec<NoteMeta>, Vec<NoteMeta>) = rows
        .into_iter()
        .filter(|row| !row.forgotten() && wanted(row))
        .partition(|row| !row.live());
    planned.extend(
        tombstones
            .into_iter()
            .chain(notes)
            .map(|row| Planned::Note(row.name)),
    );
    planned
}

/// The hub's side: the collections it shares, which it keeps in step with
/// its files. Every call reads and writes the disk and the database; one
/// runs at a time in this process.
pub struct HubSync {
    state: StateDir,
    journal: Mutex<MemoryJournal>,
    running: Mutex<()>,
}

impl HubSync {
    /// Opens the hub's side, which from now on wakes the channels of this
    /// process whenever a shared collection's row changes in it.
    pub fn open(state: StateDir) -> Result<Self, SyncError> {
        on_change(tell_changed);
        Ok(Self {
            journal: Mutex::new(MemoryJournal::open(&state)?),
            state,
            running: Mutex::default(),
        })
    }

    fn run(&self) -> MutexGuard<'_, ()> {
        lock(&self.running)
    }

    fn journal(&self) -> MutexGuard<'_, MemoryJournal> {
        lock(&self.journal)
    }

    /// The collections shared with `node`, each with its row. A membership
    /// of a collection whose row went shares nothing.
    pub fn shared_with(&self, node: &str) -> Result<BTreeMap<Collection, SharedMeta>, SyncError> {
        self.journal().read_snapshot(|journal| {
            let spaces = journal
                .spaces()
                .tree()
                .map_err(CollectionStoreError::from)?;
            fault::reached(Fault::SpacesRead)?;
            let mut shared = BTreeMap::new();
            for name in journal.sync_memberships(node)? {
                let Ok(collection) = Collection::new(&name) else {
                    continue;
                };
                if let Some(row) = journal.collections().get(&collection.scope())? {
                    let Some(epoch) = journal.member_epoch(&name, node)? else {
                        continue;
                    };
                    let meta = SharedMeta {
                        epoch,
                        ..SharedMeta::of(&collection, row, &spaces)
                    };
                    shared.insert(collection, meta);
                }
            }
            Ok(shared)
        })
    }

    /// The welcome for `node`: the row of each collection shared with it.
    pub fn welcome(&self, node: &str) -> Result<SyncFrame, SyncError> {
        Ok(SyncFrame::Welcome {
            v: MEMORY_SYNC_VERSION,
            collections: self.shared_with(node)?.into_values().collect(),
        })
    }

    /// Creates the collection node `node` asked for as `asked` describes
    /// it, with the node as its origin, and shares it with that node alone.
    /// Only a node this hub `manages` may name a space, and one deleted
    /// meanwhile means the space that took over what it held. Asking again
    /// for a collection it created and still shares answers as the first
    /// time did.
    pub fn create(
        &self,
        node: &str,
        manages: bool,
        asked: &SharedMeta,
    ) -> Result<Result<u64, CreateRefusal>, SyncError> {
        let Ok(collection) = Collection::new(&asked.name) else {
            return Ok(Err(CreateRefusal::Invalid));
        };
        let journal = self.journal();
        let space = match asked.space {
            None => Some(GENERAL),
            Some(space) if manages => journal
                .spaces()
                .resolve(space)
                .map_err(CollectionStoreError::from)?,
            Some(_) => None,
        };
        let Some(space) = space else {
            return Ok(Err(CreateRefusal::UnknownProject));
        };
        let created = journal.collections().create_for(
            &collection,
            asked.draft(),
            match asked.created_by {
                CreatedBy::Operator | CreatedBy::System => CreatedBy::Agent,
                creator => creator,
            },
            space,
            node,
        );
        match created {
            Ok(epoch) => Ok(Ok(epoch)),
            Err(CollectionStoreError::Project(ProjectRegistryError::NotFound(_))) => {
                Ok(Err(CreateRefusal::UnknownProject))
            }
            Err(CollectionStoreError::NameTaken(_)) => Ok(Err(CreateRefusal::NameTaken)),
            Err(CollectionStoreError::CapReached) => Ok(Err(CreateRefusal::CapReached)),
            Err(
                CollectionStoreError::TooLong { .. }
                | CollectionStoreError::TooManyTargets(_)
                | CollectionStoreError::EverywhereWithTargets
                | CollectionStoreError::LocalShared,
            ) => Ok(Err(CreateRefusal::Invalid)),
            Err(error) => Err(error.into()),
        }
    }

    /// Every collection this machine holds a folder of or shares, with the
    /// nodes it is shared with.
    pub fn collections(&self) -> Result<BTreeMap<Collection, BTreeSet<String>>, SyncError> {
        let mut collections: BTreeMap<Collection, BTreeSet<String>> = BTreeMap::new();
        match fs::read_dir(self.state.persistent_path().join(GLOBAL_DIR)) {
            Ok(entries) => {
                for entry in entries {
                    let entry = entry?;
                    if let Some(collection) = entry
                        .file_name()
                        .to_str()
                        .and_then(|name| Collection::new(name).ok())
                        .filter(|_| entry.file_type().is_ok_and(|kind| kind.is_dir()))
                    {
                        collections.entry(collection).or_default();
                    }
                }
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        for (collection, node) in self.journal().sync_shared()? {
            if let Ok(collection) = Collection::new(&collection) {
                collections.entry(collection).or_default().insert(node);
            }
        }
        Ok(collections)
    }

    /// Every note file of `collection` with its size, `None` while its
    /// folder is missing.
    pub fn notes(&self, collection: &Collection) -> Result<Option<Vec<(String, u64)>>, SyncError> {
        let Some(store) = synced_store(&self.state, collection)? else {
            return Ok(None);
        };
        Ok(store.listing()?.map(|listing| {
            listing
                .into_iter()
                .map(|stat| (stat.name, stat.size))
                .collect()
        }))
    }

    /// Note `name` of `collection` as its file holds it, after finishing
    /// any Forget cut short. `None` while it has no file the sync reads, or
    /// a change cut short is rewriting it.
    pub fn note(&self, collection: &Collection, name: &str) -> Result<Option<String>, SyncError> {
        let Some(store) = synced_store(&self.state, collection)? else {
            return Ok(None);
        };
        store.finish_forgets()?;
        Ok(match store.note_file(name)? {
            NoteFile::Text(text) => Some(text),
            NoteFile::Absent | NoteFile::Skipped => None,
        })
    }

    /// Shares `collection` with `node`, which mirrors it from then on.
    /// False when it was already. Refused for a collection this machine
    /// mirrors from a hub.
    pub fn share(&self, collection: &Collection, node: &str) -> Result<bool, SyncError> {
        let added = match self.journal().add_sync_member(collection.as_str(), node)? {
            Membership::OtherRole => return Err(SyncError::Accepted(collection.to_string())),
            membership => membership == Membership::Changed,
        };
        tell_changed();
        Ok(added)
    }

    /// Stops sharing `collection` with `node`, whose mirror of it goes.
    /// False when it was not shared.
    pub fn unshare(&self, collection: &Collection, node: &str) -> Result<bool, SyncError> {
        let removed = self
            .journal()
            .remove_sync_member(collection.as_str(), node)?;
        tell_changed();
        Ok(removed)
    }

    /// Deletes shared `collection` while its row is still at
    /// `expected_revision`. Ends its memberships before purging its folder,
    /// journal and sync history. A failed cleanup resumes at the same revision.
    pub fn delete(
        &self,
        collection: &Collection,
        expected_revision: u64,
        with_notes: bool,
    ) -> Result<Result<(), Kept>, SyncError> {
        self.delete_incarnation(collection, expected_revision, None, with_notes)
    }

    pub fn delete_incarnation(
        &self,
        collection: &Collection,
        expected_revision: u64,
        generation: Option<&str>,
        with_notes: bool,
    ) -> Result<Result<(), Kept>, SyncError> {
        if *collection == Collection::fallback() {
            return Ok(Err(Kept::Fallback));
        }
        let _running = self.run();
        match self.journal().collections().delete_incarnation(
            collection,
            expected_revision,
            generation,
            with_notes,
            || {
                if with_notes {
                    remove_folder(&self.state, collection)
                } else {
                    AnchoredDir::new(self.state.persistent_path().to_owned(), collection.subdir())
                        .remove_empty_tree()
                }
            },
        ) {
            Ok(()) => MemoryStore::evict(&self.state, collection),
            Err(CollectionStoreError::Mirrored(_)) => return Ok(Err(Kept::Mirrored)),
            Err(CollectionStoreError::HoldsNotes(_)) => return Ok(Err(Kept::HoldsNotes)),
            Err(error) => return Err(error.into()),
        }
        tell_changed();
        Ok(Ok(()))
    }

    /// Forgets `node`, as its revocation does: it is a member of nothing.
    pub fn drop_node(&self, node: &str) -> Result<(), SyncError> {
        self.journal().drop_sync_node(node)?;
        tell_changed();
        Ok(())
    }

    /// Takes the changes made to `collection`'s files on this machine into
    /// its versions: new and edited notes and deletes made on purpose,
    /// after finishing any Forget cut short. A note whose file the folder
    /// shows gone otherwise comes back; a file the sync cannot read is left
    /// alone. Nothing happens while the collection is shared with no node
    /// or its folder is missing.
    pub fn refresh(&self, collection: &Collection) -> Result<(), SyncError> {
        let _running = self.run();
        self.refresh_held(collection)
    }

    fn refresh_held(&self, collection: &Collection) -> Result<(), SyncError> {
        let Some(store) = synced_store(&self.state, collection)? else {
            return Ok(());
        };
        store.finish_forgets()?;
        if store
            .journal()
            .sync_members(collection.as_str())?
            .is_empty()
        {
            return Ok(());
        }
        store.reconcile()?;
        let Some(listing) = store.listing()? else {
            return Ok(());
        };
        let journal = store.journal();
        let pending = journal.pending(store.scope())?;
        let hashes = journal.current_hashes(store.scope())?;
        let deleted = journal.deleted_on_purpose(store.scope())?;
        let rows: HashMap<String, NoteMeta> = journal
            .synced_meta(collection.as_str(), 0)?
            .into_iter()
            .map(|row| (row.name.clone(), row))
            .collect();
        drop(journal);
        let present: HashSet<&str> = listing.iter().map(|stat| stat.name.as_str()).collect();
        let mut changed = false;
        for stat in &listing {
            let row = rows.get(&stat.name);
            let recorded = hashes.get(&stat.name);
            if pending.contains(&stat.name)
                || exact_note_name(&stat.name).is_none()
                || recorded.is_none()
                || recorded == row.and_then(|row| row.hash.as_ref())
            {
                continue;
            }
            changed |= one_note(
                &stat.name,
                self.record_file(&store, collection, &stat.name, row),
            )?;
        }
        for row in rows.values().filter(|row| {
            row.live()
                && exact_note_name(&row.name).is_some()
                && !present.contains(row.name.as_str())
                && !pending.contains(&row.name)
        }) {
            let done = match deleted.contains(&row.name) {
                true => self.record_tombstone(&store, collection, row),
                false => self.restore(&store, collection, row).map(|()| false),
            };
            changed |= one_note(&row.name, done)?;
        }
        if changed {
            tell_changed();
        }
        Ok(())
    }

    /// Records the text note `name`'s file holds as its next version, when
    /// it differs from what `row` holds. True when it did.
    fn record_file(
        &self,
        store: &MemoryStore,
        collection: &Collection,
        name: &str,
        row: Option<&NoteMeta>,
    ) -> Result<bool, SyncError> {
        let NoteFile::Text(text) = store.note_file(name)? else {
            return Ok(false);
        };
        let hash = text_hash(&text);
        if row.and_then(|row| row.hash) == Some(hash) {
            return Ok(false);
        }
        fault::reached(Fault::RefreshRead)?;
        Ok(store.journal().record_sync(
            store.scope(),
            &SyncLedger::Note {
                collection: collection.to_string(),
                name: name.to_owned(),
                body: Some(text),
                hash: Some(hash),
                seen: row.map(|row| row.version),
                op: None,
                sibling: false,
            },
        )?)
    }

    fn record_tombstone(
        &self,
        store: &MemoryStore,
        collection: &Collection,
        row: &NoteMeta,
    ) -> Result<bool, SyncError> {
        Ok(store.journal().record_sync(
            store.scope(),
            &SyncLedger::Note {
                collection: collection.to_string(),
                name: row.name.clone(),
                body: None,
                hash: None,
                seen: Some(row.version),
                op: None,
                sibling: false,
            },
        )?)
    }

    /// Writes back the file of live note `row`, which the folder's listing
    /// left out without a delete made on purpose, once its file is
    /// confirmed gone: never over a link, a folder or a file the sync
    /// cannot read, and not when it came back or its row moved meanwhile.
    fn restore(
        &self,
        store: &MemoryStore,
        collection: &Collection,
        row: &NoteMeta,
    ) -> Result<(), SyncError> {
        if store.note_file(&row.name)? != NoteFile::Absent {
            return Ok(());
        }
        let (Some(body), Some(hash)) = (
            store
                .journal()
                .synced_note(collection.as_str(), &row.name)?
                .and_then(|note| note.body),
            row.hash,
        ) else {
            return Ok(());
        };
        store.apply_synced(
            &row.name,
            Holds::Lost(hash),
            BodyChange::Write(body),
            SyncLedger::Restore {
                collection: collection.to_string(),
                name: row.name.clone(),
                version: row.version,
            },
        )?;
        Ok(())
    }

    /// Takes the changes made on this machine to note `name` alone, and
    /// answers what its file holds now.
    fn refresh_note(
        &self,
        store: &MemoryStore,
        collection: &Collection,
        name: &str,
    ) -> Result<NoteFile, SyncError> {
        store.finish_forgets()?;
        let row = store.journal().synced_meta_of(collection.as_str(), name)?;
        let file = store.note_file(name)?;
        match &file {
            NoteFile::Text(_) => {
                self.record_file(store, collection, name, row.as_ref())?;
            }
            NoteFile::Absent => {
                if let Some(row) = row.filter(NoteMeta::live)
                    && store
                        .journal()
                        .deleted_on_purpose(store.scope())?
                        .contains(name)
                {
                    self.record_tombstone(store, collection, &row)?;
                }
            }
            NoteFile::Skipped => {}
        }
        Ok(file)
    }

    /// Every note of `collection` changed after version `after`, planned
    /// as frames: Forgets, then tombstones, then notes. Answers the
    /// collection's head with them.
    pub fn notes_after(
        &self,
        collection: &Collection,
        after: u64,
    ) -> Result<(u64, Vec<Planned>), SyncError> {
        let journal = self.journal();
        let head = journal.sync_head(collection.as_str())?;
        let rows = journal.synced_meta(collection.as_str(), after)?;
        drop(journal);
        let planned = plan(
            rows,
            |row| row.erased.filter(|erased| *erased > after),
            |_| true,
        );
        Ok((head, planned))
    }

    /// What `node`, knowing `held` of `collection` and missing the files of
    /// `missing`, lacks, planned as frames: every Forget it has not applied,
    /// whether it holds the note or not, the tombstones of what it holds,
    /// and every note it holds no current version of. Answers the
    /// collection's head and the epoch of the node's membership with them.
    pub fn manifest(
        &self,
        node: &str,
        collection: &Collection,
        held: &BTreeMap<String, Held>,
        missing: &BTreeSet<String>,
    ) -> Result<Result<Plan, Refusal>, SyncError> {
        let Some(epoch) = self.journal().member_epoch(collection.as_str(), node)? else {
            return Ok(Err(Refusal::NotMember));
        };
        let _running = self.run();
        self.refresh_held(collection)?;
        let journal = self.journal();
        let head = journal.sync_head(collection.as_str())?;
        let rows = journal.synced_meta(collection.as_str(), 0)?;
        drop(journal);
        let known = |name: &str| held.get(name).copied().unwrap_or_default();
        let planned = plan(
            rows,
            |row| {
                row.erased.filter(|erased| {
                    known(&row.name)
                        .erased
                        .is_none_or(|applied| applied < *erased)
                })
            },
            |row| {
                let held = known(&row.name).version;
                match row.live() {
                    false => held.is_some_and(|held| held < row.version),
                    true => held != Some(row.version) || missing.contains(&row.name),
                }
            },
        );
        Ok(Ok(Plan {
            head,
            epoch,
            planned,
        }))
    }

    /// `planned` of `collection` as the frames that send them to `node`,
    /// each note read as it stands now, with the latest Forget a node must
    /// apply before it. `None` once the node's membership is no longer the
    /// one of epoch `epoch`, which ends what it may be sent.
    pub fn frames(
        &self,
        node: &str,
        epoch: u64,
        collection: &Collection,
        planned: &[Planned],
    ) -> Result<Option<Vec<SyncFrame>>, SyncError> {
        let journal = self.journal();
        if journal.member_epoch(collection.as_str(), node)? != Some(epoch) {
            return Ok(None);
        }
        let mut frames = Vec::with_capacity(planned.len());
        for planned in planned {
            match planned {
                Planned::Forgotten { name, version } => frames.push(SyncFrame::Forgotten {
                    collection: collection.to_string(),
                    name: name.clone(),
                    version: *version,
                }),
                Planned::Note(name) => {
                    if let Some(note) = journal.synced_note(collection.as_str(), name)? {
                        frames.push(note_frame(collection, note));
                    }
                }
            }
        }
        Ok(Some(frames))
    }

    /// Takes change `change` node `node`, labelled `label`, sent, and answers
    /// the frames to send back, its answer last. A replay gets the answer
    /// the change got. An edit over a version another replaced keeps both:
    /// the note stays, and the edit becomes a sibling note. An edit of a
    /// note deleted since brings it back, a delete of a note edited since
    /// leaves it, and an edit or delete over a version a Forget erased is
    /// refused and answered with that Forget.
    pub fn change(
        &self,
        node: &str,
        label: &str,
        change: &NodeChange,
    ) -> Result<Vec<SyncFrame>, SyncError> {
        let id = change.id;
        let collection = &change.collection;
        let authorized = {
            let journal = self.journal();
            journal.member_epoch(collection.as_str(), node)? == Some(change.epoch)
                || (change.forget
                    && journal.former_member(collection.as_str(), node, change.epoch)?)
        };
        if !authorized {
            return Ok(refused(id, Refusal::NotMember));
        }
        let (Some(name), true) = (
            exact_note_name(&change.name),
            change
                .body
                .as_ref()
                .is_none_or(|body| body.len() <= MAX_ENTRY_BODY_BYTES),
        ) else {
            return Ok(refused(id, Refusal::Invalid));
        };
        let _running = self.run();
        let Some(store) = synced_store(&self.state, collection)? else {
            return Ok(refused(id, Refusal::Unavailable));
        };
        let op = AppliedOp {
            epoch: change.epoch,
            node: node.to_owned(),
            op: id,
            digest: digest(
                collection,
                &name,
                change.base,
                change.body.as_deref(),
                change.forget,
            ),
        };
        let floor = store.journal().advance_floor(node, change.low)?;
        if let Some(receipt) = store.journal().receipt(node, id)? {
            return Ok(match receipt.digest == op.digest {
                true => answered(id, receipt.answer),
                false => refused(id, Refusal::Invalid),
            });
        }
        if id < floor {
            return Ok(refused(id, Refusal::Invalid));
        }
        let taken = self
            .refresh_note(&store, collection, &name)
            .and_then(|file| match change.forget {
                true => {
                    let current = store.journal().synced_note(collection.as_str(), &name)?;
                    self.take_forget(&store, change, &name, current, &op)
                }
                false => self.take_change(&store, &name, label, change, file, &op),
            });
        match taken {
            Ok(frames) => Ok(frames),
            Err(SyncError::Memory(MemoryError::Unavailable(_)) | SyncError::NoSibling(_)) => {
                Ok(refused(id, Refusal::Unavailable))
            }
            Err(SyncError::Memory(
                MemoryError::InvalidName { .. } | MemoryError::TooLarge { .. },
            )) => Ok(refused(id, Refusal::Invalid)),
            Err(error) => Err(error),
        }
    }

    /// The answer recorded for `op`, or `unavailable` when a write moved
    /// under it and none was: the node sends the change again later.
    fn written(&self, store: &MemoryStore, op: &AppliedOp) -> Result<Vec<SyncFrame>, SyncError> {
        Ok(match store.journal().receipt(&op.node, op.op)? {
            Some(receipt) => answered(op.op, receipt.answer),
            None => refused(op.op, Refusal::Unavailable),
        })
    }

    fn record(
        &self,
        store: &MemoryStore,
        collection: &Collection,
        op: &AppliedOp,
        answer: Answer,
    ) -> Result<Vec<SyncFrame>, SyncError> {
        Ok(
            match store
                .journal()
                .record_answer(collection.as_str(), op, &answer)?
            {
                true => answered(op.op, answer),
                false => refused(op.op, Refusal::NotMember),
            },
        )
    }

    fn take_change(
        &self,
        store: &MemoryStore,
        name: &str,
        label: &str,
        change: &NodeChange,
        file: NoteFile,
        op: &AppliedOp,
    ) -> Result<Vec<SyncFrame>, SyncError> {
        let collection = &change.collection;
        let current = store.journal().synced_note(collection.as_str(), name)?;
        if let Some(row) = &current
            && let Some(erased) = row.erased
            && change.base.is_none_or(|base| base < erased)
        {
            return Ok(vec![
                SyncFrame::Forgotten {
                    collection: collection.to_string(),
                    name: name.to_owned(),
                    version: erased,
                },
                SyncFrame::Refused {
                    id: op.op,
                    code: Refusal::Forgotten,
                },
            ]);
        }
        let version = current.as_ref().map(|row| row.version);
        let live = current.as_ref().and_then(|row| row.body.as_deref());
        let expected = match &file {
            NoteFile::Text(text) => Holds::Body(text_hash(text)),
            NoteFile::Absent => Holds::NoLive,
            NoteFile::Skipped => return Ok(refused(op.op, Refusal::Unavailable)),
        };
        let note = |body: Option<&str>| SyncLedger::Note {
            collection: collection.to_string(),
            name: name.to_owned(),
            body: body.map(str::to_owned),
            hash: body.map(text_hash),
            seen: version,
            op: Some(op.clone()),
            sibling: false,
        };
        match (change.body.as_deref(), live) {
            (Some(body), Some(live)) if body == live => self.record(
                store,
                collection,
                op,
                Answer {
                    version,
                    sibling: None,
                },
            ),
            (Some(body), Some(_)) if change.base != version => {
                self.sibling(store, collection, name, label, body, op)
            }
            (Some(body), _) => {
                store.apply_synced(
                    name,
                    expected,
                    BodyChange::Write(body.to_owned()),
                    note(Some(body)),
                )?;
                tell_changed();
                self.written(store, op)
            }
            (None, Some(_)) if change.base == version => {
                store.apply_synced(name, expected, BodyChange::Remove, note(None))?;
                tell_changed();
                self.written(store, op)
            }
            (None, Some(_)) => self.record(store, collection, op, Answer::default()),
            (None, None) => self.record(
                store,
                collection,
                op,
                Answer {
                    version,
                    sibling: None,
                },
            ),
        }
    }

    /// Keeps `body`, an edit of `name` over a replaced version, as a new
    /// note beside it, under the first free of a bounded run of names. The
    /// change's answer names the sibling.
    fn sibling(
        &self,
        store: &MemoryStore,
        collection: &Collection,
        name: &str,
        label: &str,
        body: &str,
        op: &AppliedOp,
    ) -> Result<Vec<SyncFrame>, SyncError> {
        let time = Timestamp::now().strftime(CONFLICT_TIME).to_string();
        let stem = sibling_stem(name, label, &time);
        for sibling in sibling_names(&stem) {
            let taken = store.journal().live(store.scope(), &sibling)?.is_some()
                || store
                    .journal()
                    .synced_note(collection.as_str(), &sibling)?
                    .is_some()
                || store.note_file(&sibling)? != NoteFile::Absent;
            if taken {
                continue;
            }
            let written = store.apply_synced(
                &sibling,
                Holds::NoLive,
                BodyChange::Write(body.to_owned()),
                SyncLedger::Note {
                    collection: collection.to_string(),
                    name: sibling.clone(),
                    body: Some(body.to_owned()),
                    hash: Some(text_hash(body)),
                    seen: None,
                    op: Some(op.clone()),
                    sibling: true,
                },
            )?;
            if written || store.journal().receipt(&op.node, op.op)?.is_some() {
                tell_changed();
                return self.written(store, op);
            }
        }
        Err(SyncError::NoSibling(name.to_owned()))
    }

    /// Takes a node's Forget of note `name`, which it held at `base`. A
    /// Forget of a version an earlier Forget erased is already done, as the
    /// transaction that would erase it decides; one that names no version
    /// the node held erases nothing here.
    fn take_forget(
        &self,
        store: &MemoryStore,
        change: &NodeChange,
        name: &str,
        current: Option<SyncedNote>,
        op: &AppliedOp,
    ) -> Result<Vec<SyncFrame>, SyncError> {
        let (Some(base), Some(_)) = (change.base, &current) else {
            return Ok(answered(op.op, Answer::default()));
        };
        let erasure = Erasure::FromNode {
            op: op.clone(),
            base,
        };
        match store.forget_synced(name, &erasure)? {
            Forgot::Erased { version, .. } => {
                tell_changed();
                Ok(answered(
                    op.op,
                    Answer {
                        version,
                        sibling: None,
                    },
                ))
            }
            Forgot::Recorded | Forgot::Refused => self.written(store, op),
        }
    }
}

fn note_frame(collection: &Collection, note: SyncedNote) -> SyncFrame {
    match note.erased.filter(|erased| *erased == note.version) {
        Some(version) => SyncFrame::Forgotten {
            collection: collection.to_string(),
            name: note.name,
            version,
        },
        None => SyncFrame::Note {
            collection: collection.to_string(),
            name: note.name,
            version: note.version,
            erased: note.erased,
            body: note.body,
        },
    }
}

/// A node's side, toward hub `hub`: the collections the hub shares with it,
/// mirrored into its own state. Every call reads and writes the disk and
/// the database; one runs at a time in this process.
pub struct NodeSync {
    state: StateDir,
    hub: String,
    journal: Mutex<MemoryJournal>,
    running: Mutex<()>,
    /// The hub's rows of the collections whose space this node does not have
    /// yet.
    waiting: Mutex<BTreeMap<Collection, SharedMeta>>,
}

impl NodeSync {
    pub fn open(state: StateDir, hub: String) -> Result<Self, SyncError> {
        Ok(Self {
            journal: Mutex::new(MemoryJournal::open(&state)?),
            state,
            hub,
            running: Mutex::default(),
            waiting: Mutex::default(),
        })
    }

    fn run(&self) -> MutexGuard<'_, ()> {
        lock(&self.running)
    }

    fn journal(&self) -> MutexGuard<'_, MemoryJournal> {
        lock(&self.journal)
    }

    /// The collections this node mirrors from its hub.
    pub fn accepted(&self) -> Result<BTreeSet<String>, SyncError> {
        Ok(self
            .journal()
            .accepted_collections()?
            .into_iter()
            .filter(|(_, hub)| *hub == self.hub)
            .map(|(collection, _)| collection)
            .collect())
    }

    pub fn hello(&self) -> SyncFrame {
        SyncFrame::Hello {
            v: MEMORY_SYNC_VERSION,
        }
    }

    /// Takes what the hub shares with this node, as its welcome lists it:
    /// each collection is adopted with the hub's row, and each one mirrored
    /// from this hub that the welcome leaves out is removed. Answers the
    /// collections this node syncs with the hub.
    pub fn welcomed(&self, shared: &[SharedMeta]) -> Result<BTreeSet<Collection>, SyncError> {
        lock(&self.waiting).clear();
        let synced = self.adopt_each(shared)?;
        let listed: HashSet<&str> = shared.iter().map(|meta| meta.name.as_str()).collect();
        for name in self.accepted()? {
            if let Ok(collection) = Collection::new(&name)
                && !listed.contains(name.as_str())
            {
                self.removed(&collection)?;
            }
        }
        Ok(synced)
    }

    /// Adopts each collection that waited for a space this node has by now,
    /// and answers those it syncs from then on.
    pub fn adopt_waiting(&self) -> Result<BTreeSet<Collection>, SyncError> {
        let waiting = mem::take(&mut *lock(&self.waiting));
        self.adopt_each(waiting.values())
    }

    fn adopt_each<'a>(
        &self,
        shared: impl IntoIterator<Item = &'a SharedMeta>,
    ) -> Result<BTreeSet<Collection>, SyncError> {
        let mut synced = BTreeSet::new();
        for meta in shared {
            synced.extend(self.adopt(meta)?);
        }
        Ok(synced)
    }

    /// Takes the hub's row `meta` of a collection it shares with this node,
    /// which this node mirrors from then on, unless it shares the collection
    /// itself or mirrors it from another hub. Answers the collection while
    /// it syncs with this hub. One in a space this node does not have yet
    /// waits for [`Self::adopt_waiting`].
    pub fn adopt(&self, meta: &SharedMeta) -> Result<Option<Collection>, SyncError> {
        let Some((collection, row)) = meta.row() else {
            return Ok(None);
        };
        let space = meta.space.unwrap_or(GENERAL);
        let _running = self.run();
        lock(&self.waiting).remove(&collection);
        let old_epoch = self
            .journal()
            .accepted_epoch(collection.as_str(), &self.hub)?;
        if old_epoch.is_some_and(|epoch| epoch != meta.epoch) {
            self.remove_held(&collection)?;
        } else if old_epoch.is_none() {
            let folder =
                AnchoredDir::new(self.state.persistent_path().to_owned(), collection.subdir());
            match folder.exists() {
                Ok(true) => {
                    self.journal().collections().ensure_shared(
                        &collection,
                        CreatedBy::System,
                        None,
                    )?;
                    MemoryStore::global(&self.state, &collection)?.reconcile()?;
                }
                Ok(false) => (),
                Err(error) => {
                    warn!(%collection,%error,"cannot check ownership of the local memory folder");
                    return Ok(None);
                }
            }
            if collection == Collection::fallback() {
                self.make_way(&folder, space)?;
            }
        }
        let adopted = self.journal().adopt_collection(
            &row,
            space,
            &self.hub,
            meta.epoch,
            Timestamp::now().as_millisecond(),
        );
        let adopted = match adopted {
            Err(CollectionStoreError::Space(SpaceError::NotFound(space))) => {
                debug!(%collection, %space, hub = %self.hub, "a memory collection waits for its space");
                lock(&self.waiting).insert(collection, meta.clone());
                return Ok(None);
            }
            adopted => adopted?,
        };
        if adopted == Membership::OtherRole {
            warn!(%collection, hub = %self.hub, "not adopting a memory collection with a conflicting local name or owner");
            return Ok(None);
        }
        Ok(Some(collection))
    }

    /// Retires the `default` of this machine, which is in `folder`, so that the
    /// one a hub has in `space` can take its name. It stays while it is in that
    /// space too, while this machine waits for that space, or while anything is
    /// in its folder, also a file that the journal leaves out.
    fn make_way(&self, folder: &AnchoredDir, space: SpaceId) -> Result<(), SyncError> {
        let fallback = Collection::fallback();
        let journal = self.journal();
        let rows = journal.collections();
        let spaces = journal.spaces();
        let tree = spaces.tree().map_err(CollectionStoreError::from)?;
        let hub = spaces.managed_by().map_err(CollectionStoreError::from)?;
        let waits = hub.as_ref() == Some(&self.hub) && tree.get(space).is_none();
        let joins = tree.home(ItemKind::Memory, fallback.as_str()) == space;
        let own = rows.get(&fallback.scope())?;
        let Some(own) = own.filter(|_| !waits && !joins) else {
            return Ok(());
        };
        match rows.retire(&own.scope, own.revision, || folder.remove_empty_tree()) {
            Ok(_)
            | Err(
                CollectionStoreError::HoldsNotes(_)
                | CollectionStoreError::SharedWithNodes(_)
                | CollectionStoreError::Mirrored(_),
            ) => Ok(()),
            Err(CollectionStoreError::Journal(MemoryJournalError::Io(error)))
                if error.kind() == ErrorKind::DirectoryNotEmpty =>
            {
                Ok(())
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Stops mirroring `collection`, which the hub no longer shares with
    /// this node: its folder, its journal, its row and every sync row of it
    /// go, the changes still queued for the hub too. Nothing happens unless
    /// it is mirrored from this hub.
    pub fn removed(&self, collection: &Collection) -> Result<(), SyncError> {
        let _running = self.run();
        lock(&self.waiting).remove(collection);
        self.remove_held(collection)
    }

    fn remove_held(&self, collection: &Collection) -> Result<(), SyncError> {
        if !self.accepted()?.contains(collection.as_str()) {
            return Ok(());
        }
        remove_folder(&self.state, collection)?;
        let entries = MemoryStore::global(&self.state, collection)?.purge_all()?;
        let Some(discarded) = self.journal().drop_mirror(collection, &self.hub)? else {
            return Ok(());
        };
        MemoryStore::evict(&self.state, collection);
        warn!(%collection, hub = %self.hub, discarded, entries, "the hub no longer shares a memory collection, so its mirror here and its queued changes were removed");
        Ok(())
    }

    /// The frames that ask the hub to create each collection this node
    /// created for it, each with the row this node holds of it now.
    pub fn creates(&self) -> Result<Vec<SyncFrame>, SyncError> {
        let journal = self.journal();
        let pending = journal.pending_creates(&self.hub)?;
        journal.read_snapshot(|journal| {
            let spaces = journal
                .spaces()
                .tree()
                .map_err(CollectionStoreError::from)?;
            fault::reached(Fault::SpacesRead)?;
            let mut frames = Vec::new();
            for name in pending {
                let Ok(collection) = Collection::new(&name) else {
                    continue;
                };
                if let Some(row) = journal.collections().get(&collection.scope())? {
                    frames.push(SyncFrame::Create {
                        collection: SharedMeta::of(&collection, row, &spaces),
                    });
                }
            }
            Ok(frames)
        })
    }

    /// Takes the hub's answer that it created `collection`, asked for while it
    /// was in `space`.
    pub fn created(&self, collection: &str, space: SpaceId, epoch: u64) -> Result<(), SyncError> {
        Ok(self
            .journal()
            .acknowledged_create(collection, space, &self.hub, epoch)?)
    }

    pub fn detached_forgets(&self) -> Result<Vec<SyncFrame>, SyncError> {
        let journal = self.journal();
        let low = journal.outbox_low(&self.hub)?;
        Ok(journal
            .detached_forgets(&self.hub)?
            .into_iter()
            .map(|forget| SyncFrame::Forget {
                id: forget.id,
                epoch: forget.epoch,
                collection: forget.collection,
                name: forget.name,
                base: Some(forget.base),
                low,
            })
            .collect())
    }

    /// Takes the hub's refusal to create `collection`, which stays on this
    /// node. An unknown target project or space may still reach the hub.
    pub fn not_created(&self, collection: &str, reason: CreateRefusal) -> Result<(), SyncError> {
        if self
            .journal()
            .refuse_create(collection, &self.hub, reason)?
        {
            if reason == CreateRefusal::UnknownProject {
                debug!(%collection, hub = %self.hub, %reason, "memory collection create will retry");
            } else {
                warn!(%collection, hub = %self.hub, %reason, "the hub did not create a memory collection, which stays on this machine only");
            }
        }
        Ok(())
    }

    /// `collection`'s store, while it is accepted from this hub and the
    /// sync may touch its folder.
    fn store(&self, collection: &Collection) -> Result<Option<Arc<MemoryStore>>, SyncError> {
        if !self.accepted()?.contains(collection.as_str()) {
            return Ok(None);
        }
        Ok(synced_store(&self.state, collection)?)
    }

    /// Queues every change made to `collection`'s mirror since it last
    /// synced: edited and new notes, and deletes made on purpose, after
    /// finishing any Forget cut short. Only the files whose text the journal
    /// shows changed are read. False when the outbox is full and some
    /// change waits.
    pub fn collect(&self, collection: &Collection) -> Result<bool, SyncError> {
        let _running = self.run();
        let Some(store) = self.store(collection)? else {
            return Ok(true);
        };
        self.collect_in(&store, collection)
    }

    fn collect_in(&self, store: &MemoryStore, collection: &Collection) -> Result<bool, SyncError> {
        store.reconcile()?;
        let Some(listing) = store.listing()? else {
            return Ok(true);
        };
        let name = collection.as_str();
        let journal = store.journal();
        let Some(acceptance) = journal
            .acceptance(name)?
            .filter(|acceptance| acceptance.hub == self.hub)
        else {
            return Ok(true);
        };
        let pending = journal.pending(store.scope())?;
        let live = journal.live_stamps(store.scope())?;
        let deleted = journal.deleted_on_purpose(store.scope())?;
        let mirrored = journal.mirrored(name)?;
        let mut newest: HashMap<String, Queued> = HashMap::new();
        for queued in journal.outbox(name)? {
            if exact_note_name(&queued.name).is_none() {
                if journal.settle(&self.hub, queued.id, &Settle::Dropped)? {
                    warn!(%collection, note = %queued.name, "dropped a queued change with an invalid note name");
                }
                continue;
            }
            newest.insert(queued.name.clone(), queued);
        }
        let mut bytes = journal.outbox_bytes(name)?;
        drop(journal);
        let queue = |file: &str, seq: Option<u64>, change: Outgoing| -> Result<(), SyncError> {
            let source = Collected {
                acceptance: &acceptance,
                scope: store.scope(),
                seq,
            };
            if store
                .journal()
                .queue_change(name, &source, &change)?
                .is_none()
            {
                debug!(%collection, note = %file, "a note changed as it was collected; the next round reads it again");
            }
            Ok(())
        };
        let present: HashSet<&str> = listing.iter().map(|stat| stat.name.as_str()).collect();
        for stat in &listing {
            let file = stat.name.as_str();
            let Some((seq, recorded)) = live.get(file) else {
                continue;
            };
            let mirror = mirrored.get(file).cloned().unwrap_or_default();
            let queued = newest
                .get(file)
                .is_some_and(|change| !change.forget && change.hash.as_ref() == Some(recorded));
            if pending.contains(file)
                || exact_note_name(file).is_none()
                || mirror.hash.as_ref() == Some(recorded)
                || queued
            {
                continue;
            }
            let NoteFile::Text(text) = store.note_file(file)? else {
                continue;
            };
            let hash = text_hash(&text);
            if hash != *recorded {
                continue;
            }
            bytes += text.len() as u64;
            if bytes > MAX_OUTBOX_BYTES {
                warn!(%collection, note = %file, "memory sync outbox is full; the note waits");
                return Ok(false);
            }
            fault::reached(Fault::CollectRead)?;
            queue(
                file,
                Some(*seq),
                Outgoing {
                    id: 0,
                    name: file.to_owned(),
                    base: mirror.version.or(mirror.erased),
                    body: Some(text),
                    hash: Some(hash),
                    forget: false,
                },
            )?;
        }
        for (file, mirror) in &mirrored {
            let queued = newest
                .get(file)
                .is_some_and(|change| change.forget || change.hash.is_none());
            if let (Some(version), Some(_)) = (mirror.version, mirror.hash)
                && !present.contains(file.as_str())
                && exact_note_name(file).is_some()
                && deleted.contains(file)
                && !queued
            {
                queue(
                    file,
                    None,
                    Outgoing {
                        id: 0,
                        name: file.clone(),
                        base: Some(version),
                        body: None,
                        hash: None,
                        forget: false,
                    },
                )?;
            }
        }
        Ok(true)
    }

    /// The manifest of `collection` in pages of at most [`MANIFEST_PAGE`]
    /// notes and about [`MANIFEST_PAGE_BYTES`] of names as the frame
    /// encodes them: what this node knows of each note, and which of the
    /// notes it holds lost their file without a delete or a Forget made on
    /// purpose, so the hub sends them again. A note whose name holds a link,
    /// a folder, or a file the sync cannot read is not missing. `None` while
    /// it may not sync the collection.
    pub fn manifest(&self, collection: &Collection) -> Result<Option<Vec<SyncFrame>>, SyncError> {
        let _running = self.run();
        let Some(store) = self.store(collection)? else {
            return Ok(None);
        };
        store.finish_forgets()?;
        let present: HashSet<String> = store
            .listing()?
            .unwrap_or_default()
            .into_iter()
            .map(|stat| stat.name)
            .collect();
        let journal = store.journal();
        let deleted = journal.deleted_on_purpose(store.scope())?;
        let pending = journal.pending(store.scope())?;
        let mirrored: BTreeMap<String, Mirrored> =
            journal.mirrored(collection.as_str())?.into_iter().collect();
        let forgetting: HashSet<String> = journal
            .outbox(collection.as_str())?
            .into_iter()
            .filter(|queued| queued.forget)
            .map(|queued| queued.name)
            .collect();
        drop(journal);
        let mut pages = Vec::new();
        let mut page = ManifestPage::default();
        for (name, mirror) in mirrored {
            if exact_note_name(&name).is_none() {
                continue;
            }
            let gone = mirror.version.is_some()
                && mirror.hash.is_some()
                && !present.contains(&name)
                && !deleted.contains(&name)
                && !pending.contains(&name)
                && !forgetting.contains(&name)
                && store.note_file(&name)? == NoteFile::Absent;
            let name_bytes = encoded_len(&name);
            let bytes = MANIFEST_ENTRY_BYTES + name_bytes + if gone { name_bytes } else { 0 };
            if page.held.len() == MANIFEST_PAGE || page.bytes + bytes > MANIFEST_PAGE_BYTES {
                pages.push(mem::take(&mut page).frame(collection, false));
            }
            page.bytes += bytes;
            if gone {
                page.missing.insert(name.clone());
            }
            page.held.insert(
                name,
                Held {
                    version: mirror.version,
                    erased: mirror.erased,
                },
            );
        }
        pages.push(page.frame(collection, true));
        Ok(Some(pages))
    }

    /// Applies the hub's Forget of every version of note `name` up to
    /// `version`. When this node holds a hub version of the note below it,
    /// its file, every version and summary that read it, and every change
    /// of it still queued go. A note this node never had from the hub is
    /// its own and stays: only the Forget is recorded, and the note uploads
    /// as a new version over it. Nothing happens while the folder or the
    /// hub's authority is missing, while this node's own Forget of the note
    /// waits, or while a change of the note is on its way, so the next
    /// manifest asks again.
    pub fn forgotten(
        &self,
        collection: &Collection,
        name: &str,
        version: u64,
    ) -> Result<(), SyncError> {
        let Some(name) = exact_note_name(name) else {
            return Ok(());
        };
        let _running = self.run();
        let Some(store) = self.store(collection)? else {
            return Ok(());
        };
        store.finish_forgets()?;
        self.forgotten_in(&store, collection, &name, version)
    }

    fn forgotten_in(
        &self,
        store: &MemoryStore,
        collection: &Collection,
        name: &str,
        version: u64,
    ) -> Result<(), SyncError> {
        let forgot = store.forget_synced(
            name,
            &Erasure::FromHub {
                hub: self.hub.clone(),
                version,
            },
        )?;
        debug!(%collection, note = %name, version, ?forgot, "applied a hub Forget");
        Ok(())
    }

    /// Applies the hub's version `version` of note `name`, a tombstone when
    /// `body` is `None`, unless this node holds that version or a newer one
    /// or a Forget erased it. The note's latest Forget, `erased`, is applied
    /// first, and the version waits while it cannot be, so no text a Forget
    /// erased stays behind it. A held version whose file went without a
    /// delete made on purpose is written again. The file is replaced only
    /// while what it holds is kept: the version this node holds, or a change
    /// queued for the hub, which then keeps both. A change made here and not
    /// yet queued is queued first; when it cannot be, the version waits.
    /// Nothing is applied while the folder or the hub's authority is
    /// missing, or while a Forget or a change of the note waits for the
    /// hub's answer.
    pub fn apply(
        &self,
        collection: &Collection,
        name: &str,
        version: u64,
        erased: Option<u64>,
        body: Option<&str>,
    ) -> Result<(), SyncError> {
        let Some(name) = exact_note_name(name) else {
            return Ok(());
        };
        let _running = self.run();
        let Some(store) = self.store(collection)? else {
            return Ok(());
        };
        store.finish_forgets()?;
        let unapplied = |mirror: &Mirrored| {
            erased.is_some_and(|required| mirror.erased.is_none_or(|applied| applied < required))
        };
        if let Some(required) = erased
            && unapplied(&store.journal().mirrored_of(collection.as_str(), &name)?)
        {
            self.forgotten_in(&store, collection, &name, required)?;
        }
        let journal = store.journal();
        let mirror = journal.mirrored_of(collection.as_str(), &name)?;
        let waits = journal.waits_for_answer(collection.as_str(), store.scope(), &name)?;
        let deleted = journal.deleted_on_purpose(store.scope())?.contains(&name);
        drop(journal);
        if waits || unapplied(&mirror) || mirror.erased.is_some_and(|erased| erased >= version) {
            return Ok(());
        }
        let file = store.note_file(&name)?;
        let restore = mirror.version == Some(version)
            && mirror.hash.is_some()
            && body.is_some()
            && file == NoteFile::Absent
            && !deleted;
        if mirror
            .version
            .is_some_and(|held| held > version || (held == version && !restore))
        {
            return Ok(());
        }
        let hash = body.map(text_hash);
        let ledger = SyncLedger::Mirror {
            collection: collection.to_string(),
            hub: self.hub.clone(),
            name: name.clone(),
            version,
            hash,
            restore,
            erased,
        };
        let expected = match (&file, body) {
            (NoteFile::Skipped, _) => return Ok(()),
            (NoteFile::Text(text), Some(body)) if text == body => {
                store.journal().record_sync(store.scope(), &ledger)?;
                return Ok(());
            }
            (NoteFile::Absent, None) => {
                store.journal().record_sync(store.scope(), &ledger)?;
                return Ok(());
            }
            (NoteFile::Absent, Some(_)) => match mirror.hash.filter(|_| restore) {
                Some(held) => Holds::Lost(held),
                None => Holds::NoLive,
            },
            (NoteFile::Text(text), _) => {
                let here = text_hash(text);
                if !self.kept(&store, collection, &name, &mirror, here)? {
                    let queued = self.collect_in(&store, collection)?;
                    if !self.kept(&store, collection, &name, &mirror, here)? {
                        warn!(%collection, note = %name, queued, "a hub version waits until the edit made here is queued");
                        return Ok(());
                    }
                }
                Holds::Body(here)
            }
        };
        let change = match body {
            Some(body) => BodyChange::Write(body.to_owned()),
            None => BodyChange::Remove,
        };
        if !store.apply_synced(&name, expected, change, ledger)? {
            debug!(%collection, note = %name, version, "a hub version waits: the note moved as it applied");
        }
        Ok(())
    }

    /// Whether text hashing to `here`, note `name`'s file now, is kept
    /// should the file be replaced: it is the version held, or a change
    /// queued for the hub holds it.
    fn kept(
        &self,
        store: &MemoryStore,
        collection: &Collection,
        name: &str,
        mirror: &Mirrored,
        here: [u8; 32],
    ) -> Result<bool, SyncError> {
        Ok(mirror.hash == Some(here)
            || store
                .journal()
                .outbox(collection.as_str())?
                .iter()
                .any(|queued| queued.name == name && queued.hash == Some(here)))
    }

    /// The changes of `collection` waiting for an answer, oldest first.
    pub fn outbox(&self, collection: &Collection) -> Result<Vec<Queued>, SyncError> {
        Ok(self.journal().outbox(collection.as_str())?)
    }

    /// Change `id` of `collection` as the frame that sends it, frozen first
    /// so whatever reaches the hub under its id is the same. `None` when it
    /// may not go: its collection is no longer mirrored from this hub, its
    /// folder is missing, or an older change of its note waits for an
    /// answer.
    pub fn freeze(&self, collection: &Collection, id: u64) -> Result<Option<SyncFrame>, SyncError> {
        if self.store(collection)?.is_none() {
            return Ok(None);
        }
        let journal = self.journal();
        let low = journal.outbox_low(&self.hub)?;
        let Some((collection, change)) = journal.freeze(&self.hub, id)? else {
            return Ok(None);
        };
        let Some(epoch) = journal.accepted_epoch(&collection, &self.hub)? else {
            return Ok(None);
        };
        Ok(Some(match change.forget {
            true => SyncFrame::Forget {
                epoch,
                id: change.id,
                low,
                collection,
                name: change.name,
                base: change.base,
            },
            false => SyncFrame::Change {
                epoch,
                id: change.id,
                low,
                collection,
                name: change.name,
                base: change.base,
                body: change.body,
            },
        }))
    }

    /// Settles change `id` of `collection` as the hub answered it, then
    /// erases here the conflict sibling the answer named when a Forget of
    /// its note waits: the Forget covers what the node sent of the note
    /// before it. A sibling under a name no note can have is passed over.
    /// False when its collection is no longer mirrored from this hub, which
    /// leaves it.
    pub fn settle(
        &self,
        collection: &Collection,
        id: u64,
        settle: &Settle,
    ) -> Result<bool, SyncError> {
        let _running = self.run();
        let settle = match settle {
            Settle::Taken(answer)
                if answer
                    .sibling
                    .as_ref()
                    .is_some_and(|sibling| exact_note_name(&sibling.name).is_none()) =>
            {
                warn!(%collection, id, "the hub named a conflict sibling no note can be called");
                Settle::Taken(Answer {
                    sibling: None,
                    ..answer.clone()
                })
            }
            settle => settle.clone(),
        };
        let settled = self.journal().settle(&self.hub, id, &settle)?;
        if let Some(store) = self.store(collection)? {
            store.finish_forgets()?;
        }
        Ok(settled)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    use std::path::Path;
    use std::sync::Arc;

    use caudra_storage::StateDir;
    use caudra_storage::fault::{self, Fault};
    use caudra_storage::id::SpaceId;
    use caudra_storage::memory_collections::{
        Collection, CollectionDraft, CreateRefusal, CreatedBy,
    };
    use caudra_storage::memory_journal::{EntryOrigin, MAX_ENTRY_BODY_BYTES, MemoryJournal};
    use caudra_storage::memory_sync::{
        Answer, Mirrored, Queued, Settle, Sibling, SyncLedger, SyncedNote,
    };
    use caudra_storage::spaces::{GENERAL, ItemKind};
    use futures_lite::future::block_on;
    use futures_lite::io::Cursor;
    use tempfile::{TempDir, tempdir};
    use test_case::test_case;

    use super::{
        Held, HubSync, LENGTH_BYTES, MANIFEST_PAGE, MAX_MEMORY_FRAME, MAX_SIBLING_ATTEMPTS,
        MAX_SIBLING_LABEL, MAX_SIBLING_STEM, NodeChange, NodeSync, Plan, Planned, Refusal,
        SharedMeta, SyncError, SyncFrame, read_frame, request_create, sibling_names, sibling_stem,
        text_hash, write_frame,
    };
    use crate::memory::store::{MemoryStore, collection_dir};
    use crate::spaces::tests::space;

    const COLLECTION: &str = "team";
    const ASKED: &str = "work";
    const NODE: &str = "node-a";
    const LABEL: &str = "Laptop";
    const HUB: &str = "hub-a";
    const OTHER_HUB: &str = "hub-b";
    const OTHER_SPACE: &str = "Client";
    const NAME: &str = "release.md";
    const BODY: &str = "# Release\nTag from main.";
    const EDIT: &str = "# Release\nTag from a release branch.";
    const OTHER_EDIT: &str = "# Release\nTag from a fork.";
    const TIME: &str = "20261125t120000z";
    const SIBLING: &str = "release.conflict-laptop-20261125t120000z.md";
    const OP: u64 = 11;
    const ERASED: u64 = 3;
    const OTHER_NAME: &str = "deploy.md";
    const NESTED_NAME: &str = "ops/release.md";
    const COLLECTIONS_FIELD: &str = "collections";
    const USED_HERE_FIELD: &str = "used_here";

    fn collection() -> Collection {
        Collection::new(COLLECTION).unwrap()
    }

    fn asked() -> Collection {
        Collection::new(ASKED).unwrap()
    }

    fn store(state: &StateDir) -> Arc<MemoryStore> {
        MemoryStore::global(state, &collection()).unwrap()
    }

    fn files(store: &MemoryStore) -> BTreeMap<String, String> {
        store
            .listing()
            .unwrap()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|stat| Some((stat.name.clone(), store.file(&stat.name).unwrap()?)))
            .collect()
    }

    fn answer(frames: &[SyncFrame]) -> SyncFrame {
        frames.last().unwrap().clone()
    }

    #[test_case(true ; "delete_confirmed")]
    fn recreated_collection_has_no_old_versions_or_cached_store(confirmed: bool) {
        let hub = Hub::new();
        let old = hub.store();
        hub.written(BODY);
        let revision = old
            .journal()
            .collections()
            .get(old.scope())
            .unwrap()
            .unwrap()
            .revision;
        hub.sync
            .delete(&collection(), revision, confirmed)
            .unwrap()
            .unwrap();
        hub.sync.share(&collection(), NODE).unwrap();
        let new = hub.store();
        assert!(!Arc::ptr_eq(&old, &new));
        assert_eq!(new.journal().len(new.scope()).unwrap(), 0);
        assert_eq!(new.journal().sync_head(COLLECTION).unwrap(), 0);
        assert!(new.journal().synced_meta(COLLECTION, 0).unwrap().is_empty());
        assert_eq!(hub.written(EDIT), 1);
    }

    #[test]
    fn a_name_another_space_reuses_sends_no_old_note_and_obeys_no_old_forget() {
        let hub = Hub::new();
        let old = hub.written(BODY);
        hub.sync.unshare(&collection(), NODE).unwrap();
        let store = hub.store();
        store.delete(NAME, &EntryOrigin::External).unwrap();
        let other = space(&hub.state, OTHER_SPACE);
        {
            let journal = store.journal();
            let rows = journal.collections();
            let row = rows.get(store.scope()).unwrap().unwrap();
            rows.retire(&row.scope, row.revision, || Ok(())).unwrap();
            let draft = CollectionDraft::default();
            rows.create(&collection(), &draft, CreatedBy::Operator, other)
                .unwrap();
        }

        hub.sync.share(&collection(), NODE).unwrap();

        assert!(hub.planned(&[]).is_empty());
        assert!(hub.files().is_empty());
        assert_eq!(hub.written(EDIT), 1);
        assert_eq!(
            hub.send(OP, Some(old), None, true),
            [SyncFrame::Refused {
                id: OP,
                code: Refusal::NotMember,
            }]
        );
        assert_eq!(hub.files()[NAME], EDIT);
    }

    #[test]
    fn a_collection_hidden_on_the_hub_still_reaches_its_nodes_without_the_flag() {
        let hub = Hub::new();
        hub.store()
            .journal()
            .collections()
            .set_used_here(&collection().scope(), false)
            .unwrap();

        let welcome = hub.sync.welcome(NODE).unwrap();

        let SyncFrame::Welcome { collections, .. } = &welcome else {
            panic!("{welcome:?}");
        };
        let names: Vec<&str> = collections.iter().map(|meta| meta.name.as_str()).collect();
        assert_eq!(names, [COLLECTION]);
        let sent = serde_json::to_value(&welcome).unwrap();
        assert!(
            sent[COLLECTIONS_FIELD][0].get(USED_HERE_FIELD).is_none(),
            "{sent}"
        );
    }

    struct Hub {
        _root: TempDir,
        state: StateDir,
        sync: HubSync,
    }

    impl Hub {
        fn new() -> Self {
            let root = tempdir().unwrap();
            let state = StateDir::from_path(root.path().to_path_buf());
            let sync = HubSync::open(state.clone()).unwrap();
            sync.share(&collection(), NODE).unwrap();
            Self {
                _root: root,
                state,
                sync,
            }
        }

        fn store(&self) -> Arc<MemoryStore> {
            store(&self.state)
        }

        fn written(&self, body: &str) -> u64 {
            self.store()
                .write(NAME, body, &EntryOrigin::External)
                .unwrap();
            self.sync.refresh(&collection()).unwrap();
            self.version()
        }

        fn row(&self) -> SyncedNote {
            self.store()
                .journal()
                .synced_note(COLLECTION, NAME)
                .unwrap()
                .unwrap()
        }

        fn version(&self) -> u64 {
            self.row().version
        }

        fn forgotten(&self) -> u64 {
            self.store().forget(NAME).unwrap();
            self.row().erased.unwrap()
        }

        fn send(
            &self,
            id: u64,
            base: Option<u64>,
            body: Option<&str>,
            forget: bool,
        ) -> Vec<SyncFrame> {
            self.sync
                .change(NODE, LABEL, &change(id, base, body, forget))
                .unwrap()
        }

        fn files(&self) -> BTreeMap<String, String> {
            files(&self.store())
        }

        fn planned(&self, held: &[(&str, Held)]) -> Vec<Planned> {
            let held = held
                .iter()
                .map(|(name, held)| ((*name).to_owned(), *held))
                .collect();
            self.sync
                .manifest(NODE, &collection(), &held, &BTreeSet::new())
                .unwrap()
                .unwrap()
                .planned
        }
    }

    #[test_case(|gone| gone, None ; "a_space_the_hub_deleted_meanwhile")]
    #[test_case(|_| SpaceId::generate(), Some(CreateRefusal::UnknownProject) ; "a_space_it_never_had")]
    fn a_collection_a_node_asks_for_goes_to_the_space_it_names(
        named: fn(SpaceId) -> SpaceId,
        refusal: Option<CreateRefusal>,
    ) {
        let hub = Hub::new();
        let journal = MemoryJournal::open(&hub.state).unwrap();
        let [heir, gone] = [COLLECTION, ASKED].map(|name| journal.spaces().made(name));
        journal.spaces().delete(gone, heir, NODE).unwrap();
        let team = hub.sync.shared_with(NODE).unwrap().remove(&collection());
        let asked = SharedMeta {
            name: ASKED.to_owned(),
            space: Some(named(gone)),
            ..team.unwrap()
        };

        let answer = hub.sync.create(NODE, true, &asked).unwrap();

        assert_eq!(answer.err(), refusal);
        let home = journal
            .spaces()
            .tree()
            .unwrap()
            .home(ItemKind::Memory, ASKED);
        assert_eq!(home == heir, refusal.is_none());
    }

    #[test]
    fn a_collection_made_meanwhile_is_shared_in_its_space() {
        let hub = Hub::new();
        let journal = MemoryJournal::open(&hub.state).unwrap();
        let space = journal.spaces().made(ASKED);
        fault::at(Fault::SpacesRead, move || {
            let draft = CollectionDraft::default();
            journal
                .collections()
                .create_for(&asked(), draft, CreatedBy::Agent, space, NODE)
                .unwrap();
            Ok(())
        });

        let shared = || {
            let mut shared = hub.sync.shared_with(NODE).unwrap();
            shared.remove(&asked()).map(|meta| meta.space)
        };
        assert_eq!([shared(), shared()], [None, Some(Some(space))]);
    }

    fn holding(version: u64) -> Held {
        Held {
            version: Some(version),
            erased: None,
        }
    }

    #[test_case(NAME, LABEL, "release.conflict-laptop-20261125t120000z" ; "a_plain_label")]
    #[test_case(NAME, "!!!", "release.conflict-node-20261125t120000z" ; "a_label_with_nothing_to_keep")]
    #[test_case("notes/a b.md", "Work PC", "notes/a b.conflict-work-pc-20261125t120000z" ; "a_name_in_a_folder")]
    fn a_sibling_names_the_note_node_and_time(name: &str, label: &str, stem: &str) {
        assert_eq!(sibling_stem(name, label, TIME), stem);
    }

    #[test]
    fn a_sibling_of_a_long_name_stays_short() {
        let name = format!("{}.md", "é".repeat(MAX_SIBLING_STEM));
        let label = "x".repeat(MAX_SIBLING_LABEL * 2);

        let stem = sibling_stem(&name, &label, TIME);

        assert!(stem.len() <= MAX_SIBLING_STEM + MAX_SIBLING_LABEL + TIME.len() + 16);
        assert!(stem.starts_with(&"é".repeat(MAX_SIBLING_STEM / 2)));
    }

    #[test]
    fn a_sibling_tries_a_bounded_run_of_numbered_names() {
        let names: Vec<String> = sibling_names("a").collect();

        assert_eq!(names.len(), MAX_SIBLING_ATTEMPTS);
        assert_eq!(names[..3], ["a.md", "a-2.md", "a-3.md"]);
    }

    #[test]
    fn a_frame_over_the_limit_is_refused_before_it_is_written() {
        let mut written = Vec::new();
        let frame = SyncFrame::Note {
            collection: COLLECTION.to_owned(),
            name: NAME.to_owned(),
            version: 1,
            erased: None,
            body: Some("x".repeat(MAX_MEMORY_FRAME)),
        };

        let refused = block_on(write_frame(&mut written, &frame));

        assert!(matches!(refused, Err(SyncError::Length(_))));
        assert!(written.is_empty());
    }

    #[test]
    fn a_frame_over_the_limit_is_read_past_and_the_next_reads_whole() {
        let synced = SyncFrame::Synced {
            collection: COLLECTION.to_owned(),
        };
        let oversized = MAX_MEMORY_FRAME + 1;
        let mut bytes = u32::try_from(oversized).unwrap().to_be_bytes().to_vec();
        bytes.resize(LENGTH_BYTES + oversized, b'x');
        block_on(write_frame(&mut bytes, &synced)).unwrap();
        let mut reader = Cursor::new(bytes);

        let skipped = block_on(read_frame(&mut reader));
        let next = block_on(read_frame(&mut reader)).unwrap();

        assert!(matches!(skipped, Err(SyncError::Length(length)) if length == oversized));
        assert_eq!(next, Some(synced));
    }

    #[test]
    fn an_edit_over_the_current_version_takes_the_next() {
        let hub = Hub::new();
        let base = hub.written(BODY);

        let frames = hub.send(OP, Some(base), Some(EDIT), false);

        let version = hub.version();
        assert_eq!(
            answer(&frames),
            SyncFrame::Applied {
                id: OP,
                version: Some(version),
                sibling: None,
            }
        );
        assert!(version > base);
        assert_eq!(hub.files()[NAME], EDIT);
    }

    #[test]
    fn an_edit_over_a_replaced_version_is_kept_beside_once_even_when_sent_again() {
        let hub = Hub::new();
        let base = hub.written(BODY);
        hub.written(OTHER_EDIT);

        let first = hub.send(OP, Some(base), Some(EDIT), false);
        let replayed = hub.send(OP, Some(base), Some(EDIT), false);

        let files = hub.files();
        let SyncFrame::Applied {
            version: None,
            sibling: Some(sibling),
            ..
        } = answer(&first)
        else {
            panic!("{first:?}");
        };
        assert_eq!(answer(&replayed), answer(&first));
        assert_eq!(files[NAME], OTHER_EDIT);
        assert_eq!(files[&sibling.name], EDIT);
        assert_eq!(files.values().filter(|body| *body == EDIT).count(), 1);
    }

    #[test_case(true, None ; "over_the_current_version_leaves_a_tombstone")]
    #[test_case(false, Some(BODY) ; "over_a_replaced_version_keeps_the_note")]
    fn a_delete(current: bool, kept: Option<&str>) {
        let hub = Hub::new();
        let first = hub.written(BODY);
        if !current {
            hub.written(EDIT);
            hub.written(BODY);
        }

        hub.send(OP, Some(first), None, false);

        assert_eq!(hub.files().get(NAME).map(String::as_str), kept);
    }

    #[test_case(None ; "with_no_version_seen")]
    #[test_case(Some(1) ; "over_an_erased_version")]
    fn an_edit_of_a_forgotten_note_is_refused_and_told_the_forget(base: Option<u64>) {
        let hub = Hub::new();
        hub.written(BODY);
        let erased = hub.forgotten();

        let frames = hub.send(OP, base, Some(EDIT), false);

        assert_eq!(
            frames,
            [
                SyncFrame::Forgotten {
                    collection: COLLECTION.to_owned(),
                    name: NAME.to_owned(),
                    version: erased,
                },
                SyncFrame::Refused {
                    id: OP,
                    code: Refusal::Forgotten,
                },
            ]
        );
        assert!(!hub.files().contains_key(NAME));
    }

    #[test]
    fn a_note_written_after_its_forget_is_a_new_note_a_stale_forget_spares() {
        let hub = Hub::new();
        let old = hub.written(BODY);
        let erased = hub.forgotten();

        let recreated = hub.send(OP, Some(erased), Some(EDIT), false);
        let stale_forget = hub.send(OP + 1, Some(old), None, true);

        assert!(matches!(
            answer(&recreated),
            SyncFrame::Applied {
                version: Some(_),
                ..
            }
        ));
        assert_eq!(
            answer(&stale_forget),
            SyncFrame::Applied {
                id: OP + 1,
                version: Some(erased),
                sibling: None,
            }
        );
        assert_eq!(hub.files()[NAME], EDIT);
    }

    #[test]
    fn a_forget_from_a_node_erases_the_note_and_answers_its_version() {
        let hub = Hub::new();
        let base = hub.written(BODY);

        let frames = hub.send(OP, Some(base), None, true);

        let row = hub.row();
        assert_eq!(row.erased, Some(row.version));
        assert_eq!(row.body, None);
        assert_eq!(
            answer(&frames),
            SyncFrame::Applied {
                id: OP,
                version: Some(row.version),
                sibling: None,
            }
        );
        assert!(!hub.files().contains_key(NAME));
        assert!(hub.store().current().unwrap().is_empty());
    }

    #[test]
    fn a_forget_on_a_hub_sharing_with_no_node_leaves_no_text_in_the_sync() {
        let hub = Hub::new();
        hub.written(BODY);
        hub.sync.unshare(&collection(), NODE).unwrap();

        hub.store().forget(NAME).unwrap();

        let row = hub.row();
        assert_eq!(row.body, None);
        assert_eq!(row.erased, Some(row.version));
    }

    #[test]
    fn a_change_to_a_collection_not_shared_with_the_node_is_refused() {
        let hub = Hub::new();
        hub.sync.unshare(&collection(), NODE).unwrap();

        let frames = hub.send(OP, None, Some(BODY), false);

        assert_eq!(
            frames,
            [SyncFrame::Refused {
                id: OP,
                code: Refusal::NotMember
            }]
        );
    }

    #[test]
    fn an_edit_over_the_journal_cap_is_refused_as_invalid() {
        let hub = Hub::new();
        let body = "x".repeat(MAX_ENTRY_BODY_BYTES + 1);

        let frames = hub.send(OP, None, Some(&body), false);

        assert_eq!(
            frames,
            [SyncFrame::Refused {
                id: OP,
                code: Refusal::Invalid
            }]
        );
    }

    #[cfg_attr(windows, test_case("ops\\release.md"; "a_backslash_windows_reads_as_a_separator"))]
    #[test_case("Ops/Release.md"; "uppercase")]
    #[test_case("ops/./release.md"; "a_current_folder_part")]
    fn a_change_named_as_another_note_here_is_refused_as_invalid(alias: &str) {
        let hub = Hub::new();
        let mut aliased = change(OP, None, Some(EDIT), false);
        aliased.name = alias.to_owned();

        let frames = hub.sync.change(NODE, LABEL, &aliased).unwrap();

        assert_eq!(
            frames,
            [SyncFrame::Refused {
                id: OP,
                code: Refusal::Invalid
            }]
        );
        assert!(!Refusal::Invalid.kept(false, false));
        assert!(!Refusal::Invalid.kept(true, false));
        assert!(hub.files().is_empty());
    }

    #[cfg_attr(windows, test_case("ops\\release.md"; "a_backslash_windows_reads_as_a_separator"))]
    #[test_case("Ops/Release.md"; "uppercase")]
    #[test_case("ops/./release.md"; "a_current_folder_part")]
    fn a_hub_version_named_as_another_note_here_is_left_alone(alias: &str) {
        let node = Node::new();
        node.sync
            .apply(&collection(), NESTED_NAME, 1, None, Some(BODY))
            .unwrap();

        node.sync
            .apply(&collection(), alias, 2, None, Some(EDIT))
            .unwrap();
        node.sync.forgotten(&collection(), alias, 3).unwrap();

        assert_eq!(
            node.store().file(NESTED_NAME).unwrap().as_deref(),
            Some(BODY)
        );
    }

    #[test]
    fn a_change_of_a_note_the_hub_cannot_read_waits_and_leaves_the_file() {
        let hub = Hub::new();
        let base = hub.written(BODY);
        let file = collection_dir(&hub.state, &collection()).join(NAME);
        let unreadable = "x".repeat(MAX_ENTRY_BODY_BYTES + 1);
        fs::write(&file, &unreadable).unwrap();

        let frames = hub.send(OP, Some(base), Some(EDIT), false);

        assert_eq!(
            frames,
            [SyncFrame::Refused {
                id: OP,
                code: Refusal::Unavailable
            }]
        );
        assert_eq!(fs::read_to_string(&file).unwrap(), unreadable);
    }

    #[test_case(None, true ; "to_a_node_that_never_held_the_note")]
    #[test_case(Some(ERASED - 1), true ; "to_a_node_that_applied_an_older_forget")]
    #[test_case(Some(ERASED), false ; "never_to_a_node_that_applied_it")]
    fn a_manifest_sends_a_forget(applied: Option<u64>, sent: bool) {
        let hub = Hub::new();
        for body in [BODY, EDIT] {
            hub.written(body);
        }
        let erased = hub.forgotten();
        assert_eq!(erased, ERASED);
        let held = Held {
            version: None,
            erased: applied,
        };

        let planned = hub.planned(&[(NAME, held)]);

        let forget = Planned::Forgotten {
            name: NAME.to_owned(),
            version: erased,
        };
        assert_eq!(planned.contains(&forget), sent, "{planned:?}");
    }

    #[test]
    fn a_manifest_sends_forgets_before_notes_and_skips_what_the_node_holds() {
        let hub = Hub::new();
        let held = hub.written(BODY);
        let erased = hub.forgotten();
        let recreated = hub.written(EDIT);

        let stale = hub.planned(&[(NAME, holding(held))]);
        let current = hub.planned(&[(
            NAME,
            Held {
                version: Some(recreated),
                erased: Some(erased),
            },
        )]);

        assert_eq!(
            stale,
            [
                Planned::Forgotten {
                    name: NAME.to_owned(),
                    version: erased
                },
                Planned::Note(NAME.to_owned()),
            ]
        );
        assert!(current.is_empty(), "{current:?}");
    }

    struct Node {
        _root: TempDir,
        state: StateDir,
        sync: NodeSync,
    }

    impl Node {
        fn new() -> Self {
            let root = tempdir().unwrap();
            let state = StateDir::from_path(root.path().to_path_buf());
            let sync = NodeSync::open(state.clone(), HUB.to_owned()).unwrap();
            let node = Self {
                _root: root,
                state,
                sync,
            };
            node.accept(HUB);
            node
        }

        fn accept(&self, hub: &str) {
            self.store()
                .journal()
                .accept_collection(COLLECTION, hub, 0)
                .unwrap();
        }

        fn store(&self) -> Arc<MemoryStore> {
            store(&self.state)
        }

        fn file(&self) -> Option<String> {
            self.store().file(NAME).unwrap()
        }

        fn write(&self, body: &str) {
            self.store()
                .write(NAME, body, &EntryOrigin::External)
                .unwrap();
        }

        fn outbox(&self) -> Vec<Queued> {
            self.sync.outbox(&collection()).unwrap()
        }

        fn mirror(&self) -> Mirrored {
            self.store()
                .journal()
                .mirrored(COLLECTION)
                .unwrap()
                .remove(NAME)
                .unwrap_or_default()
        }

        /// Queues what changed and freezes the oldest change, answering its
        /// frame.
        fn sent(&self) -> SyncFrame {
            self.sync.collect(&collection()).unwrap();
            self.sync
                .freeze(&collection(), self.outbox()[0].id)
                .unwrap()
                .unwrap()
        }
    }

    #[test]
    fn a_migrated_note_syncs_once_under_its_lowercase_name() {
        let node = Node::new();
        let dir = collection_dir(&node.state, &collection());
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("Release.md"), BODY).unwrap();
        let SyncFrame::Change {
            name,
            body,
            id,
            base,
            ..
        } = node.sent()
        else {
            panic!();
        };
        assert_eq!(name, NAME);
        let hub = Hub::new();
        let frames = hub.send(id, base, body.as_deref(), false);
        assert_eq!(hub.files()[NAME], BODY);
        assert_eq!(hub.planned(&[]), [Planned::Note(name)]);
        let SyncFrame::Applied {
            version, sibling, ..
        } = answer(&frames)
        else {
            panic!("{frames:?}");
        };
        node.sync
            .settle(
                &collection(),
                id,
                &Settle::Taken(Answer { version, sibling }),
            )
            .unwrap();
        node.sync.collect(&collection()).unwrap();
        assert!(node.outbox().is_empty());
    }

    #[test]
    fn a_collection_made_here_is_written_at_once_and_asked_of_the_hub_until_it_answers() {
        let root = tempdir().unwrap();
        let state = StateDir::from_path(root.path().to_path_buf());
        let sync = NodeSync::open(state.clone(), HUB.to_owned()).unwrap();

        request_create(
            &state,
            &collection(),
            &CollectionDraft::default(),
            CreatedBy::Agent,
            GENERAL,
        )
        .unwrap();
        store(&state)
            .write(NAME, BODY, &EntryOrigin::External)
            .unwrap();
        let asked = sync.creates().unwrap();
        let again = sync.creates().unwrap();
        sync.not_created(COLLECTION, CreateRefusal::NameTaken)
            .unwrap();

        assert!(
            matches!(&asked[..], [SyncFrame::Create { collection }] if collection.name == COLLECTION && collection.origin_node.is_none()),
            "{asked:?}"
        );
        assert_eq!(again, asked);
        assert!(sync.creates().unwrap().is_empty());
        assert_eq!(store(&state).file(NAME).unwrap().as_deref(), Some(BODY));
        assert!(!sync.accepted().unwrap().contains(COLLECTION));
    }

    #[test]
    fn a_collection_made_anew_meanwhile_is_asked_for_in_its_space() {
        let (hub, node) = (Hub::new(), Node::new());
        let hub_journal = MemoryJournal::open(&hub.state).unwrap();
        let space = hub_journal.spaces().made(ASKED);
        let sent = hub_journal.spaces().tree_for(NODE).unwrap();
        let journal = MemoryJournal::open(&node.state).unwrap();
        journal.spaces().install(HUB, &sent).unwrap();
        let request = |journal: &MemoryJournal, everywhere, space| {
            let draft = CollectionDraft {
                everywhere,
                ..CollectionDraft::default()
            };
            let collections = journal.collections();
            collections
                .request(&asked(), &draft, CreatedBy::Agent, space)
                .unwrap()
        };
        let old = request(&journal, false, GENERAL);
        fault::at(Fault::SpacesRead, move || {
            let collections = journal.collections();
            collections
                .retire(&asked().scope(), old.revision, || Ok(()))
                .unwrap();
            request(&journal, true, space);
            Ok(())
        });

        let asked_for = || match &node.sync.creates().unwrap()[..] {
            [SyncFrame::Create { collection }] => (collection.everywhere, collection.space),
            frames => panic!("{frames:?}"),
        };
        assert_eq!(
            [asked_for(), asked_for()],
            [(false, None), (true, Some(space))]
        );
    }

    #[test]
    fn a_collection_made_anew_in_another_space_joins_no_former_one_on_the_hub() {
        let (hub, node) = (Hub::new(), Node::new());
        let [hub_journal, journal] =
            [&hub.state, &node.state].map(|state| MemoryJournal::open(state).unwrap());
        let space = hub_journal.spaces().made(ASKED);
        let sent = hub_journal.spaces().tree_for(NODE).unwrap();
        journal.spaces().install(HUB, &sent).unwrap();
        let rows = journal.collections();
        let request = |space| {
            let draft = CollectionDraft::default();
            rows.request(&asked(), &draft, CreatedBy::Agent, space)
                .unwrap()
        };
        let asked_for = || match node.sync.creates().unwrap().pop() {
            Some(SyncFrame::Create { collection }) => collection,
            frame => panic!("{frame:?}"),
        };

        let former = request(GENERAL);
        let created = hub.sync.create(NODE, true, &asked_for()).unwrap();
        rows.retire(&former.scope, former.revision, || Ok(()))
            .unwrap();
        request(space);
        node.sync.creates().unwrap();
        node.sync.created(ASKED, GENERAL, created.unwrap()).unwrap();

        let shared = hub.sync.shared_with(NODE).unwrap();
        assert_eq!(node.sync.adopt(&shared[&asked()]).unwrap(), None);
        assert_eq!(
            hub.sync.create(NODE, true, &asked_for()).unwrap(),
            Err(CreateRefusal::NameTaken)
        );
        let home = |journal: &MemoryJournal| {
            let spaces = journal.spaces().tree().unwrap();
            spaces.home(ItemKind::Memory, ASKED)
        };
        assert_eq!([home(&hub_journal), home(&journal)], [GENERAL, space]);
    }

    #[test_case(|_, _| {}, true ; "still_shared")]
    #[test_case(|sync, waiting| sync.removed(waiting).unwrap(), false ; "removed_meanwhile")]
    #[test_case(|sync, _| drop(sync.welcomed(&[]).unwrap()), false ; "missing_in_the_next_welcome")]
    fn a_collection_waits_for_its_space_and_holds_up_no_other(
        meanwhile: fn(&NodeSync, &Collection),
        adopted: bool,
    ) {
        let (hub, node) = (Hub::new(), Node::new());
        let [hub_journal, journal] =
            [&hub.state, &node.state].map(|state| MemoryJournal::open(state).unwrap());
        let install = || {
            let sent = hub_journal.spaces().tree_for(NODE).unwrap();
            journal.spaces().install(HUB, &sent).unwrap();
        };
        install();
        let space = hub_journal.spaces().made(ASKED);
        let draft = CollectionDraft::default();
        hub_journal
            .collections()
            .create_for(&asked(), draft, CreatedBy::Agent, space, NODE)
            .unwrap();
        let shared = hub.sync.shared_with(NODE).unwrap();
        let shared = [asked(), collection()].map(|collection| shared[&collection].clone());

        let synced = node.sync.welcomed(&shared).unwrap();
        assert_eq!(synced, [collection()].into());
        assert!(node.sync.adopt_waiting().unwrap().is_empty());
        meanwhile(&node.sync, &asked());
        install();

        let expected = adopted.then(asked).into_iter().collect();
        assert_eq!(node.sync.adopt_waiting().unwrap(), expected);
        let home = journal
            .spaces()
            .tree()
            .unwrap()
            .home(ItemKind::Memory, ASKED);
        assert_eq!(home == space, adopted);
    }

    /// The `default` that `hub` shares with [`NODE`], and the space it is in.
    fn fallback_in_a_space(hub: &Hub) -> (SharedMeta, SpaceId) {
        let journal = MemoryJournal::open(&hub.state).unwrap();
        let space = journal.spaces().made(ASKED);
        let fallback = Collection::fallback();
        journal
            .spaces()
            .set_home(ItemKind::Memory, fallback.as_str(), space, HUB)
            .unwrap();
        hub.sync.share(&fallback, NODE).unwrap();
        let shared = hub.sync.shared_with(NODE).unwrap();
        (shared[&fallback].clone(), space)
    }

    /// The user can put a file into the folder by hand. The journal leaves out
    /// one that is hidden, too large or no text.
    #[test_case(NAME, BODY.into() ; "a_note")]
    #[test_case(".env", BODY.into() ; "a_hidden_one")]
    #[test_case(NAME, vec![b'x'; MAX_ENTRY_BODY_BYTES + 1] ; "one_over_the_limit")]
    #[test_case(NAME, vec![u8::MAX] ; "one_that_is_no_text")]
    fn a_default_with_a_file_nobody_read_yet_stays_out_of_another_space(name: &str, file: Vec<u8>) {
        let (hub, node) = (Hub::new(), Node::new());
        let (shared, _) = fallback_in_a_space(&hub);
        let fallback = Collection::fallback();
        let notes = collection_dir(&node.state, &fallback);
        fs::create_dir_all(&notes).unwrap();
        fs::write(notes.join(name), file).unwrap();

        assert_eq!(node.sync.adopt(&shared).unwrap(), None);
        let journal = MemoryJournal::open(&node.state).unwrap();
        assert_eq!(
            journal.refused_creates().unwrap(),
            [(fallback.to_string(), CreateRefusal::NameTaken.to_string())]
        );
    }

    /// It would lose its description for nothing if the hub took the one it has
    /// back before the space arrived.
    #[test]
    fn a_default_makes_way_once_the_space_of_the_one_of_a_hub_is_here() {
        let (hub, node) = (Hub::new(), Node::new());
        let [hub_journal, journal] =
            [&hub.state, &node.state].map(|state| MemoryJournal::open(state).unwrap());
        let install = || {
            let sent = hub_journal.spaces().tree_for(NODE).unwrap();
            journal.spaces().install(HUB, &sent).unwrap();
        };
        install();
        let (shared, _) = fallback_in_a_space(&hub);
        let fallback = Collection::fallback();
        let rows = journal.collections();
        rows.ensure_shared(&fallback, CreatedBy::System, None)
            .unwrap();
        let own = rows.get(&fallback.scope()).unwrap();

        assert_eq!(node.sync.adopt(&shared).unwrap(), None);
        assert_eq!(rows.get(&fallback.scope()).unwrap(), own);
        install();
        assert_eq!(node.sync.adopt_waiting().unwrap(), [fallback].into());
    }

    /// Nobody could move the one of a managed machine out of the way.
    #[test_case(true ; "the_hub_that_manages_the_machine")]
    #[test_case(false ; "another_hub")]
    fn a_default_that_holds_no_file_makes_way_for_the_one_of_a_hub(manages: bool) {
        let (hub, node) = (Hub::new(), Node::new());
        let (shared, space) = fallback_in_a_space(&hub);
        let journal = MemoryJournal::open(&node.state).unwrap();
        if manages {
            let hub_journal = MemoryJournal::open(&hub.state).unwrap();
            let sent = hub_journal.spaces().tree_for(NODE).unwrap();
            journal.spaces().install(HUB, &sent).unwrap();
        }
        let fallback = Collection::fallback();
        journal
            .collections()
            .ensure_shared(&fallback, CreatedBy::System, None)
            .unwrap();
        let own = MemoryStore::global(&node.state, &fallback).unwrap();
        own.write(NAME, BODY, &EntryOrigin::External).unwrap();
        own.delete(NAME, &EntryOrigin::External).unwrap();

        assert_eq!(node.sync.adopt(&shared).unwrap(), Some(fallback.clone()));

        let home = if manages { space } else { GENERAL };
        let tree = journal.spaces().tree().unwrap();
        assert_eq!(tree.home(ItemKind::Memory, fallback.as_str()), home);
        assert_eq!(journal.len(&fallback.scope()).unwrap() == 0, manages);
    }

    #[test]
    fn a_node_never_applies_an_older_version_than_it_holds() {
        let node = Node::new();
        node.sync
            .apply(&collection(), NAME, 5, None, Some(EDIT))
            .unwrap();

        node.sync
            .apply(&collection(), NAME, 3, None, Some(BODY))
            .unwrap();
        node.sync.forgotten(&collection(), NAME, 4).unwrap();

        assert_eq!(node.file().as_deref(), Some(EDIT));
    }

    #[test_case(false, Some(BODY) ; "a_file_that_went_comes_back")]
    #[test_case(true, None ; "a_delete_made_on_purpose_stays")]
    fn a_held_version_sent_again(on_purpose: bool, kept: Option<&str>) {
        let node = Node::new();
        node.sync
            .apply(&collection(), NAME, 2, None, Some(BODY))
            .unwrap();
        match on_purpose {
            true => {
                node.store().delete(NAME, &EntryOrigin::External).unwrap();
            }
            false => {
                fs::remove_file(collection_dir(&node.state, &collection()).join(NAME)).unwrap();
            }
        }

        node.sync
            .apply(&collection(), NAME, 2, None, Some(BODY))
            .unwrap();

        assert_eq!(node.file().as_deref(), kept);
    }

    #[test]
    fn a_manifest_names_a_file_that_went_as_missing() {
        let node = Node::new();
        node.sync
            .apply(&collection(), NAME, 2, None, Some(BODY))
            .unwrap();
        fs::remove_file(collection_dir(&node.state, &collection()).join(NAME)).unwrap();

        let pages = node.sync.manifest(&collection()).unwrap().unwrap();

        assert!(
            matches!(&pages[..], [SyncFrame::Manifest { missing, done: true, .. }] if missing.contains(NAME)),
            "{pages:?}"
        );
    }

    #[test]
    fn a_manifest_over_a_page_goes_in_pages() {
        let node = Node::new();
        let store = node.store();
        for index in 0..=MANIFEST_PAGE {
            let mirrored = SyncLedger::Mirror {
                collection: COLLECTION.to_owned(),
                hub: HUB.to_owned(),
                name: format!("{index}.md"),
                version: 1,
                hash: None,
                restore: false,
                erased: None,
            };
            store
                .journal()
                .record_sync(store.scope(), &mirrored)
                .unwrap();
        }

        let pages = node.sync.manifest(&collection()).unwrap().unwrap();

        let sizes: Vec<(usize, bool)> = pages
            .iter()
            .map(|page| match page {
                SyncFrame::Manifest { held, done, .. } => (held.len(), *done),
                page => panic!("{page:?}"),
            })
            .collect();
        assert_eq!(sizes, [(MANIFEST_PAGE, false), (1, true)]);
    }

    #[test]
    fn a_forget_applied_twice_erases_once_and_a_newer_version_comes_after() {
        let node = Node::new();
        node.sync
            .apply(&collection(), NAME, 1, None, Some(BODY))
            .unwrap();

        node.sync.forgotten(&collection(), NAME, 2).unwrap();
        node.sync.forgotten(&collection(), NAME, 2).unwrap();
        node.sync
            .apply(&collection(), NAME, 3, None, Some(EDIT))
            .unwrap();

        assert_eq!(node.file().as_deref(), Some(EDIT));
        assert_eq!(node.mirror().erased, Some(2));
        assert!(
            node.store()
                .journal()
                .forget_intents(node.store().scope())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_hub_forget_of_a_note_this_node_never_had_keeps_it_as_a_new_one() {
        let node = Node::new();
        node.write(BODY);
        node.sync.collect(&collection()).unwrap();

        node.sync.forgotten(&collection(), NAME, ERASED).unwrap();

        assert_eq!(node.file().as_deref(), Some(BODY));
        assert_eq!(node.mirror().erased, Some(ERASED));
        let frame = node
            .sync
            .freeze(&collection(), node.outbox()[0].id)
            .unwrap()
            .unwrap();
        assert!(
            matches!(&frame, SyncFrame::Change { base: Some(ERASED), body: Some(body), .. } if body == BODY),
            "{frame:?}"
        );
    }

    #[test]
    fn a_hub_forget_waits_while_a_change_of_the_note_is_on_its_way() {
        let node = Node::new();
        node.sync
            .apply(&collection(), NAME, 1, None, Some(BODY))
            .unwrap();
        node.write(EDIT);
        node.sent();

        node.sync.forgotten(&collection(), NAME, 2).unwrap();

        assert_eq!(node.file().as_deref(), Some(EDIT));
        assert_eq!(node.mirror().erased, None);
    }

    #[test]
    fn a_node_forget_waiting_for_the_hub_keeps_the_note_written_after_it() {
        let node = Node::new();
        node.sync
            .apply(&collection(), NAME, 1, None, Some(BODY))
            .unwrap();
        node.store().forget(NAME).unwrap();
        node.write(EDIT);
        node.sync.collect(&collection()).unwrap();

        node.sync.forgotten(&collection(), NAME, 2).unwrap();

        let outbox = node.outbox();
        assert_eq!(node.file().as_deref(), Some(EDIT));
        assert!(outbox[0].forget);
        assert_eq!(outbox[1].hash, Some(text_hash(EDIT)));
    }

    #[test]
    fn a_forget_made_here_drops_the_edits_of_the_note_not_yet_sent() {
        let node = Node::new();
        node.sync
            .apply(&collection(), NAME, 1, None, Some(BODY))
            .unwrap();
        node.write(EDIT);
        node.sync.collect(&collection()).unwrap();

        node.store().forget(NAME).unwrap();

        let outbox = node.outbox();
        assert_eq!(outbox.len(), 1, "{outbox:?}");
        assert!(outbox[0].forget);
    }

    #[test]
    fn an_edit_kept_beside_as_a_sibling_is_forgotten_too_when_its_note_is() {
        let node = Node::new();
        node.sync
            .apply(&collection(), NAME, 1, None, Some(BODY))
            .unwrap();
        node.write(EDIT);
        let SyncFrame::Change { id, .. } = node.sent() else {
            panic!("a change");
        };
        node.store().forget(NAME).unwrap();
        let kept = Answer {
            version: None,
            sibling: Some(Sibling {
                name: SIBLING.to_owned(),
                version: ERASED,
            }),
        };

        node.sync
            .settle(&collection(), id, &Settle::Taken(kept))
            .unwrap();

        let forgets: Vec<String> = node
            .outbox()
            .into_iter()
            .filter(|change| change.forget)
            .map(|change| change.name)
            .collect();
        assert_eq!(forgets, [NAME, SIBLING]);
    }

    #[test]
    fn a_second_edit_of_a_note_waits_until_the_first_is_answered() {
        let node = Node::new();
        node.write(BODY);
        let SyncFrame::Change { id, .. } = node.sent() else {
            panic!("a change");
        };
        node.write(EDIT);
        node.sync.collect(&collection()).unwrap();
        let second = node.outbox()[1].id;

        let held_back = node.sync.freeze(&collection(), second).unwrap();
        let taken = Answer {
            version: Some(1),
            sibling: None,
        };
        node.sync
            .settle(&collection(), id, &Settle::Taken(taken))
            .unwrap();
        let released = node.sync.freeze(&collection(), second).unwrap();

        assert_eq!(held_back, None);
        assert!(
            matches!(&released, Some(SyncFrame::Change { base: Some(1), .. })),
            "{released:?}"
        );
    }

    #[test]
    fn accepting_from_another_hub_ends_what_the_first_hub_may_change() {
        let node = Node::new();
        node.sync
            .apply(&collection(), NAME, 1, None, Some(BODY))
            .unwrap();
        node.write(EDIT);
        node.sync.collect(&collection()).unwrap();
        let queued = node.outbox()[0].id;

        node.accept(OTHER_HUB);
        node.sync
            .apply(&collection(), NAME, 2, None, Some(OTHER_EDIT))
            .unwrap();
        node.sync.forgotten(&collection(), NAME, ERASED).unwrap();

        assert_eq!(node.file().as_deref(), Some(EDIT));
        assert!(node.outbox().is_empty());
        assert_eq!(node.mirror(), Mirrored::default());
        assert_eq!(node.sync.freeze(&collection(), queued).unwrap(), None);
        assert!(
            !node
                .sync
                .settle(&collection(), queued, &Settle::Dropped)
                .unwrap()
        );
    }

    #[test]
    fn an_edit_made_here_is_queued_before_the_hub_version_replaces_it() {
        let node = Node::new();
        node.sync
            .apply(&collection(), NAME, 1, None, Some(BODY))
            .unwrap();
        node.write(EDIT);

        node.sync
            .apply(&collection(), NAME, 2, None, Some(OTHER_EDIT))
            .unwrap();

        assert_eq!(node.file().as_deref(), Some(OTHER_EDIT));
        let frame = node
            .sync
            .freeze(&collection(), node.outbox()[0].id)
            .unwrap()
            .unwrap();
        assert!(
            matches!(&frame, SyncFrame::Change { base: Some(1), body: Some(body), .. } if body == EDIT),
            "{frame:?}"
        );
    }

    #[test]
    fn a_hub_version_leaves_a_file_the_node_cannot_read() {
        let node = Node::new();
        node.sync
            .apply(&collection(), NAME, 1, None, Some(BODY))
            .unwrap();
        let file = collection_dir(&node.state, &collection()).join(NAME);
        let unreadable = "x".repeat(MAX_ENTRY_BODY_BYTES + 1);
        fs::write(&file, &unreadable).unwrap();

        node.sync
            .apply(&collection(), NAME, 2, None, Some(EDIT))
            .unwrap();

        assert_eq!(fs::read_to_string(&file).unwrap(), unreadable);
    }

    #[cfg(unix)]
    #[test]
    fn a_note_reached_through_a_link_is_never_written_through() {
        let node = Node::new();
        node.sync
            .apply(&collection(), "seed.md", 1, None, Some(BODY))
            .unwrap();
        let outside = tempdir().unwrap();
        let target = outside.path().join("target.md");
        fs::write(&target, BODY).unwrap();
        let dir = collection_dir(&node.state, &collection());
        std::os::unix::fs::symlink(&target, dir.join(NAME)).unwrap();

        node.sync
            .apply(&collection(), NAME, 2, None, Some(EDIT))
            .unwrap();

        assert_eq!(fs::read_to_string(&target).unwrap(), BODY);
    }

    fn change(id: u64, base: Option<u64>, body: Option<&str>, forget: bool) -> NodeChange {
        NodeChange {
            epoch: 1,
            id,
            low: id,
            collection: collection(),
            name: NAME.to_owned(),
            base,
            body: body.map(str::to_owned),
            forget,
        }
    }

    /// Every body note `name` of `store` ever had in its journal, blanked
    /// ones included.
    fn bodies(store: &MemoryStore, name: &str) -> Vec<String> {
        let journal = store.journal();
        let seqs: Vec<u64> = journal
            .entries(store.scope(), 0)
            .unwrap()
            .into_iter()
            .filter(|entry| entry.name == name)
            .map(|entry| entry.seq)
            .collect();
        journal
            .bodies(store.scope(), &seqs)
            .unwrap()
            .into_iter()
            .map(|entry| entry.body)
            .collect()
    }

    #[test_case(false ; "left")]
    #[test_case(true ; "left_and_shared_again")]
    fn a_send_planned_before_the_node_left_stops_at_its_next_batch(shared_again: bool) {
        let hub = Hub::new();
        hub.written(BODY);
        let Plan { epoch, planned, .. } = hub
            .sync
            .manifest(NODE, &collection(), &BTreeMap::new(), &BTreeSet::new())
            .unwrap()
            .unwrap();
        let first = hub
            .sync
            .frames(NODE, epoch, &collection(), &planned)
            .unwrap();

        hub.sync.unshare(&collection(), NODE).unwrap();
        if shared_again {
            hub.sync.share(&collection(), NODE).unwrap();
        }
        let next = hub
            .sync
            .frames(NODE, epoch, &collection(), &planned)
            .unwrap();

        assert!(first.is_some_and(|frames| !frames.is_empty()));
        assert_eq!(next, None);
    }

    #[derive(Debug, Clone, Copy)]
    enum Occupant {
        #[cfg(unix)]
        Link,
        Folder,
    }

    /// Puts `occupant` where note file `path` was: a link to `outside`, or
    /// a folder.
    fn occupy(path: &Path, occupant: Occupant, outside: &Path) {
        fs::remove_file(path).unwrap();
        fs::write(outside, OTHER_EDIT).unwrap();
        match occupant {
            #[cfg(unix)]
            Occupant::Link => symlink(outside, path).unwrap(),
            Occupant::Folder => fs::create_dir(path).unwrap(),
        }
    }

    /// Whether `occupant` is still at `path` as [`occupy`] left it, and
    /// `outside` untouched.
    fn still_occupied(path: &Path, occupant: Occupant, outside: &Path) -> bool {
        let kind = fs::symlink_metadata(path).unwrap().file_type();
        fs::read_to_string(outside).unwrap() == OTHER_EDIT
            && match occupant {
                #[cfg(unix)]
                Occupant::Link => kind.is_symlink(),
                Occupant::Folder => kind.is_dir(),
            }
    }

    #[cfg_attr(unix, test_case(Occupant::Link ; "a_link"))]
    #[test_case(Occupant::Folder ; "a_folder")]
    fn a_hub_leaves_a_note_name_holding_what_it_cannot_read_and_syncs_the_rest(occupant: Occupant) {
        let hub = Hub::new();
        let held = hub.written(BODY);
        let store = hub.store();
        store
            .write(OTHER_NAME, BODY, &EntryOrigin::External)
            .unwrap();
        hub.sync.refresh(&collection()).unwrap();
        let outside = tempdir().unwrap();
        let target = outside.path().join(NAME);
        let path = collection_dir(&hub.state, &collection()).join(NAME);
        occupy(&path, occupant, &target);

        store
            .write(OTHER_NAME, EDIT, &EntryOrigin::External)
            .unwrap();
        hub.sync.refresh(&collection()).unwrap();

        assert!(still_occupied(&path, occupant, &target));
        let row = hub.row();
        assert_eq!((row.version, row.body.as_deref()), (held, Some(BODY)));
        let other = store
            .journal()
            .synced_note(COLLECTION, OTHER_NAME)
            .unwrap()
            .unwrap();
        assert_eq!(other.body.as_deref(), Some(EDIT));
    }

    #[cfg_attr(unix, test_case(Occupant::Link ; "a_link"))]
    #[test_case(Occupant::Folder ; "a_folder")]
    fn a_node_never_counts_a_note_name_holding_what_it_cannot_read_as_missing(occupant: Occupant) {
        let node = Node::new();
        node.sync
            .apply(&collection(), NAME, 2, None, Some(BODY))
            .unwrap();
        let outside = tempdir().unwrap();
        let target = outside.path().join(NAME);
        let path = collection_dir(&node.state, &collection()).join(NAME);
        occupy(&path, occupant, &target);

        let pages = node.sync.manifest(&collection()).unwrap().unwrap();
        node.sync
            .apply(&collection(), NAME, 2, None, Some(BODY))
            .unwrap();

        assert!(
            matches!(&pages[..], [SyncFrame::Manifest { missing, done: true, .. }] if missing.is_empty()),
            "{pages:?}"
        );
        assert!(still_occupied(&path, occupant, &target));
    }

    /// A change of the note was on its way when the hub's Forget came, the
    /// hub made the note anew, then refused the change, and sent the new
    /// note again after the next manifest.
    #[test]
    fn a_note_made_anew_after_a_forget_held_back_keeps_no_forgotten_text() {
        let node = Node::new();
        node.sync
            .apply(&collection(), NAME, 1, None, Some(BODY))
            .unwrap();
        node.write(EDIT);
        let SyncFrame::Change { id, .. } = node.sent() else {
            panic!("a change");
        };

        node.sync.forgotten(&collection(), NAME, 2).unwrap();
        node.sync
            .apply(&collection(), NAME, 3, Some(2), Some(OTHER_EDIT))
            .unwrap();
        node.sync
            .settle(&collection(), id, &Settle::Dropped)
            .unwrap();
        node.sync
            .apply(&collection(), NAME, 3, Some(2), Some(OTHER_EDIT))
            .unwrap();

        assert_eq!(node.file().as_deref(), Some(OTHER_EDIT));
        let bodies = bodies(&node.store(), NAME);
        assert!(
            !bodies.iter().any(|body| body == BODY || body == EDIT),
            "{bodies:?}"
        );
    }

    #[test]
    fn a_sibling_of_a_forgotten_note_that_reached_this_node_is_erased_here_too() {
        let node = Node::new();
        node.sync
            .apply(&collection(), NAME, 1, None, Some(BODY))
            .unwrap();
        node.write(EDIT);
        let SyncFrame::Change { id, .. } = node.sent() else {
            panic!("a change");
        };
        node.store().forget(NAME).unwrap();
        node.sync
            .apply(&collection(), SIBLING, ERASED, None, Some(EDIT))
            .unwrap();
        let kept = Answer {
            version: None,
            sibling: Some(Sibling {
                name: SIBLING.to_owned(),
                version: ERASED,
            }),
        };

        node.sync
            .settle(&collection(), id, &Settle::Taken(kept))
            .unwrap();

        let store = node.store();
        assert_eq!(store.file(SIBLING).unwrap(), None);
        let bodies = bodies(&store, SIBLING);
        assert!(!bodies.iter().any(|body| body == EDIT), "{bodies:?}");
        assert!(
            node.outbox()
                .iter()
                .any(|queued| queued.forget && queued.name == SIBLING)
        );
    }

    /// The node's edit sent before its note was forgotten here, kept by the
    /// hub as conflict sibling `sibling`, as the answer `settle` names it.
    fn sibling_answered(node: &Node, sibling: &str) {
        node.sync
            .apply(&collection(), NAME, 1, None, Some(BODY))
            .unwrap();
        node.write(EDIT);
        let SyncFrame::Change { id, .. } = node.sent() else {
            panic!("a change");
        };
        node.store().forget(NAME).unwrap();
        let kept = Answer {
            version: None,
            sibling: Some(Sibling {
                name: sibling.to_owned(),
                version: ERASED,
            }),
        };
        node.sync
            .settle(&collection(), id, &Settle::Taken(kept))
            .unwrap();
    }

    #[test]
    fn a_late_answer_spares_a_newer_version_of_the_sibling_it_names() {
        let node = Node::new();
        node.sync
            .apply(&collection(), SIBLING, ERASED, None, Some(EDIT))
            .unwrap();
        node.sync
            .apply(&collection(), SIBLING, ERASED + 1, None, Some(OTHER_EDIT))
            .unwrap();

        sibling_answered(&node, SIBLING);

        assert_eq!(
            node.store().file(SIBLING).unwrap().as_deref(),
            Some(OTHER_EDIT)
        );
    }

    #[test_case("../escape.md" ; "outside_the_collection")]
    #[test_case("./release.md" ; "not_canonical")]
    fn an_answer_naming_a_sibling_no_note_can_be_called_forgets_nothing_more(sibling: &str) {
        let node = Node::new();

        sibling_answered(&node, sibling);

        let forgets: Vec<String> = node
            .outbox()
            .into_iter()
            .filter(|change| change.forget)
            .map(|change| change.name)
            .collect();
        assert_eq!(forgets, [NAME]);
    }

    /// What a debug build's fault points show: steps another writer races,
    /// a step that fails, and processes that die.
    #[cfg(all(debug_assertions, unix))]
    mod faults {
        use std::env;
        use std::fs;
        use std::io;
        use std::os::unix::process::ExitStatusExt;
        use std::path::{Path, PathBuf};
        use std::process::{self, Command};

        use caudra_storage::StateDir;
        use caudra_storage::fault::{self, Fault};
        use caudra_storage::memory_journal::{EntryOrigin, MemoryJournal};
        use caudra_storage::memory_sync::Queued;
        use test_case::test_case;

        use super::super::{HubSync, SyncFrame, text_hash};
        use super::{
            BODY, COLLECTION, EDIT, HUB, Hub, LABEL, NAME, NODE, Node, OP, OTHER_EDIT, OTHER_HUB,
            answer, change, collection,
        };
        use crate::memory::store::collection_dir;

        const STOPPED: &str = "a test stopped the step there";
        const FRONTED_BODY: &str =
            "---\ndescription: How we release\n---\n# Release\nTag from main.";
        const FRONTED_EDIT: &str =
            "---\ndescription: How we release\n---\n# Release\nTag from a release branch.";
        const DYING_ROOT_ENV: &str = "CAUDRA_MEMORY_SYNC_DYING_ROOT";
        const TEST_PREFIX: &str = "memory::sync::tests::faults::";
        /// Runs the command its arguments name with core dumps off, so a child
        /// that aborts leaves no core behind.
        const WITHOUT_CORE: &str = "ulimit -c 0; exec \"$0\" \"$@\"";
        const DIED_WRITING: &str = "a_hub_that_died_writing_a_change_puts_the_exact_note_back";
        const DIED_FORGETTING: &str =
            "a_forget_finished_late_spares_the_note_written_after_another_finished_it";

        #[test]
        fn a_sibling_cut_short_before_its_answer_is_put_back_and_made_once() {
            let hub = Hub::new();
            let base = hub.written(BODY);
            hub.written(OTHER_EDIT);
            fault::at(Fault::GroupWritten, || Err(io::Error::other(STOPPED)));

            let stopped = hub
                .sync
                .change(NODE, LABEL, &change(OP, Some(base), Some(EDIT), false));
            let between = hub.files();
            let replayed = hub.send(OP, Some(base), Some(EDIT), false);

            assert!(stopped.is_err(), "{stopped:?}");
            assert_eq!(between.len(), 1, "{between:?}");
            assert!(matches!(
                answer(&replayed),
                SyncFrame::Applied {
                    sibling: Some(_),
                    ..
                }
            ));
            assert_eq!(hub.files().values().filter(|body| *body == EDIT).count(), 1);
        }

        /// The root of the state directory this process works in until it dies,
        /// when it is the child [`died_in`] started.
        fn dying_root() -> Option<PathBuf> {
            env::var_os(DYING_ROOT_ENV).map(PathBuf::from)
        }

        /// Runs `test` again in a child process that works in the state
        /// directory at `root` and dies where the test makes it abort.
        fn died_in(test: &str, root: &Path) {
            let status = Command::new("sh")
                .args(["-c", WITHOUT_CORE])
                .arg(env::current_exe().unwrap())
                .args(["--exact", &format!("{TEST_PREFIX}{test}"), "--nocapture"])
                .env(DYING_ROOT_ENV, root)
                .status()
                .unwrap();
            assert_eq!(status.signal(), Some(libc::SIGABRT), "{status:?}");
        }

        /// The hub's sync of the state directory at `root`, with the version
        /// it holds of [`NAME`], in the child that dies.
        fn dying_hub(root: PathBuf) -> (HubSync, u64) {
            let state = StateDir::from_path(root);
            let version = MemoryJournal::open(&state)
                .unwrap()
                .synced_note(COLLECTION, NAME)
                .unwrap()
                .unwrap()
                .version;
            (HubSync::open(state).unwrap(), version)
        }

        #[test]
        fn a_hub_that_died_writing_a_change_puts_the_exact_note_back() {
            if let Some(root) = dying_root() {
                let (sync, base) = dying_hub(root);
                fault::at(Fault::GroupWritten, || process::abort());
                sync.change(
                    NODE,
                    LABEL,
                    &change(OP, Some(base), Some(FRONTED_EDIT), false),
                )
                .unwrap();
                return;
            }
            let hub = Hub::new();
            let base = hub.written(FRONTED_BODY);

            died_in(DIED_WRITING, hub.state.path());
            let read_meanwhile = hub.sync.note(&collection(), NAME).unwrap();
            let store = hub.store();
            store.journal().lapse_pending(store.scope()).unwrap();
            store.recover().unwrap();

            assert_eq!(read_meanwhile, None);
            let file = collection_dir(&hub.state, &collection()).join(NAME);
            assert_eq!(fs::read_to_string(file).unwrap(), FRONTED_BODY);
            assert_eq!(hub.version(), base);
        }

        /// Takes a node's Forget of [`NAME`] on the hub at `root` and dies once
        /// its intent is committed.
        fn die_forgetting(root: PathBuf) {
            let (sync, base) = dying_hub(root);
            fault::at(Fault::ForgetIntended, || process::abort());
            sync.change(NODE, LABEL, &change(OP, Some(base), None, true))
                .unwrap();
        }

        #[test_case(false, None ; "is_finished_once_the_hub_runs_again")]
        #[test_case(true, None ; "finishes_after_the_node_left")]
        fn a_node_forget_cut_short_by_a_dying_hub(left: bool, kept: Option<&str>) {
            if let Some(root) = dying_root() {
                return die_forgetting(root);
            }
            let hub = Hub::new();
            hub.written(BODY);

            died_in(DIED_FORGETTING, hub.state.path());
            if left {
                hub.sync.unshare(&collection(), NODE).unwrap();
            }
            hub.sync.refresh(&collection()).unwrap();

            assert_eq!(hub.store().file(NAME).unwrap().as_deref(), kept);
        }

        #[test]
        fn a_forget_finished_late_spares_the_note_written_after_another_finished_it() {
            if let Some(root) = dying_root() {
                return die_forgetting(root);
            }
            let hub = Hub::new();
            hub.written(BODY);
            died_in(DIED_FORGETTING, hub.state.path());
            let store = hub.store();
            let late = store.journal().forget_intents(store.scope()).unwrap();

            store.finish_forgets().unwrap();
            hub.written(EDIT);
            let file = collection_dir(&hub.state, &collection()).join(NAME);
            for intent in &late {
                store
                    .journal()
                    .finish_forget(store.scope(), intent, || fs::remove_file(&file))
                    .unwrap();
            }

            assert_eq!(late.len(), 1, "{late:?}");
            assert_eq!(store.file(NAME).unwrap().as_deref(), Some(EDIT));
        }

        #[derive(Debug, Clone, Copy)]
        enum Meanwhile {
            Forget,
            OtherHub,
            AcceptedAgain,
        }

        /// Another connection to the journal changes what a node's sync read
        /// before it queues it.
        #[test_case(Meanwhile::Forget ; "a_forget")]
        #[test_case(Meanwhile::OtherHub ; "an_acceptance_from_another_hub")]
        #[test_case(Meanwhile::AcceptedAgain ; "an_acceptance_from_the_same_hub_again")]
        fn a_note_read_for_the_hub_as_it_changes_is_never_queued(meanwhile: Meanwhile) {
            let node = Node::new();
            node.sync
                .apply(&collection(), NAME, 1, None, Some(BODY))
                .unwrap();
            node.write(EDIT);
            let (state, scope) = (node.state.clone(), node.store().scope().to_owned());
            let file = collection_dir(&node.state, &collection()).join(NAME);
            fault::at(Fault::CollectRead, move || {
                let journal = MemoryJournal::open(&state).map_err(io::Error::other)?;
                match meanwhile {
                    Meanwhile::Forget => journal
                        .forget(&scope, NAME, || fs::remove_file(&file))
                        .map(drop),
                    Meanwhile::OtherHub => journal
                        .accept_collection(COLLECTION, OTHER_HUB, 0)
                        .map(drop),
                    Meanwhile::AcceptedAgain => {
                        journal
                            .drop_mirror(&collection(), HUB)
                            .map_err(io::Error::other)?;
                        journal.accept_collection(COLLECTION, HUB, 0).map(drop)
                    }
                }
                .map_err(io::Error::other)
            });

            node.sync.collect(&collection()).unwrap();

            let edits: Vec<Queued> = node
                .outbox()
                .into_iter()
                .filter(|queued| queued.hash == Some(text_hash(EDIT)))
                .collect();
            assert!(edits.is_empty(), "{edits:?}");
        }

        #[test]
        fn a_node_forget_of_a_version_erased_meanwhile_spares_the_note_written_since() {
            let hub = Hub::new();
            let base = hub.written(BODY);
            let (state, scope) = (hub.state.clone(), hub.store().scope().to_owned());
            let file = collection_dir(&hub.state, &collection()).join(NAME);
            fault::at(Fault::ForgetIntended, move || {
                MemoryJournal::open(&state)
                    .and_then(|journal| journal.forget(&scope, NAME, || fs::remove_file(&file)))
                    .map_err(io::Error::other)?;
                fs::write(&file, EDIT)
            });

            let frames = hub.send(OP, Some(base), None, true);

            assert_eq!(hub.files().get(NAME).map(String::as_str), Some(EDIT));
            assert_eq!(
                answer(&frames),
                SyncFrame::Applied {
                    id: OP,
                    version: hub.row().erased,
                    sibling: None,
                }
            );
        }

        #[test]
        fn a_note_forgotten_as_the_hub_first_reads_it_is_never_published() {
            let hub = Hub::new();
            let store = hub.store();
            store.write(NAME, BODY, &EntryOrigin::External).unwrap();
            let (state, scope) = (hub.state.clone(), store.scope().to_owned());
            let file = collection_dir(&hub.state, &collection()).join(NAME);
            fault::at(Fault::RefreshRead, move || {
                MemoryJournal::open(&state)
                    .and_then(|journal| journal.forget(&scope, NAME, || fs::remove_file(&file)))
                    .map(drop)
                    .map_err(io::Error::other)
            });

            hub.sync.refresh(&collection()).unwrap();

            let row = store.journal().synced_note(COLLECTION, NAME).unwrap();
            assert!(row.as_ref().is_none_or(|row| row.body.is_none()), "{row:?}");
        }
    }
}
