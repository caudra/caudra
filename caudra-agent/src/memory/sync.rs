//! Global memory collections kept in step between a hub and its nodes.
//!
//! The hub holds each collection it shares and numbers every change to it,
//! Forgets included, with the collection's own version sequence. A node
//! mirrors the collections it accepted into its own
//! `<state>/global/<collection>/memories/` and queues the changes made
//! there, with the version each was based on, in an outbox in its state
//! directory. Notes are matched by name. The files stay the truth on both
//! sides, and each side keeps its own journal and summary tree; a write the
//! sync makes is journaled as [`EntryOrigin::Synced`].
//!
//! On every link a node collects its changes, then sends the version of each
//! note it holds. The hub answers with the Forgets the node has yet to apply,
//! then tombstones, then notes, and the node sends its outbox last. A Forget
//! erases every version of a note up to its own; a later version is a new
//! note that no earlier Forget touches. A file missing from a mirror, or a
//! mirror folder that is not there at all, deletes nothing: only a delete
//! made on purpose travels, as a tombstone.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use caudra_storage::StateDir;
use caudra_storage::memory_collections::{Collection, GLOBAL_DIR};
use caudra_storage::memory_journal::{
    MAX_ENTRY_BODY_BYTES, MemoryJournal, MemoryJournalError, body_hash,
};
use caudra_storage::memory_sync::{AppliedOp, Membership, Mirrored, Outgoing, SyncedNote};
use event_listener::{Event, EventListener};
use futures_lite::io::{self, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::warn;

use super::store::{MemoryError, MemoryStore, collection_dir, note_name};

/// What a `memory` channel's frames speak. Either side closes a channel
/// whose hello or welcome names another.
pub const MEMORY_SYNC_VERSION: u64 = 1;
/// A note of the journal's largest size, every byte escaped.
pub const MAX_MEMORY_FRAME: usize = 8 * 1024 * 1024;
/// How many notes one manifest frame names at most.
pub const MANIFEST_PAGE: usize = 1024;
/// How many bytes of text a node queues for one collection before it waits
/// for the hub to take some.
const MAX_OUTBOX_BYTES: u64 = 64 * 1024 * 1024;
/// How much of a note's name and of a node's label a conflict sibling's
/// name keeps.
const MAX_SIBLING_STEM: usize = 96;
const MAX_SIBLING_LABEL: usize = 32;
const LENGTH_BYTES: usize = 4;
const CONFLICT_MARK: &str = ".conflict-";
const MARKDOWN_SUFFIX: &str = ".md";
const CONFLICT_TIME: &str = "%Y%m%dT%H%M%SZ";
const LABEL_FALLBACK: &str = "node";
const CLOSED_INSIDE: &str = "the memory channel closed inside a frame";

/// Moves each time this process changes a global collection's notes.
static CHANGED: Event = Event::new();

/// Resolves once this process next changes a global collection's notes.
pub fn changed() -> EventListener {
    CHANGED.listen()
}

/// Wakes every channel of this process to sync now, as a change to the
/// notes, the members, or the accepted collections does.
pub fn tell_changed() {
    CHANGED.notify(usize::MAX);
}

/// Accepts `collection` from the one hub that offers it, and answers the
/// hubs that offer it: nothing is accepted unless exactly one does, or when
/// this machine shares the collection itself.
pub fn accept_offered(state: &StateDir, collection: &Collection) -> Result<Vec<String>, SyncError> {
    let journal = MemoryJournal::open(state)?;
    let hubs: Vec<String> = journal
        .offers()?
        .into_iter()
        .filter(|(_, offered)| offered == collection.as_str())
        .map(|(hub, _)| hub)
        .collect();
    if let [hub] = hubs.as_slice() {
        let accepted = journal.accept_collection(
            collection.as_str(),
            hub,
            Timestamp::now().as_millisecond(),
        )?;
        if accepted == Membership::OtherRole {
            return Err(SyncError::Shared(collection.to_string()));
        }
        tell_changed();
    }
    Ok(hubs)
}

/// Stops syncing `collection`, whose notes stay. False when no hub's was
/// accepted.
pub fn leave(state: &StateDir, collection: &Collection) -> Result<bool, SyncError> {
    let left = MemoryJournal::open(state)?.leave_collection(collection.as_str())?;
    tell_changed();
    Ok(left)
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
    #[error("this machine shares {0} with nodes, so it cannot also accept it from a hub")]
    Shared(String),
    #[error("this machine accepted {0} from a hub, so it cannot also share it with nodes")]
    Accepted(String),
}

/// Why the hub refused a change. Only `unavailable` passes: the node keeps
/// the change and sends it again later. It drops the others.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    /// The hub does not share the collection with the node, or the node did
    /// not accept it.
    NotMember,
    /// The change was made over a version a Forget erased.
    Forgotten,
    /// The collection's folder on the hub is missing or reached through a
    /// symbolic link.
    Unavailable,
    /// The note's name or size is not one the hub takes.
    Invalid,
    #[serde(other)]
    Unknown,
}

impl Refusal {
    pub fn retryable(self) -> bool {
        self == Self::Unavailable
    }
}

