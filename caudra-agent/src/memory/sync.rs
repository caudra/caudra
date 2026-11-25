//! Global memory collections kept in step between a hub and its nodes.
//!
//! The hub holds each collection it shares and numbers every change to it
//! with the collection's own version sequence. A node mirrors the
//! collections it accepted into its own `<state>/global/<collection>/memories/`
//! and queues the changes made there, with the version each was based on, in
//! an outbox in its state directory. Notes are matched by name. The files
//! stay the truth on both sides, and each side keeps its own journal and
//! summary tree; a write the sync makes is journaled as
//! [`EntryOrigin::Synced`].
//!
//! On every link a node collects its changes first, then applies the
//! hub's Forgets, then its tombstones and notes, and sends its outbox last.
//! A queued change to a note forgotten meanwhile is dropped. A file missing
//! from a mirror, or a mirror folder that is not there at all, deletes
//! nothing: only a delete made on purpose travels, as a tombstone.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::ErrorKind;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use caudra_storage::StateDir;
use caudra_storage::memory_collections::{Collection, GLOBAL_DIR};
use caudra_storage::memory_journal::{EntryOrigin, MemoryJournal, MemoryJournalError, body_hash};
use caudra_storage::memory_sync::{Mirrored, Outgoing, PendingForget, SyncedNote};
use event_listener::{Event, EventListener};
use futures_lite::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::store::{MemoryError, MemoryStore, note_name};

/// What a `memory` channel's frames speak. Either side closes a channel
/// whose hello or welcome names another.
pub const MEMORY_SYNC_VERSION: u64 = 1;
/// A note of the journal's largest size, every byte escaped.
pub const MAX_MEMORY_FRAME: usize = 8 * 1024 * 1024;
const LENGTH_BYTES: usize = 4;
const CONFLICT_MARK: &str = ".conflict-";
const MARKDOWN_SUFFIX: &str = ".md";
const CONFLICT_TIME: &str = "%Y%m%dT%H%M%SZ";
const LABEL_FALLBACK: &str = "node";
pub const NOT_A_MEMBER: &str = "this hub does not share the collection with this node";
pub const FORGOTTEN: &str = "the note was forgotten";
pub const UNAVAILABLE: &str = "the collection's folder is missing on the hub";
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
/// hubs that offer it: nothing is accepted unless exactly one does.
pub fn accept_offered(state: &StateDir, collection: &Collection) -> Result<Vec<String>, SyncError> {
    let journal = MemoryJournal::open(state)?;
    let hubs: Vec<String> = journal
        .offers()?
        .into_iter()
        .filter(|(_, offered)| offered == collection.as_str())
        .map(|(hub, _)| hub)
        .collect();
    if let [hub] = hubs.as_slice() {
        journal.accept_collection(collection.as_str(), hub, Timestamp::now().as_millisecond())?;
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
}

/// A Forget as the hub sends it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgetNote {
    pub id: u64,
    pub collection: String,
    pub name: String,
}

impl From<PendingForget> for ForgetNote {
    fn from(pending: PendingForget) -> Self {
        Self {
            id: pending.id,
            collection: pending.collection,
            name: pending.name,
        }
    }
}