/// One frame of a `memory` channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SyncFrame {
    /// Node: the collections it accepted from this hub, and its oldest
    /// change still queued. Sent again when they change.
    Hello {
        v: u64,
        accepted: BTreeSet<String>,
        low: u64,
    },
    /// Hub: the collections it shares with the node.
    Welcome { v: u64, offered: BTreeSet<String> },
    /// Node: one page of the version of each note it holds of a collection,
    /// with the ones whose file went, which the hub sends again. The last
    /// page is `done`.
    Manifest {
        collection: String,
        held: BTreeMap<String, u64>,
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
    Note {
        collection: String,
        name: String,
        version: u64,
        body: Option<String>,
    },
    /// Hub: every note the manifest of `collection` lacked was sent.
    Synced { collection: String },
    /// Node: an edit made over version `base`, or a delete when `body` is
    /// `None`.
    Change {
        id: u64,
        collection: String,
        name: String,
        base: Option<u64>,
        body: Option<String>,
    },
    /// Node: a note forgotten here, which it held at version `base`.
    Forget {
        id: u64,
        collection: String,
        name: String,
        base: Option<u64>,
    },
    /// Hub: it took change `id`, which gave its note `version`; `None` when
    /// the change made no version of its own note.
    Applied { id: u64, version: Option<u64> },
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

/// The collections named in `names` that are valid, as a frame from the
/// other side may name any.
pub fn collections(names: &BTreeSet<String>) -> BTreeSet<Collection> {
    names
        .iter()
        .filter_map(|name| Collection::new(name).ok())
        .collect()
}

fn store(state: &StateDir, collection: &Collection) -> Result<Arc<MemoryStore>, MemoryError> {
    MemoryStore::global(state, collection, None)
}

/// Whether no symbolic link stands between the state directory and
/// `collection`'s notes, so a write another machine drives stays inside.
fn rooted(state: &StateDir, collection: &Collection) -> bool {
    let global = state.persistent_path().join(GLOBAL_DIR);
    let folder = global.join(collection.as_str());
    let confined = [global, folder, collection_dir(state, collection, None)]
        .iter()
        .all(|path| {
            !fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink())
        });
    if !confined {
        warn!(%collection, "a memory collection reached through a symbolic link does not sync");
    }
    confined
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn note(collection: &Collection, synced: SyncedNote) -> SyncFrame {
    SyncFrame::Note {
        collection: collection.to_string(),
        name: synced.name,
        version: synced.version,
        body: synced.body,
    }
}

fn forgotten(collection: &Collection, synced: &SyncedNote, version: u64) -> SyncFrame {
    SyncFrame::Forgotten {
        collection: collection.to_string(),
        name: synced.name.clone(),
        version,
    }
}

/// `rows` as frames in the order a node applies them: Forgets, then
/// tombstones, then notes. `forget` picks the rows whose Forget the node
/// lacks, `wanted` the rows whose current version it lacks.
fn ordered(
    collection: &Collection,
    rows: Vec<SyncedNote>,
    forget: impl Fn(&SyncedNote) -> bool,
    wanted: impl Fn(&SyncedNote) -> bool,
) -> Vec<SyncFrame> {
    let mut frames: Vec<SyncFrame> = rows
        .iter()
        .filter_map(|row| {
            row.erased
                .filter(|_| forget(row))
                .map(|erased| (row, erased))
        })
        .map(|(row, erased)| forgotten(collection, row, erased))
        .collect();
    let (tombstones, notes): (Vec<_>, Vec<_>) = rows
        .into_iter()
        .filter(|row| !row.forgotten() && wanted(row))
        .partition(|row| row.body.is_none());
    frames.extend(
        tombstones
            .into_iter()
            .chain(notes)
            .map(|row| note(collection, row)),
    );
    frames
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

fn applied(id: u64, version: Option<u64>) -> Vec<SyncFrame> {
    vec![SyncFrame::Applied { id, version }]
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
/// starts with: `<stem>.conflict-<node>-<time>`, each part clipped.
fn sibling_stem(name: &str, label: &str, time: &str) -> String {
    let stem = clipped(
        name.strip_suffix(MARKDOWN_SUFFIX).unwrap_or(name),
        MAX_SIBLING_STEM,
    );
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
    format!("{stem}{CONFLICT_MARK}{node}-{time}")
}

/// The first of `<stem>.md`, `<stem>-2.md`, ... that `taken` holds not.
fn first_free(stem: &str, taken: impl Fn(&str) -> bool) -> String {
    let mut sibling = format!("{stem}{MARKDOWN_SUFFIX}");
    let mut count = 1;
    while taken(&sibling) {
        count += 1;
        sibling = format!("{stem}-{count}{MARKDOWN_SUFFIX}");
    }
    sibling
}

/// A change a node sent, as the hub takes it.
pub struct NodeChange {
    pub id: u64,
    pub collection: Collection,
    pub name: String,
    pub base: Option<u64>,
    /// The new text; `None` for a delete, and for a Forget.
    pub body: Option<String>,
    pub forget: bool,
}

/// The hub's side: the collections it shares, which it keeps in step with
/// its files. Every call reads and writes the disk and the database; one
/// runs at a time.
pub struct HubSync {
    state: StateDir,
    journal: Mutex<MemoryJournal>,
    running: Mutex<()>,
}

impl HubSync {
    pub fn open(state: StateDir) -> Result<Self, SyncError> {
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

    /// The collections shared with `node`.
    pub fn offered(&self, node: &str) -> Result<BTreeSet<String>, SyncError> {
        Ok(self.journal().sync_memberships(node)?)
    }

    /// The welcome for `node`: what it is offered.
    pub fn welcome(&self, node: &str) -> Result<SyncFrame, SyncError> {
        Ok(SyncFrame::Welcome {
            v: MEMORY_SYNC_VERSION,
            offered: self.offered(node)?,
        })
    }

    /// Drops the answers kept for the changes of `node` below `low`.
    pub fn prune(&self, node: &str, low: u64) -> Result<(), SyncError> {
        Ok(self.journal().prune_applied(node, low)?)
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
                        .filter(|_| entry.path().is_dir())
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

    /// Every note of `collection` as its file holds it, `None` while its
    /// folder is missing.
    pub fn notes(
        &self,
        collection: &Collection,
    ) -> Result<Option<BTreeMap<String, String>>, SyncError> {
        Ok(store(&self.state, collection)?.files()?)
    }

    /// Note `name` of `collection` as its file holds it.
    pub fn note(&self, collection: &Collection, name: &str) -> Result<Option<String>, SyncError> {
        Ok(store(&self.state, collection)?.file(name)?)
    }

    /// Shares `collection` with `node`, which syncs it once it accepts it
    /// too. False when it was already. Refused for a collection this
    /// machine accepted from a hub.
    pub fn share(&self, collection: &Collection, node: &str) -> Result<bool, SyncError> {
        let added = match self.journal().add_sync_member(collection.as_str(), node)? {
            Membership::OtherRole => return Err(SyncError::Accepted(collection.to_string())),
            membership => membership == Membership::Changed,
        };
        tell_changed();
        Ok(added)
    }

    /// Stops sharing `collection` with `node`, which keeps its copy. False
    /// when it was not shared.
    pub fn unshare(&self, collection: &Collection, node: &str) -> Result<bool, SyncError> {
        let removed = self
            .journal()
            .remove_sync_member(collection.as_str(), node)?;
        tell_changed();
        Ok(removed)
    }

    /// Forgets `node`, as its revocation does: it is a member of nothing.
    pub fn drop_node(&self, node: &str) -> Result<(), SyncError> {
        self.journal().drop_sync_node(node)?;
        tell_changed();
        Ok(())
    }

    fn member(&self, node: &str, collection: &Collection) -> Result<bool, SyncError> {
        Ok(self.offered(node)?.contains(collection.as_str()))
    }

    /// Takes the changes made to `collection`'s files on this machine into
    /// its versions: new and edited notes, deletes made on purpose, and
    /// Forgets. A note whose file went otherwise comes back. Nothing happens
    /// while its folder is missing.
    pub fn refresh(&self, collection: &Collection) -> Result<(), SyncError> {
        let _running = self.run();
        self.refresh_held(collection, &*store(&self.state, collection)?)
    }

    fn refresh_held(&self, collection: &Collection, store: &MemoryStore) -> Result<(), SyncError> {
        let name = collection.as_str();
        let members = store.journal().sync_members(name)?;
        if members.is_empty() || !store.available() || !rooted(&self.state, collection) {
            return Ok(());
        }
        store.reconcile()?;
        let marks = store.journal().forgotten(store.scope())?;
        let mut changed = !marks.is_empty();
        for forgotten in marks {
            store
                .journal()
                .erase_synced_note(name, store.scope(), &forgotten, None)?;
        }
        let Some(files) = store.files()? else {
            return Ok(());
        };
        let racing: HashSet<String> = store
            .journal()
            .forgotten(store.scope())?
            .into_iter()
            .collect();
        let rows: HashMap<String, SyncedNote> = store
            .journal()
            .synced_notes(name, 0)?
            .into_iter()
            .map(|row| (row.name.clone(), row))
            .collect();
        for (file, content) in files.iter().filter(|(file, _)| !racing.contains(*file)) {
            if rows.get(file).and_then(|row| row.body.as_ref()) != Some(content) {
                store
                    .journal()
                    .set_synced_note(name, file, Some(content), None)?;
                changed = true;
            }
        }
        let deleted = store.journal().deleted_on_purpose(store.scope())?;
        for row in rows
            .values()
            .filter(|row| !files.contains_key(&row.name) && !racing.contains(&row.name))
        {
            let Some(body) = &row.body else {
                continue;
            };
            if deleted.contains(&row.name) {
                store
                    .journal()
                    .set_synced_note(name, &row.name, None, None)?;
                changed = true;
            } else {
                store.write_synced(&row.name, body)?;
            }
        }
        if changed {
            tell_changed();
        }
        Ok(())
    }

    /// Every note of `collection` changed after version `after`, as frames:
    /// Forgets, then tombstones, then notes. Answers the collection's head
    /// with them.
    pub fn notes_after(
        &self,
        collection: &Collection,
        after: u64,
    ) -> Result<(u64, Vec<SyncFrame>), SyncError> {
        let journal = self.journal();
        let head = journal.sync_head(collection.as_str())?;
        let rows = journal.synced_notes(collection.as_str(), after)?;
        drop(journal);
        let frames = ordered(
            collection,
            rows,
            |row| row.erased.is_some_and(|erased| erased > after),
            |_| true,
        );
        Ok((head, frames))
    }

    /// What `node`, holding `held` of `collection` and missing the files of
    /// `missing`, lacks: the Forgets of what it holds, the tombstones of what
    /// went, every note it holds no current version of, then
    /// [`SyncFrame::Synced`]. Answers the collection's head with them.
    pub fn manifest(
        &self,
        node: &str,
        collection: &Collection,
        held: &BTreeMap<String, u64>,
        missing: &BTreeSet<String>,
    ) -> Result<Result<(u64, Vec<SyncFrame>), Refusal>, SyncError> {
        if !self.member(node, collection)? {
            return Ok(Err(Refusal::NotMember));
        }
        let _running = self.run();
        let store = store(&self.state, collection)?;
        self.refresh_held(collection, &store)?;
        let head = store.journal().sync_head(collection.as_str())?;
        let rows = store.journal().synced_notes(collection.as_str(), 0)?;
        let mut frames = ordered(
            collection,
            rows,
            |row| {
                row.erased
                    .is_some_and(|erased| held.get(&row.name).is_some_and(|held| *held < erased))
            },
            |row| match &row.body {
                None => held.get(&row.name).is_some_and(|held| *held < row.version),
                Some(_) => held.get(&row.name) != Some(&row.version) || missing.contains(&row.name),
            },
        );
        frames.push(SyncFrame::Synced {
            collection: collection.to_string(),
        });
        Ok(Ok((head, frames)))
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
        if !self.member(node, collection)? {
            return Ok(refused(id, Refusal::NotMember));
        }
        let (Ok(name), true) = (
            note_name(&change.name),
            change
                .body
                .as_ref()
                .is_none_or(|body| body.len() <= MAX_ENTRY_BODY_BYTES),
        ) else {
            return Ok(refused(id, Refusal::Invalid));
        };
        let _running = self.run();
        let store = store(&self.state, collection)?;
        if !store.available() || !rooted(&self.state, collection) {
            return Ok(refused(id, Refusal::Unavailable));
        }
        self.refresh_held(collection, &store)?;
        let op = AppliedOp {
            node,
            op: id,
            digest: digest(
                collection,
                &name,
                change.base,
                change.body.as_deref(),
                change.forget,
            ),
        };
        if let Some(version) = store.journal().applied_answer(node, id, &op.digest)? {
            return Ok(applied(id, version));
        }
        let current = store.journal().synced_note(collection.as_str(), &name)?;
        let taken = match change.forget {
            true => self.take_forget(&store, collection, &name, change.base, current, &op),
            false => self.take_change(&store, collection, &name, label, change, current, &op),
        };
        match taken {
            Ok(frames) => Ok(frames),
            Err(SyncError::Memory(MemoryError::Unavailable(_))) => {
                Ok(refused(id, Refusal::Unavailable))
            }
            Err(SyncError::Memory(
                MemoryError::InvalidName { .. } | MemoryError::TooLarge { .. },
            )) => Ok(refused(id, Refusal::Invalid)),
            Err(error) => Err(error),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn take_change(
        &self,
        store: &MemoryStore,
        collection: &Collection,
        name: &str,
        label: &str,
        change: &NodeChange,
        current: Option<SyncedNote>,
        op: &AppliedOp<'_>,
    ) -> Result<Vec<SyncFrame>, SyncError> {
        let id = change.id;
        let journal_name = collection.as_str();
        if let Some(row) = &current
            && let Some(erased) = row.erased
            && change.base.is_none_or(|base| base < erased)
        {
            return Ok(vec![
                forgotten(collection, row, erased),
                SyncFrame::Refused {
                    id,
                    code: Refusal::Forgotten,
                },
            ]);
        }
        let version = current.as_ref().map(|row| row.version);
        let live = current.as_ref().and_then(|row| row.body.as_deref());
        match (change.body.as_deref(), live) {
            (Some(body), Some(live)) if body == live => {
                store.journal().record_applied(op, version)?;
                Ok(applied(id, version))
            }
            (Some(body), Some(_)) if change.base != version => {
                let sibling = self.sibling(store, name, label)?;
                store.write_synced(&sibling, body)?;
                store.journal().set_synced_note(
                    journal_name,
                    &sibling,
                    Some(body),
                    Some((op, false)),
                )?;
                tell_changed();
                Ok(applied(id, None))
            }
            (Some(body), _) => {
                store.write_synced(name, body)?;
                let version = store.journal().set_synced_note(
                    journal_name,
                    name,
                    Some(body),
                    Some((op, true)),
                )?;
                tell_changed();
                Ok(applied(id, Some(version)))
            }
            (None, Some(_)) if change.base == version => {
                store.delete_synced(name)?;
                let version =
                    store
                        .journal()
                        .set_synced_note(journal_name, name, None, Some((op, true)))?;
                tell_changed();
                Ok(applied(id, Some(version)))
            }
            (None, Some(_)) => {
                store.journal().record_applied(op, None)?;
                Ok(applied(id, None))
            }
            (None, None) => {
                store.journal().record_applied(op, version)?;
                Ok(applied(id, version))
            }
        }
    }

    /// Takes a node's Forget of note `name`, which it held at `base`. A
    /// Forget of a version an earlier Forget erased, or of a note the node
    /// never held a version of, is already done: nothing newer goes.
    fn take_forget(
        &self,
        store: &MemoryStore,
        collection: &Collection,
        name: &str,
        base: Option<u64>,
        current: Option<SyncedNote>,
        op: &AppliedOp<'_>,
    ) -> Result<Vec<SyncFrame>, SyncError> {
        let erased = current.as_ref().and_then(|row| row.erased);
        let covered = match (base, erased) {
            (None, _) => true,
            (Some(base), Some(erased)) => base <= erased,
            (Some(_), None) => current.is_none(),
        };
        if covered {
            store.journal().record_applied(op, erased)?;
            return Ok(applied(op.op, erased));
        }
        store.forget_synced(name)?;
        let version = store.journal().erase_synced_note(
            collection.as_str(),
            store.scope(),
            name,
            Some(op),
        )?;
        tell_changed();
        Ok(applied(op.op, Some(version)))
    }

    /// A name for the sibling that keeps an edit made over a replaced
    /// version of `name`, free in both the journal and the folder.
    fn sibling(&self, store: &MemoryStore, name: &str, label: &str) -> Result<String, SyncError> {
        let time = Timestamp::now().strftime(CONFLICT_TIME).to_string();
        let journaled = store.journal().current_hashes(store.scope())?;
        Ok(first_free(&sibling_stem(name, label, &time), |sibling| {
            journaled.contains_key(sibling) || !matches!(store.file(sibling), Ok(None))
        }))
    }
}

/// A node's side, toward hub `hub`: the collections it accepted from it,
/// mirrored into its own state. Every call reads and writes the disk and
/// the database; one runs at a time in this process.
pub struct NodeSync {
    state: StateDir,
    hub: String,
    journal: Mutex<MemoryJournal>,
    running: Mutex<()>,
}

impl NodeSync {
    pub fn open(state: StateDir, hub: String) -> Result<Self, SyncError> {
        Ok(Self {
            journal: Mutex::new(MemoryJournal::open(&state)?),
            state,
            hub,
            running: Mutex::default(),
        })
    }

    fn run(&self) -> MutexGuard<'_, ()> {
        lock(&self.running)
    }

    fn journal(&self) -> MutexGuard<'_, MemoryJournal> {
        lock(&self.journal)
    }

    /// The collections this node accepted from its hub.
    pub fn accepted(&self) -> Result<BTreeSet<String>, SyncError> {
        Ok(self
            .journal()
            .accepted_collections()?
            .into_iter()
            .filter(|(_, hub)| *hub == self.hub)
            .map(|(collection, _)| collection)
            .collect())
    }

    pub fn hello(&self) -> Result<SyncFrame, SyncError> {
        Ok(SyncFrame::Hello {
            v: MEMORY_SYNC_VERSION,
            accepted: self.accepted()?,
            low: self.journal().outbox_low()?,
        })
    }

    /// Notes what the hub offers.
    pub fn offered(&self, offered: &BTreeSet<String>) -> Result<(), SyncError> {
        Ok(self.journal().set_offers(&self.hub, offered)?)
    }

    /// Queues every change made to `collection`'s mirror since it last
    /// synced: Forgets, edited and new notes, and deletes made on purpose.
    /// Nothing is collected while its folder is missing, and nothing more
    /// once the queued text passes its cap.
    pub fn collect(&self, collection: &Collection) -> Result<(), SyncError> {
        let _running = self.run();
        let store = store(&self.state, collection)?;
        if !store.available() || !rooted(&self.state, collection) {
            return Ok(());
        }
        store.reconcile()?;
        let name = collection.as_str();
        let marks = store.journal().forgotten(store.scope())?;
        for forgotten in marks {
            store
                .journal()
                .queue_forget(name, store.scope(), &forgotten)?;
        }
        let Some(files) = store.files()? else {
            return Ok(());
        };
        let journal = store.journal();
        let mirrored = journal.mirrored(name)?;
        let mut newest: HashMap<String, Outgoing> = HashMap::new();
        for change in journal.outbox(name)? {
            newest.insert(change.name.clone(), change);
        }
        let mut bytes = journal.outbox_bytes(name)?;
        for (file, content) in &files {
            let mirror = mirrored.get(file);
            let unsent = mirror.is_none_or(|mirror| mirror.hash != Some(body_hash(content)))
                && newest
                    .get(file)
                    .is_none_or(|change| change.forget || change.body.as_ref() != Some(content));
            if !unsent || note_name(file).is_err() {
                continue;
            }
            bytes += content.len() as u64;
            if bytes > MAX_OUTBOX_BYTES {
                warn!(%collection, note = %file, "memory sync outbox is full; the note waits");
                break;
            }
            journal.queue_change(
                name,
                &Outgoing {
                    id: 0,
                    name: file.clone(),
                    base: mirror.map(|mirror| mirror.version),
                    body: Some(content.clone()),
                    forget: false,
                },
            )?;
        }
        let deleted = journal.deleted_on_purpose(store.scope())?;
        for (file, mirror) in &mirrored {
            let queued = newest
                .get(file)
                .is_some_and(|change| change.forget || change.body.is_none());
            if mirror.hash.is_some()
                && !files.contains_key(file)
                && deleted.contains(file)
                && !queued
            {
                journal.queue_change(
                    name,
                    &Outgoing {
                        id: 0,
                        name: file.clone(),
                        base: Some(mirror.version),
                        body: None,
                        forget: false,
                    },
                )?;
            }
        }
        Ok(())
    }

    /// The manifest of `collection` in pages of [`MANIFEST_PAGE`] notes: the
    /// version of each note this node holds, and which of them lost their
    /// file without a delete made on purpose, so the hub sends them again.
    /// `None` while its folder is missing.
    pub fn manifest(&self, collection: &Collection) -> Result<Option<Vec<SyncFrame>>, SyncError> {
        let _running = self.run();
        let store = store(&self.state, collection)?;
        if !store.available() || !rooted(&self.state, collection) {
            return Ok(None);
        }
        let files = store.files()?.unwrap_or_default();
        let journal = store.journal();
        let deleted = journal.deleted_on_purpose(store.scope())?;
        let mirrored: BTreeMap<String, Mirrored> =
            journal.mirrored(collection.as_str())?.into_iter().collect();
        drop(journal);
        let entries: Vec<(String, Mirrored)> = mirrored.into_iter().collect();
        let mut pages: Vec<SyncFrame> = entries
            .chunks(MANIFEST_PAGE)
            .map(|page| SyncFrame::Manifest {
                collection: collection.to_string(),
                held: page
                    .iter()
                    .map(|(name, mirror)| (name.clone(), mirror.version))
                    .collect(),
                missing: page
                    .iter()
                    .filter(|(name, mirror)| {
                        mirror.hash.is_some()
                            && !files.contains_key(name)
                            && !deleted.contains(name)
                    })
                    .map(|(name, _)| name.clone())
                    .collect(),
                done: false,
            })
            .collect();
        match pages.last_mut() {
            Some(SyncFrame::Manifest { done, .. }) => *done = true,
            _ => pages.push(SyncFrame::Manifest {
                collection: collection.to_string(),
                held: BTreeMap::new(),
                missing: BTreeSet::new(),
                done: true,
            }),
        }
        Ok(Some(pages))
    }

    /// Applies the hub's Forget of every version of note `name` up to
    /// `version`: its file, every version and summary that read it, and any
    /// edit of it still queued go. Nothing happens while the folder is
    /// missing, so the next manifest asks again, nor once this node holds
    /// that version or a newer one, nor while its own Forget of the note
    /// waits, as what follows that is a new note.
    pub fn forgotten(
        &self,
        collection: &Collection,
        name: &str,
        version: u64,
    ) -> Result<(), SyncError> {
        let Ok(name) = note_name(name) else {
            return Ok(());
        };
        let _running = self.run();
        let store = store(&self.state, collection)?;
        if !store.available() || !rooted(&self.state, collection) {
            return Ok(());
        }
        let journal = store.journal();
        let held = journal
            .mirrored(collection.as_str())?
            .get(&name)
            .is_some_and(|mirror| mirror.version >= version);
        let forgetting = journal.forgetting(collection.as_str(), store.scope(), &name)?;
        drop(journal);
        if held || forgetting {
            return Ok(());
        }
        store.forget_synced(&name)?;
        store
            .journal()
            .erased_here(collection.as_str(), store.scope(), &name, version)?;
        Ok(())
    }

    /// Applies the hub's version `version` of note `name`, a tombstone when
    /// `body` is `None`, unless this node holds that version or a newer one.
    /// A held version whose file went without a delete made on purpose is
    /// written again.
    /// A change made here and not yet queued is queued first, so the hub
    /// keeps both, and a change made while this applies leaves the file to
    /// it. Nothing is applied while the folder is missing.
    pub fn apply(
        &self,
        collection: &Collection,
        name: &str,
        version: u64,
        body: Option<&str>,
    ) -> Result<(), SyncError> {
        let Ok(name) = note_name(name) else {
            return Ok(());
        };
        let store = store(&self.state, collection)?;
        if !store.available() || !rooted(&self.state, collection) {
            return Ok(());
        }
        let journal = store.journal();
        let mirror = journal.mirrored(collection.as_str())?.remove(&name);
        let forgetting = journal.forgetting(collection.as_str(), store.scope(), &name)?;
        let deleted = journal.deleted_on_purpose(store.scope())?.contains(&name);
        drop(journal);
        let file = store.file(&name)?;
        let lost = file.is_none() && !deleted && body.is_some();
        let held = mirror.as_ref().is_some_and(|mirror| {
            mirror.version > version
                || (mirror.version == version && !(lost && mirror.hash.is_some()))
        });
        if forgetting || held {
            return Ok(());
        }
        if let Some(file) = &file
            && Some(file.as_str()) != body
            && mirror
                .as_ref()
                .is_none_or(|mirror| mirror.hash != Some(body_hash(file)))
        {
            self.collect(collection)?;
        }
        let _running = self.run();
        if store.file(&name)? != file {
            return Ok(());
        }
        match body {
            Some(body) => {
                if file.as_deref() != Some(body) {
                    store.write_synced(&name, body)?;
                }
            }
            None => {
                if file.is_some() {
                    store.delete_synced(&name)?;
                }
            }
        }
        store.journal().set_mirrored(
            collection.as_str(),
            &name,
            &Mirrored {
                version,
                hash: body.map(body_hash),
            },
        )?;
        Ok(())
    }

    /// The changes of `collection` queued to send, oldest first.
    pub fn outbox(&self, collection: &Collection) -> Result<Vec<Outgoing>, SyncError> {
        Ok(self.journal().outbox(collection.as_str())?)
    }

    /// Notes that change `id` went out.
    pub fn mark_sent(&self, id: u64) -> Result<(), SyncError> {
        Ok(self.journal().mark_sent(id)?)
    }

    /// Takes the hub's answer to change `id`: taken, with the version it
    /// gave its note, or refused for good.
    pub fn answer(&self, id: u64, taken: bool, version: Option<u64>) -> Result<(), SyncError> {
        let _running = self.run();
        Ok(self.journal().answer(id, taken, version)?)
    }
}

/// Queued change `change` of `collection` as the frame that sends it.
pub fn outgoing(collection: &Collection, change: Outgoing) -> SyncFrame {
    match change.forget {
        true => SyncFrame::Forget {
            id: change.id,
            collection: collection.to_string(),
            name: change.name,
            base: change.base,
        },
        false => SyncFrame::Change {
            id: change.id,
            collection: collection.to_string(),
            name: change.name,
            base: change.base,
            body: change.body,
        },
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::fs;
    use std::sync::Arc;

    use caudra_storage::StateDir;
    use caudra_storage::memory_collections::Collection;
    use caudra_storage::memory_journal::{EntryOrigin, MAX_ENTRY_BODY_BYTES};
    use futures_lite::future::block_on;
    use futures_lite::io::Cursor;
    use tempfile::{TempDir, tempdir};
    use test_case::test_case;

    use super::{
        HubSync, LENGTH_BYTES, MAX_MEMORY_FRAME, MAX_SIBLING_LABEL, MAX_SIBLING_STEM, NodeChange,
        NodeSync, Refusal, SyncError, SyncFrame, collection_dir, first_free, read_frame,
        sibling_stem, store, write_frame,
    };
    use crate::memory::store::MemoryStore;

    const COLLECTION: &str = "team";
    const NODE: &str = "node-a";
    const LABEL: &str = "Laptop";
    const HUB: &str = "hub-a";
    const NAME: &str = "release.md";
    const BODY: &str = "# Release\nTag from main.";
    const EDIT: &str = "# Release\nTag from a release branch.";
    const OTHER_EDIT: &str = "# Release\nTag from a fork.";
    const TIME: &str = "20261125T120000Z";
    const OP: u64 = 11;

    fn collection() -> Collection {
        Collection::new(COLLECTION).unwrap()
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
            store(&self.state, &collection()).unwrap()
        }

        fn written(&self, body: &str) -> u64 {
            self.store()
                .write(NAME, body, &EntryOrigin::External)
                .unwrap();
            self.sync.refresh(&collection()).unwrap();
            self.version()
        }

        fn version(&self) -> u64 {
            self.store()
                .journal()
                .synced_note(COLLECTION, NAME)
                .unwrap()
                .unwrap()
                .version
        }

        fn send(
            &self,
            id: u64,
            base: Option<u64>,
            body: Option<&str>,
            forget: bool,
        ) -> Vec<SyncFrame> {
            self.sync
                .change(
                    NODE,
                    LABEL,
                    &NodeChange {
                        id,
                        collection: collection(),
                        name: NAME.to_owned(),
                        base,
                        body: body.map(str::to_owned),
                        forget,
                    },
                )
                .unwrap()
        }

        fn files(&self) -> BTreeMap<String, String> {
            self.sync.notes(&collection()).unwrap().unwrap()
        }
    }

    fn answer(frames: &[SyncFrame]) -> SyncFrame {
        frames.last().unwrap().clone()
    }

    #[test_case(NAME, LABEL, "release.conflict-laptop-20261125T120000Z" ; "a_plain_label")]
    #[test_case(NAME, "!!!", "release.conflict-node-20261125T120000Z" ; "a_label_with_nothing_to_keep")]
    #[test_case("notes/a b.md", "Work PC", "notes/a b.conflict-work-pc-20261125T120000Z" ; "a_name_in_a_folder")]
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
    fn a_taken_sibling_name_is_numbered_on() {
        let taken = ["a.md", "a-2.md"];

        assert_eq!(first_free("a", |name| taken.contains(&name)), "a-3.md");
    }

    #[test]
    fn a_frame_over_the_limit_is_refused_before_it_is_written() {
        let mut written = Vec::new();
        let frame = SyncFrame::Note {
            collection: COLLECTION.to_owned(),
            name: NAME.to_owned(),
            version: 1,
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
                version: Some(version)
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
        assert_eq!(
            answer(&first),
            SyncFrame::Applied {
                id: OP,
                version: None
            }
        );
        assert_eq!(answer(&replayed), answer(&first));
        assert_eq!(files[NAME], OTHER_EDIT);
        assert_eq!(files.values().filter(|body| *body == EDIT).count(), 1);
    }

    #[test_case(true, None ; "over_the_current_version_leaves_a_tombstone")]
    #[test_case(false, Some(BODY) ; "over_a_replaced_version_keeps_the_note")]
    fn a_delete(current: bool, kept: Option<&str>) {
        let hub = Hub::new();
        let first = hub.written(BODY);
        let base = match current {
            true => first,
            false => {
                hub.written(EDIT);
                hub.written(BODY);
                first
            }
        };

        hub.send(OP, Some(base), None, false);

        assert_eq!(hub.files().get(NAME).map(String::as_str), kept);
    }

    #[test_case(None ; "with_no_version_seen")]
    #[test_case(Some(1) ; "over_an_erased_version")]
    fn an_edit_of_a_forgotten_note_is_refused_and_told_the_forget(base: Option<u64>) {
        let hub = Hub::new();
        hub.written(BODY);
        hub.store().forget(NAME).unwrap();
        hub.sync.refresh(&collection()).unwrap();
        let erased = hub.version();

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
        hub.store().forget(NAME).unwrap();
        hub.sync.refresh(&collection()).unwrap();
        let erased = hub.version();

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
                version: Some(erased)
            }
        );
        assert_eq!(hub.files()[NAME], EDIT);
    }

    #[test]
    fn a_forget_from_a_node_erases_the_note_and_answers_its_version() {
        let hub = Hub::new();
        let base = hub.written(BODY);

        let frames = hub.send(OP, Some(base), None, true);

        let row = hub
            .store()
            .journal()
            .synced_note(COLLECTION, NAME)
            .unwrap()
            .unwrap();
        assert!(row.forgotten() && row.body.is_none());
        assert_eq!(
            answer(&frames),
            SyncFrame::Applied {
                id: OP,
                version: Some(row.version)
            }
        );
        assert!(!hub.files().contains_key(NAME));
        assert!(hub.store().current().unwrap().is_empty());
    }

    #[test]
    fn a_hub_forget_while_shared_never_locks_up_the_refresh() {
        let hub = Hub::new();
        hub.written(BODY);

        hub.store().forget(NAME).unwrap();
        hub.sync.refresh(&collection()).unwrap();

        let (_, frames) = hub.sync.notes_after(&collection(), 0).unwrap();
        assert!(matches!(frames[0], SyncFrame::Forgotten { .. }));
    }

    #[test]
    fn a_hub_forget_cut_short_before_its_refresh_finishes_after_a_restart() {
        let hub = Hub::new();
        hub.written(BODY);
        hub.store().forget(NAME).unwrap();

        let restarted = HubSync::open(hub.state.clone()).unwrap();
        restarted.refresh(&collection()).unwrap();

        let row = hub
            .store()
            .journal()
            .synced_note(COLLECTION, NAME)
            .unwrap()
            .unwrap();
        assert!(row.forgotten());
        assert!(!hub.files().contains_key(NAME));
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

    #[test]
    fn a_manifest_sends_forgets_before_notes_and_skips_what_the_node_holds() {
        let hub = Hub::new();
        let held = hub.written(BODY);
        hub.store().forget(NAME).unwrap();
        hub.sync.refresh(&collection()).unwrap();
        let erased = hub.version();
        let recreated = hub.written(EDIT);

        let (_, frames) = hub
            .sync
            .manifest(
                NODE,
                &collection(),
                &BTreeMap::from([(NAME.to_owned(), held)]),
                &BTreeSet::new(),
            )
            .unwrap()
            .unwrap();
        let (_, current) = hub
            .sync
            .manifest(
                NODE,
                &collection(),
                &BTreeMap::from([(NAME.to_owned(), recreated)]),
                &BTreeSet::new(),
            )
            .unwrap()
            .unwrap();

        assert!(matches!(&frames[0], SyncFrame::Forgotten { version, .. } if *version == erased));
        assert!(matches!(&frames[1], SyncFrame::Note { version, .. } if *version == recreated));
        assert!(matches!(&frames[2], SyncFrame::Synced { .. }));
        assert_eq!(current.len(), 1);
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
            node.store()
                .journal()
                .accept_collection(COLLECTION, HUB, 0)
                .unwrap();
            node
        }

        fn store(&self) -> Arc<MemoryStore> {
            store(&self.state, &collection()).unwrap()
        }

        fn file(&self) -> Option<String> {
            self.store().file(NAME).unwrap()
        }
    }

    #[test]
    fn a_node_never_applies_an_older_version_than_it_holds() {
        let node = Node::new();
        node.sync.apply(&collection(), NAME, 5, Some(EDIT)).unwrap();

        node.sync.apply(&collection(), NAME, 3, Some(BODY)).unwrap();
        node.sync.forgotten(&collection(), NAME, 4).unwrap();

        assert_eq!(node.file().as_deref(), Some(EDIT));
    }

    #[test_case(false, Some(BODY) ; "a_file_that_went_comes_back")]
    #[test_case(true, None ; "a_delete_made_on_purpose_stays")]
    fn a_held_version_sent_again(on_purpose: bool, kept: Option<&str>) {
        let node = Node::new();
        node.sync.apply(&collection(), NAME, 2, Some(BODY)).unwrap();
        if on_purpose {
            node.store().delete(NAME, &EntryOrigin::External).unwrap();
        } else {
            fs::remove_file(collection_dir(&node.state, &collection(), None).join(NAME)).unwrap();
        }

        node.sync.apply(&collection(), NAME, 2, Some(BODY)).unwrap();

        assert_eq!(node.file().as_deref(), kept);
    }

    #[test]
    fn a_forget_applied_twice_erases_once_and_a_newer_version_comes_after() {
        let node = Node::new();
        node.sync.apply(&collection(), NAME, 1, Some(BODY)).unwrap();

        node.sync.forgotten(&collection(), NAME, 2).unwrap();
        node.sync.forgotten(&collection(), NAME, 2).unwrap();
        node.sync.apply(&collection(), NAME, 3, Some(EDIT)).unwrap();

        assert_eq!(node.file().as_deref(), Some(EDIT));
        assert!(
            node.store()
                .journal()
                .forgotten(node.store().scope())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_node_forget_waiting_for_the_hub_keeps_the_note_written_after_it() {
        let node = Node::new();
        node.sync.apply(&collection(), NAME, 1, Some(BODY)).unwrap();
        node.store().forget(NAME).unwrap();
        node.store()
            .write(NAME, EDIT, &EntryOrigin::External)
            .unwrap();
        node.sync.collect(&collection()).unwrap();

        node.sync.forgotten(&collection(), NAME, 2).unwrap();

        let outbox = node.sync.outbox(&collection()).unwrap();
        assert_eq!(node.file().as_deref(), Some(EDIT));
        assert!(outbox[0].forget);
        assert_eq!(outbox[1].body.as_deref(), Some(EDIT));
    }

    #[test]
    fn an_edit_made_here_is_queued_before_the_hub_version_replaces_it() {
        let node = Node::new();
        node.sync.apply(&collection(), NAME, 1, Some(BODY)).unwrap();
        node.store()
            .write(NAME, EDIT, &EntryOrigin::External)
            .unwrap();

        node.sync
            .apply(&collection(), NAME, 2, Some(OTHER_EDIT))
            .unwrap();

        let outbox = node.sync.outbox(&collection()).unwrap();
        assert_eq!(node.file().as_deref(), Some(OTHER_EDIT));
        assert_eq!(outbox[0].base, Some(1));
        assert_eq!(outbox[0].body.as_deref(), Some(EDIT));
    }

    #[cfg(unix)]
    #[test]
    fn a_note_reached_through_a_link_is_never_written_through() {
        let node = Node::new();
        node.sync
            .apply(&collection(), "seed.md", 1, Some(BODY))
            .unwrap();
        let outside = tempdir().unwrap();
        let target = outside.path().join("target.md");
        std::fs::write(&target, BODY).unwrap();
        let dir = super::collection_dir(&node.state, &collection(), None);
        std::os::unix::fs::symlink(&target, dir.join(NAME)).unwrap();

        let applied = node.sync.apply(&collection(), NAME, 2, Some(EDIT));

        assert!(applied.is_err());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), BODY);
    }
}