/// One frame of a `memory` channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SyncFrame {
    /// Node: the collections it accepted from this hub. Sent again when
    /// they change.
    Hello { v: u64, accepted: BTreeSet<String> },
    /// Hub: the collections it shares with the node, and the Forgets the
    /// node owes for those it accepted, which it applies before anything else.
    Welcome {
        v: u64,
        offered: BTreeSet<String>,
        forgets: Vec<ForgetNote>,
    },
    /// Node: the version of each note it holds of a collection.
    Manifest {
        collection: String,
        versions: BTreeMap<String, u64>,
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
    /// Node: a note forgotten here. Hub: a note to forget.
    Forget(ForgetNote),
    /// Node: it applied Forget `id`.
    Forgotten { id: u64 },
    /// Hub: it took change `id`, whose note it sent as it now stands.
    Applied { id: u64 },
    /// Hub: it refused change `id`, which the node drops.
    Refused { id: u64, reason: String },
}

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

    /// The welcome for `node`, which accepted `accepted`: what it is offered,
    /// and the Forgets it owes for what it syncs.
    pub fn welcome(&self, node: &str, accepted: &BTreeSet<String>) -> Result<SyncFrame, SyncError> {
        let offered = self.offered(node)?;
        let synced = offered.intersection(accepted).cloned().collect();
        Ok(SyncFrame::Welcome {
            v: MEMORY_SYNC_VERSION,
            offered,
            forgets: self.forgets(node, &synced)?,
        })
    }

    /// The Forgets `node` owes for `synced`.
    pub fn forgets(
        &self,
        node: &str,
        synced: &BTreeSet<String>,
    ) -> Result<Vec<ForgetNote>, SyncError> {
        Ok(self
            .journal()
            .pending_forgets(node, synced)?
            .into_iter()
            .map(ForgetNote::from)
            .collect())
    }

    pub fn forgotten(&self, node: &str, id: u64) -> Result<(), SyncError> {
        Ok(self.journal().ack_forget(node, id)?)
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

    /// Shares `collection` with `node`, which syncs it once it accepts it
    /// too. False when it was already.
    pub fn share(&self, collection: &Collection, node: &str) -> Result<bool, SyncError> {
        let added = self.journal().add_sync_member(collection.as_str(), node)?;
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

    /// Forgets `node`, as its revocation does: it is a member of nothing,
    /// and owes no Forget.
    pub fn drop_node(&self, node: &str) -> Result<(), SyncError> {
        Ok(self.journal().drop_sync_node(node)?)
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
        self.refresh_held(collection)
    }

    fn refresh_held(&self, collection: &Collection) -> Result<(), SyncError> {
        let store = store(&self.state, collection)?;
        let name = collection.as_str();
        let members = store.journal().sync_members(name)?;
        if members.is_empty() || !store.available() {
            return Ok(());
        }
        store.reconcile()?;
        for forgotten in store.journal().forgotten(store.scope())? {
            store
                .journal()
                .forget_synced_note(name, &forgotten, &members)?;
            store.journal().clear_forgotten(store.scope(), &forgotten)?;
        }
        let Some(files) = store.files()? else {
            return Ok(());
        };
        let rows: HashMap<String, SyncedNote> = store
            .journal()
            .synced_notes(name, 0)?
            .into_iter()
            .map(|row| (row.name.clone(), row))
            .collect();
        for (note_name, content) in &files {
            if rows.get(note_name).and_then(|row| row.body.as_ref()) != Some(content) {
                store
                    .journal()
                    .set_synced_note(name, note_name, Some(content))?;
            }
        }
        let deleted = store.journal().deleted_on_purpose(store.scope())?;
        for row in rows.values().filter(|row| !files.contains_key(&row.name)) {
            let Some(body) = &row.body else {
                continue;
            };
            if deleted.contains(&row.name) {
                store.journal().set_synced_note(name, &row.name, None)?;
            } else {
                store.write(&row.name, body, &EntryOrigin::Synced)?;
            }
        }
        Ok(())
    }

    /// Every note of `collection` changed after version `after`, as frames:
    /// tombstones first, then notes.
    pub fn notes_after(
        &self,
        collection: &Collection,
        after: u64,
    ) -> Result<(u64, Vec<SyncFrame>), SyncError> {
        let store = store(&self.state, collection)?;
        let journal = store.journal();
        let head = journal.sync_head(collection.as_str())?;
        let notes = journal
            .synced_notes(collection.as_str(), after)?
            .into_iter()
            .map(|synced| note(collection, synced))
            .collect();
        Ok((head, notes))
    }

    /// What `node`, holding `versions` of `collection`, lacks: tombstones of
    /// the notes it holds that went, then every note it holds no current
    /// version of, then [`SyncFrame::Synced`]. Answers the collection's
    /// head with them. Refused for a collection not shared with it.
    pub fn manifest(
        &self,
        node: &str,
        collection: &Collection,
        versions: &BTreeMap<String, u64>,
    ) -> Result<Result<(u64, Vec<SyncFrame>), &'static str>, SyncError> {
        if !self.member(node, collection)? {
            return Ok(Err(NOT_A_MEMBER));
        }
        let _running = self.run();
        self.refresh_held(collection)?;
        let store = store(&self.state, collection)?;
        let head = store.journal().sync_head(collection.as_str())?;
        let mut frames: Vec<SyncFrame> = store
            .journal()
            .synced_notes(collection.as_str(), 0)?
            .into_iter()
            .filter(|row| match (&row.body, versions.get(&row.name)) {
                (None, held) => held.is_some(),
                (Some(_), held) => held != Some(&row.version),
            })
            .map(|row| note(collection, row))
            .collect();
        frames.push(SyncFrame::Synced {
            collection: collection.to_string(),
        });
        Ok(Ok((head, frames)))
    }

    /// Applies change `body` of note `name` that node `node`, labelled
    /// `label`, made over version `base`, and answers the notes it touched
    /// as they now stand, or why it was refused. An edit over a version
    /// another replaced keeps both: the note stays, and the edit becomes a
    /// sibling note. An edit of a note deleted since brings it back, and a
    /// delete of a note edited since leaves it.
    pub fn change(
        &self,
        node: &str,
        label: &str,
        collection: &Collection,
        name: &str,
        base: Option<u64>,
        body: Option<&str>,
    ) -> Result<Result<Vec<SyncFrame>, String>, SyncError> {
        if !self.member(node, collection)? {
            return Ok(Err(NOT_A_MEMBER.to_owned()));
        }
        let name = match note_name(name) {
            Ok(name) => name,
            Err(error) => return Ok(Err(error.to_string())),
        };
        let _running = self.run();
        let store = store(&self.state, collection)?;
        if !store.available() {
            return Ok(Err(UNAVAILABLE.to_owned()));
        }
        if store
            .journal()
            .owes_forget(node, collection.as_str(), &name)?
        {
            return Ok(Err(FORGOTTEN.to_owned()));
        }
        self.refresh_held(collection)?;
        let current = store.journal().synced_note(collection.as_str(), &name)?;
        let live = current.as_ref().and_then(|row| row.body.as_deref());
        let mut touched = vec![name.clone()];
        let outcome = match (body, live) {
            (Some(body), Some(live)) if body == live => Ok(()),
            (Some(body), Some(_)) if base != current.as_ref().map(|row| row.version) => {
                let sibling = self.sibling(&store, &name, label)?;
                touched.push(sibling.clone());
                self.write(&store, collection, &sibling, Some(body))
            }
            (Some(body), _) => self.write(&store, collection, &name, Some(body)),
            (None, Some(_)) if base == current.as_ref().map(|row| row.version) => {
                self.write(&store, collection, &name, None)
            }
            (None, _) => Ok(()),
        };
        if let Err(error) = outcome {
            return match error {
                SyncError::Memory(error) => Ok(Err(error.to_string())),
                error => Err(error),
            };
        }
        let mut frames = Vec::new();
        for name in touched {
            let synced = store
                .journal()
                .synced_note(collection.as_str(), &name)?
                .unwrap_or(SyncedNote {
                    name,
                    version: 0,
                    body: None,
                });
            frames.push(note(collection, synced));
        }
        Ok(Ok(frames))
    }

    fn write(
        &self,
        store: &MemoryStore,
        collection: &Collection,
        name: &str,
        body: Option<&str>,
    ) -> Result<(), SyncError> {
        match body {
            Some(body) => store.write(name, body, &EntryOrigin::Synced)?,
            None => store.delete(name, &EntryOrigin::Synced)?,
        };
        store
            .journal()
            .set_synced_note(collection.as_str(), name, body)?;
        Ok(())
    }

    /// A name for the sibling that keeps an edit made over a replaced
    /// version of `name`: `<stem>.conflict-<node>-<time>.md`, numbered on
    /// when that is taken.
    fn sibling(&self, store: &MemoryStore, name: &str, label: &str) -> Result<String, SyncError> {
        let stem = name.strip_suffix(MARKDOWN_SUFFIX).unwrap_or(name);
        let node: String = label
            .chars()
            .map(|char| match char.is_ascii_alphanumeric() {
                true => char.to_ascii_lowercase(),
                false => '-',
            })
            .collect();
        let node = match node.trim_matches('-') {
            "" => LABEL_FALLBACK,
            node => node,
        };
        let time = Timestamp::now().strftime(CONFLICT_TIME).to_string();
        let base = format!("{stem}{CONFLICT_MARK}{node}-{time}");
        let taken = store.journal().current_hashes(store.scope())?;
        let mut sibling = format!("{base}{MARKDOWN_SUFFIX}");
        let mut count = 1;
        while taken.contains_key(&sibling) {
            count += 1;
            sibling = format!("{base}-{count}{MARKDOWN_SUFFIX}");
        }
        Ok(sibling)
    }

    /// Forgets note `name` everywhere, as node `node` did: here at once, and
    /// on every other member once it applies the Forget.
    pub fn forget(
        &self,
        node: &str,
        collection: &Collection,
        name: &str,
    ) -> Result<Result<(), String>, SyncError> {
        if !self.member(node, collection)? {
            return Ok(Err(NOT_A_MEMBER.to_owned()));
        }
        let _running = self.run();
        let store = store(&self.state, collection)?;
        if let Err(error) = store.forget(name) {
            return Ok(Err(error.to_string()));
        }
        let name = note_name(name)?;
        store.journal().clear_forgotten(store.scope(), &name)?;
        let mut members = store.journal().sync_members(collection.as_str())?;
        members.remove(node);
        store
            .journal()
            .forget_synced_note(collection.as_str(), &name, &members)?;
        tell_changed();
        Ok(Ok(()))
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
        })
    }

    /// Notes what the hub offers.
    pub fn offered(&self, offered: &BTreeSet<String>) -> Result<(), SyncError> {
        Ok(self.journal().set_offers(&self.hub, offered)?)
    }

    /// Queues every change made to `collection`'s mirror since it last
    /// synced: edited and new notes, deletes made on purpose, and Forgets.
    /// Nothing is collected while its folder is missing.
    pub fn collect(&self, collection: &Collection) -> Result<(), SyncError> {
        let _running = self.run();
        let store = store(&self.state, collection)?;
        if !store.available() {
            return Ok(());
        }
        store.reconcile()?;
        let Some(files) = store.files()? else {
            return Ok(());
        };
        let name = collection.as_str();
        let journal = store.journal();
        for forgotten in journal.forgotten(store.scope())? {
            journal.set_mirrored(name, &forgotten, None)?;
            journal.queue_change(
                name,
                &Outgoing {
                    id: 0,
                    name: forgotten.clone(),
                    base: None,
                    body: None,
                    forget: true,
                },
            )?;
            journal.clear_forgotten(store.scope(), &forgotten)?;
        }
        let mirrored = journal.mirrored(name)?;
        let queued: HashMap<String, Outgoing> = journal
            .outbox(name)?
            .into_iter()
            .map(|change| (change.name.clone(), change))
            .collect();
        for (note_name, content) in &files {
            let mirror = mirrored.get(note_name);
            let unsent = mirror.is_none_or(|mirror| mirror.hash != body_hash(content))
                && queued
                    .get(note_name)
                    .is_none_or(|change| change.body.as_ref() != Some(content));
            if unsent {
                journal.queue_change(
                    name,
                    &Outgoing {
                        id: 0,
                        name: note_name.clone(),
                        base: mirror.map(|mirror| mirror.version),
                        body: Some(content.clone()),
                        forget: false,
                    },
                )?;
            }
        }
        let deleted = journal.deleted_on_purpose(store.scope())?;
        for (note_name, mirror) in &mirrored {
            let delete_queued = queued
                .get(note_name)
                .is_some_and(|change| change.body.is_none());
            if !files.contains_key(note_name) && deleted.contains(note_name) && !delete_queued {
                journal.queue_change(
                    name,
                    &Outgoing {
                        id: 0,
                        name: note_name.clone(),
                        base: Some(mirror.version),
                        body: None,
                        forget: false,
                    },
                )?;
            }
        }
        Ok(())
    }

    /// The manifest of `collection`: the version of each note this node
    /// holds a file of, or deleted on purpose. A note whose file went
    /// otherwise is left out, so the hub sends it again.
    pub fn manifest(&self, collection: &Collection) -> Result<SyncFrame, SyncError> {
        let _running = self.run();
        let store = store(&self.state, collection)?;
        let files = store.files()?.unwrap_or_default();
        let journal = store.journal();
        let deleted = journal.deleted_on_purpose(store.scope())?;
        let versions = journal
            .mirrored(collection.as_str())?
            .into_iter()
            .filter(|(name, _)| files.contains_key(name) || deleted.contains(name))
            .map(|(name, mirror)| (name, mirror.version))
            .collect();
        Ok(SyncFrame::Manifest {
            collection: collection.to_string(),
            versions,
        })
    }

    /// Applies Forget `forget` here: the note's file, every version and
    /// summary that read it, and any change of it still queued go.
    pub fn forget(&self, forget: &ForgetNote) -> Result<(), SyncError> {
        let Ok(collection) = Collection::new(&forget.collection) else {
            return Ok(());
        };
        let _running = self.run();
        let store = store(&self.state, &collection)?;
        store.forget(&forget.name)?;
        let name = note_name(&forget.name)?;
        let journal = store.journal();
        journal.clear_forgotten(store.scope(), &name)?;
        journal.set_mirrored(collection.as_str(), &name, None)?;
        journal.unqueue(collection.as_str(), &name)?;
        Ok(())
    }

    /// Applies the hub's version `version` of note `name`, a tombstone when
    /// `body` is `None`. A change made here and not yet queued is queued
    /// first, so the hub keeps both. Nothing is applied while the folder
    /// is missing.
    pub fn apply(
        &self,
        collection: &Collection,
        name: &str,
        version: u64,
        body: Option<&str>,
    ) -> Result<(), SyncError> {
        let name = note_name(name)?;
        let store = store(&self.state, collection)?;
        if !store.available() || forgetting(&store, collection, &name)? {
            return Ok(());
        }
        let file = store.file(&name)?;
        let mirrored = store.journal().mirrored(collection.as_str())?;
        if file.as_deref() != body
            && let Some(file) = &file
            && mirrored
                .get(&name)
                .is_none_or(|mirror| mirror.hash != body_hash(file))
        {
            self.collect(collection)?;
        }
        let _running = self.run();
        match body {
            Some(body) => {
                store.write(&name, body, &EntryOrigin::Synced)?;
                store.journal().set_mirrored(
                    collection.as_str(),
                    &name,
                    Some(Mirrored {
                        version,
                        hash: body_hash(body),
                    }),
                )?;
            }
            None => {
                if file.is_some() {
                    store.delete(&name, &EntryOrigin::Synced)?;
                }
                store
                    .journal()
                    .set_mirrored(collection.as_str(), &name, None)?;
            }
        }
        Ok(())
    }

    /// The changes of `collection` queued to send, as frames, oldest first.
    pub fn outbox(&self, collection: &Collection) -> Result<Vec<(u64, SyncFrame)>, SyncError> {
        let store = store(&self.state, collection)?;
        let changes = store.journal().outbox(collection.as_str())?;
        Ok(changes
            .into_iter()
            .map(|change| {
                let frame = match change.forget {
                    true => SyncFrame::Forget(ForgetNote {
                        id: change.id,
                        collection: collection.to_string(),
                        name: change.name,
                    }),
                    false => SyncFrame::Change {
                        id: change.id,
                        collection: collection.to_string(),
                        name: change.name,
                        base: change.base,
                        body: change.body,
                    },
                };
                (change.id, frame)
            })
            .collect())
    }

    /// Drops queued change `id`, which the hub answered.
    pub fn sent(&self, id: u64) -> Result<(), SyncError> {
        Ok(self.journal().sent(id)?)
    }
}

/// Whether note `name` was forgotten here and the hub has not yet taken
/// the Forget, so what the hub still sends of it must not bring it back.
fn forgetting(store: &MemoryStore, collection: &Collection, name: &str) -> Result<bool, SyncError> {
    let journal = store.journal();
    Ok(journal
        .forgotten(store.scope())?
        .iter()
        .any(|forgotten| forgotten == name)
        || journal
            .outbox(collection.as_str())?
            .iter()
            .any(|change| change.forget && change.name == name))
}
