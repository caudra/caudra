//! A project's memory as one value: the notes on disk, and the journal and
//! summary tree the state database keeps over them.
//!
//! The files hold each note's current text, so editors and the workbench keep
//! working on them. The journal holds every version in
//! the order they were made. [`MemoryStore::reconcile`] brings changes made
//! outside the memory tool into the journal, and on a scope's first use it is
//! the import of the notes already there.

use std::cell::Cell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

use caudra_storage::anchored::AnchoredDir;
use caudra_storage::fault::{self, Fault};
use caudra_storage::local_documents::MemoryFileStat;
use caudra_storage::memory_collections::{Collection, CollectionStoreError, CreatedBy};
use caudra_storage::memory_groups::{
    BodyChange, ChangeGroup, Expected, Holds, Ledger, Moved, NoteChange, ScopedGroup,
};
use caudra_storage::memory_journal::{
    Access, Entry, EntryKind, EntryMeta, EntryOrigin, ForgetReport, Forgot, JournalChange,
    MAX_ENTRY_BODY_BYTES, MemoryJournal, MemoryJournalError, Provenance, StoredNode, body_hash,
};
use caudra_storage::memory_sync::{Erasure, Intent, SyncLedger};
use caudra_storage::projects::project_subdir;
use caudra_storage::{StateDir, StorageError, atomic_write};
use jiff::Timestamp;
use thiserror::Error;
use tracing::{info, warn};

use super::index;
use super::search::{self, Candidate, Document, Hit};
use super::tree::{self, Block, Leaf, LeafKind, Part, Tree, VIEW};
use super::{lowercase, sync};

const MEMORIES_DIR: &str = "memories";
/// The folder under the persistent state root that [`project_subdir`] puts
/// every project's state in.
const PROJECTS_DIR: &str = "projects";
const NAME_SEPARATOR: &str = "/";
const HIDDEN_PREFIX: char = '.';
pub const NAME_REQUIRED: &str = "path is required";
pub const NAME_MUST_BE_RELATIVE: &str = "path must be relative";
pub const NAME_TRAVERSAL: &str = "path traversal outside memories directory is not allowed";
pub const NAME_HIDDEN: &str = "path parts must not start with a dot";
pub const NAME_NOT_CANONICAL: &str = "a note in a group must be named as the journal names it";
pub const NOTE_THROUGH_LINK: &str = "a group never changes a note reached through a symbolic link";
const FOLDER_GONE: &str = "the collection's folder went while a Forget ran";
const NOTE_MOVED: &str = "a note changed on disk while its group was applying";
/// A size and modification time no file has, which a reconcile never takes
/// as unchanged.
const UNSEEN: (u64, i64) = (u64::MAX, i64::MIN);

/// Every open store, by persistent state root and scope.
type Registry = HashMap<(PathBuf, String), Arc<MemoryStore>>;

static STORES: LazyLock<Mutex<Registry>> = LazyLock::new(Mutex::default);

#[derive(Debug, Error)]
pub enum MemoryError {
    #[error("memory state directory is unavailable: {0}")]
    State(#[from] StorageError),
    #[error(transparent)]
    Journal(#[from] MemoryJournalError),
    #[error(transparent)]
    Collections(#[from] CollectionStoreError),
    #[error("memory note access failed: {0}")]
    Io(#[from] io::Error),
    #[error("{reason}")]
    InvalidName { name: String, reason: &'static str },
    #[error("memory note {name} is {bytes} bytes, maximum is {MAX_ENTRY_BODY_BYTES}")]
    TooLarge { name: String, bytes: u64 },
    #[error("{} is missing, so its notes cannot change until it is back", .0.display())]
    Unavailable(PathBuf),
}

/// Where a scope's note files live.
pub enum Source {
    /// A directory on this machine.
    Local(PathBuf),
    /// A global collection in the state directory, which other machines
    /// change through the hub sync: reached through no symbolic link below
    /// the state directory.
    Anchored(AnchoredDir),
}

/// What a note's file holds, as the sync sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoteFile {
    Text(String),
    /// No file, as the folder's listing confirms.
    Absent,
    /// A file the sync leaves alone: too large, not text, reached through a
    /// link, unreadable, or being rewritten by a change cut short.
    Skipped,
}

impl Source {
    /// Whether a store already open on `self` may serve for `other`: the same
    /// directory.
    fn serves(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Local(own), Self::Local(other)) => own == other,
            (Self::Anchored(own), Self::Anchored(other)) => own == other,
            _ => false,
        }
    }

    /// Every note's name, size and modification time, or `None` when the
    /// notes directory does not exist.
    fn list(&self) -> Result<Option<Vec<MemoryFileStat>>, MemoryError> {
        match self {
            Self::Local(dir) => local_listing(dir),
            Self::Anchored(dir) => Ok(dir.list()?),
        }
    }

    /// The folder the notes live in.
    pub fn dir(&self) -> PathBuf {
        match self {
            Self::Local(dir) => dir.clone(),
            Self::Anchored(dir) => dir.path(),
        }
    }

    /// The folder the notes live in, reached through no link below its
    /// parent for a local one.
    fn anchored(&self) -> AnchoredDir {
        match self {
            Self::Anchored(dir) => dir.clone(),
            Self::Local(dir) => AnchoredDir::new(
                dir.parent().unwrap_or(dir).to_owned(),
                dir.file_name().unwrap_or_default().into(),
            ),
        }
    }

    fn read(&self, name: &str) -> Result<String, MemoryError> {
        match self {
            Self::Local(dir) => Ok(fs::read_to_string(dir.join(name))?),
            Self::Anchored(dir) => dir
                .read(name, MAX_ENTRY_BODY_BYTES as u64)?
                .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound).into()),
        }
    }

    fn write(&self, name: &str, content: &str) -> io::Result<()> {
        match self {
            Self::Local(dir) => {
                let path = dir.join(name);
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::write(path, content)
            }
            Self::Anchored(dir) => dir.replace(name, content.as_bytes()),
        }
    }

    fn remove(&self, name: &str) -> io::Result<()> {
        match self {
            Self::Local(dir) => fs::remove_file(dir.join(name)),
            Self::Anchored(dir) => dir.unlink(name),
        }
    }

    /// The exact text of note `name`, or `None` when it has no file.
    fn image(&self, name: &str) -> io::Result<Option<String>> {
        let read = match self {
            Self::Local(dir) => fs::read_to_string(confined(dir, name)?),
            Self::Anchored(dir) => return dir.read(name, MAX_ENTRY_BODY_BYTES as u64),
        };
        match read {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            read => read.map(Some),
        }
    }

    /// Replaces note `name` whole, never through a symbolic link.
    fn replace(&self, name: &str, content: &str) -> io::Result<()> {
        match self {
            Self::Local(dir) => {
                let path = confined(dir, name)?;
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent)?;
                }
                atomic_write(&confined(dir, name)?, content.as_bytes()).map_err(io::Error::other)
            }
            Self::Anchored(_) => self.write(name, content),
        }
    }

    /// Removes note `name` when it has a file, never through a symbolic link.
    fn unlink(&self, name: &str) -> io::Result<()> {
        let removed = match self {
            Self::Local(dir) => fs::remove_file(confined(dir, name)?),
            Self::Anchored(_) => self.remove(name),
        };
        match removed {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            removed => removed,
        }
    }
}

/// Note `name` under `dir`, refused when a symbolic link stands anywhere
/// between them.
fn confined(dir: &Path, name: &str) -> io::Result<PathBuf> {
    let mut path = dir.to_path_buf();
    for part in Path::new(name).components() {
        let Component::Normal(part) = part else {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, NAME_TRAVERSAL));
        };
        path.push(part);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    NOTE_THROUGH_LINK,
                ));
            }
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    Ok(path)
}

/// What a notes directory that is gone means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Absence {
    /// The project went, so its journal goes too.
    Purge,
    /// The folder may be gone for now: the journal stays, and once the
    /// journal holds entries the store is unavailable until the folder is
    /// back.
    Keep,
}

/// The journal and the tree as they stood at one moment.
pub struct MemoryState {
    pub entries: Vec<EntryMeta>,
    /// Every node row, built or only leased.
    pub nodes: Vec<StoredNode>,
    pub tree: Tree,
}

pub struct MemoryStore {
    state: StateDir,
    scope: String,
    source: Source,
    absence: Absence,
    read_only: bool,
    journal: Arc<Mutex<MemoryJournal>>,
    /// Each file's size and modification time when reconcile last looked, so
    /// a turn that changed nothing on disk only lists the directory.
    seen: Mutex<HashMap<String, (u64, i64)>>,
}

impl MemoryStore {
    pub fn open(state: &StateDir, scope: String, source: Source) -> Result<Self, MemoryError> {
        Self::open_kept(state, scope, source, Absence::Purge)
    }

    fn open_kept(
        state: &StateDir,
        scope: String,
        source: Source,
        absence: Absence,
    ) -> Result<Self, MemoryError> {
        Ok(Self {
            state: state.clone(),
            scope,
            source,
            absence,
            read_only: false,
            journal: Arc::new(Mutex::new(MemoryJournal::open(state)?)),
            seen: Mutex::default(),
        })
    }

    pub(super) fn read_only(
        state: &StateDir,
        subdir: PathBuf,
        journal: Arc<Mutex<MemoryJournal>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            state: state.clone(),
            scope: joined(&subdir),
            source: Source::Anchored(AnchoredDir::new(
                state.persistent_path().to_owned(),
                subdir.join(MEMORIES_DIR),
            )),
            absence: Absence::Keep,
            read_only: true,
            journal,
            seen: Mutex::default(),
        })
    }

    /// The memory of the project at `cwd` kept under `state`, shared by
    /// everything in this process.
    pub fn for_cwd(state: &StateDir, cwd: &Path) -> Result<Arc<Self>, MemoryError> {
        let subdir = project_subdir(cwd);
        shared(
            state,
            joined(&subdir),
            Source::Anchored(AnchoredDir::new(
                state.persistent_path().to_owned(),
                subdir.join(MEMORIES_DIR),
            )),
            Absence::Purge,
        )
    }

    /// A global collection's memory under `state`, shared by everything in
    /// this process. Its journal outlives a missing folder.
    pub fn global(state: &StateDir, collection: &Collection) -> Result<Arc<Self>, MemoryError> {
        let source = Source::Anchored(AnchoredDir::new(
            state.persistent_path().to_path_buf(),
            collection.subdir().join(MEMORIES_DIR),
        ));
        shared(state, collection.scope(), source, Absence::Keep)
    }

    pub(crate) fn evict(state: &StateDir, collection: &Collection) {
        lock(&STORES).remove(&(state.persistent_path().to_owned(), collection.scope()));
    }

    /// The memory of the project whose state directory under `state` is
    /// named `id`, the store [`Self::for_cwd`] opens inside the project.
    /// `None` for an id that is not one visible path segment.
    pub fn project(state: &StateDir, id: &str) -> Result<Option<Arc<Self>>, MemoryError> {
        let Some(subdir) = project_dir(id) else {
            return Ok(None);
        };
        shared(
            state,
            joined(&subdir),
            Source::Anchored(AnchoredDir::new(
                state.persistent_path().to_owned(),
                subdir.join(MEMORIES_DIR),
            )),
            Absence::Purge,
        )
        .map(Some)
    }

    pub fn scope(&self) -> &str {
        &self.scope
    }

    pub fn source(&self) -> &Source {
        &self.source
    }

    /// Every note file's name, size and modification time, or `None` when
    /// the notes directory does not exist.
    pub fn listing(&self) -> Result<Option<Vec<MemoryFileStat>>, MemoryError> {
        self.source.list()
    }

    /// Note `name`'s text as its file holds it, `None` when it has no file.
    /// Refused for a file larger than the journal keeps, which is never read.
    pub fn file(&self, name: &str) -> Result<Option<String>, MemoryError> {
        let name = note_name(name)?;
        if let Source::Local(dir) = &self.source
            && let Ok(metadata) = fs::metadata(confined(dir, &name)?)
            && metadata.len() > MAX_ENTRY_BODY_BYTES as u64
        {
            return Err(MemoryError::TooLarge {
                name,
                bytes: metadata.len(),
            });
        }
        Ok(self.source.image(&name)?)
    }

    /// What note `name`'s file holds for the sync. Only a file the folder
    /// confirms is gone is absent; one the sync cannot read, or a change
    /// cut short is rewriting, is skipped.
    pub fn note_file(&self, name: &str) -> Result<NoteFile, MemoryError> {
        if self.journal().pending(&self.scope)?.contains(name) {
            return Ok(NoteFile::Skipped);
        }
        match self.file(name) {
            Ok(Some(text)) => Ok(NoteFile::Text(text)),
            Ok(None) => Ok(NoteFile::Absent),
            Err(MemoryError::Io(error))
                if !matches!(
                    error.kind(),
                    io::ErrorKind::InvalidInput
                        | io::ErrorKind::InvalidData
                        | io::ErrorKind::PermissionDenied
                        | io::ErrorKind::FileTooLarge
                        | io::ErrorKind::IsADirectory
                ) =>
            {
                Err(error.into())
            }
            Err(MemoryError::Journal(error)) => Err(error.into()),
            Err(error) => {
                warn!(scope = %self.scope, note = %name, %error, "the memory sync leaves this note alone");
                Ok(NoteFile::Skipped)
            }
        }
    }

    /// Wakes the memory sync after a global collection's notes changed.
    fn tell(&self) {
        if Collection::from_scope(&self.scope).is_some() {
            sync::tell_changed();
        }
    }

    /// How many live notes the project has, as the journal last recorded.
    pub fn live_count(&self) -> Result<u64, MemoryError> {
        Ok(self.journal().live_count(&self.scope)?)
    }

    /// The journal, for the reads and leases no method here wraps. Never
    /// held across an await.
    pub fn journal(&self) -> MutexGuard<'_, MemoryJournal> {
        lock(&self.journal)
    }

    /// Whether the notes can be read and changed: always, unless the store
    /// keeps its journal past a missing folder and that folder held notes.
    pub fn available(&self) -> bool {
        self.absence == Absence::Purge
            || self.folder_present()
            || matches!(self.journal().len(&self.scope), Ok(0))
    }

    /// Whether the notes' folder is there, reached through no link where
    /// the sync reaches it.
    fn folder_present(&self) -> bool {
        match &self.source {
            Source::Local(dir) => dir.is_dir(),
            Source::Anchored(dir) => dir.exists().unwrap_or(false),
        }
    }

    /// Records the changes made to the files since the last look: new and
    /// edited notes, oldest first, and notes whose file is gone. When the
    /// notes directory itself is gone, a project's journal goes too, and a
    /// collection's stays. A note whose file changed or went while it was
    /// read, as a Forget meanwhile leaves it, is left for the next look.
    /// Returns the entries appended.
    pub fn reconcile(&self) -> Result<Vec<u64>, MemoryError> {
        self.reconcile_observing(|_, _| {})
    }

    /// Also offers already-read file images to a consumer such as the collection
    /// token cache. Unchanged files need no read and are not offered.
    pub fn reconcile_observing(
        &self,
        mut observed: impl FnMut(&MemoryFileStat, &str),
    ) -> Result<Vec<u64>, MemoryError> {
        if self.read_only {
            return Ok(Vec::new());
        }
        self.finish_forgets()?;
        let mut seen = lock(&self.seen);
        let mut pending = self.journal().pending(&self.scope)?;
        if !pending.is_empty() {
            self.recover()?;
            pending = self.journal().pending(&self.scope)?;
        }
        let Some(mut listing) = self.source.list()? else {
            seen.clear();
            if self.absence == Absence::Purge {
                self.purge()?;
            }
            return Ok(Vec::new());
        };
        // The first scan also recovers hidden, half-finished case renames.
        // Let interrupted groups restore their files under the original names first.
        let mixed = listing
            .iter()
            .any(|stat| !lowercase::is_lowercase(&stat.name));
        if (mixed || seen.is_empty())
            && pending.is_empty()
            && lowercase::lowercase_tree(&self.source.anchored())? > 0
        {
            listing = self
                .source
                .list()?
                .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        }
        listing.retain(|stat| !pending.contains(&stat.name));
        if !seen.is_empty()
            && listing.len() == seen.len()
            && listing
                .iter()
                .all(|stat| seen.get(&stat.name) == Some(&stamp(stat)))
        {
            return Ok(Vec::new());
        }
        let journal = lock(&self.journal);
        let live = journal.current_hashes(&self.scope)?;
        let origin = match journal.len(&self.scope)? {
            0 => EntryOrigin::Import,
            _ => EntryOrigin::External,
        };
        let mut found: Vec<(i64, String, Option<String>)> = Vec::new();
        for stat in listing.iter().filter(|stat| {
            seen.get(&stat.name) != Some(&stamp(stat)) && lowercase::is_lowercase(&stat.name)
        }) {
            match self.changed_body(stat, &live, &mut observed) {
                Ok(Some(body)) => found.push((stat.modified_ms, stat.name.clone(), Some(body))),
                Ok(None) => {}
                Err(error) => {
                    warn!(scope = %self.scope, note = %stat.name, %error, "memory note not recorded")
                }
            }
        }
        let present: HashSet<&str> = listing.iter().map(|stat| stat.name.as_str()).collect();
        let now = now_ms();
        found.extend(
            live.keys()
                .filter(|name| !present.contains(name.as_str()) && !pending.contains(*name))
                .map(|name| (now, name.clone(), None)),
        );
        found.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
        let changes: Vec<JournalChange> = found
            .into_iter()
            .map(|(created_ms, name, body)| match body {
                Some(body) => JournalChange::Note {
                    name,
                    body,
                    created_ms,
                    provenance: Provenance::default(),
                },
                None => JournalChange::Delete { name, created_ms },
            })
            .collect();
        fault::reached(Fault::ReconcileRead)?;
        let mut moved = HashSet::new();
        let appended = match changes.is_empty() {
            true => Vec::new(),
            false => journal.reconcile(&self.scope, &changes, &origin, |change| {
                let JournalChange::Note { name, body, .. } = change else {
                    return true;
                };
                let stands = self
                    .source
                    .read(name)
                    .is_ok_and(|text| journal_body(&text) == body);
                if !stands {
                    moved.insert(name.clone());
                }
                stands
            })?,
        };
        if !appended.is_empty() {
            self.tell();
        }
        *seen = listing
            .iter()
            .filter(|stat| !moved.contains(&stat.name))
            .map(|stat| (stat.name.clone(), stamp(stat)))
            .collect();
        Ok(appended)
    }

    /// Writes the note and records it as one step, which racing processes
    /// see whole. `None` when the note already said exactly this.
    pub fn write(
        &self,
        name: &str,
        content: &str,
        origin: &EntryOrigin,
    ) -> Result<Option<u64>, MemoryError> {
        self.write_with(name, content, origin, Provenance::default())
    }

    /// [`Self::write`], recording the model that wrote the note and the
    /// history it cites.
    pub fn write_with(
        &self,
        name: &str,
        content: &str,
        origin: &EntryOrigin,
        provenance: Provenance,
    ) -> Result<Option<u64>, MemoryError> {
        self.record_write(name, content, origin, provenance, Source::write)
    }

    fn record_write(
        &self,
        name: &str,
        content: &str,
        origin: &EntryOrigin,
        provenance: Provenance,
        effect: fn(&Source, &str, &str) -> io::Result<()>,
    ) -> Result<Option<u64>, MemoryError> {
        let name = note_name(name)?;
        self.ensure_available()?;
        self.finish_forgets()?;
        let change = JournalChange::Note {
            name: name.clone(),
            body: journal_body(content).to_owned(),
            created_ms: now_ms(),
            provenance,
        };
        let seq = self.journal().append(&self.scope, change, origin, || {
            effect(&self.source, &name, content)
        })?;
        self.tell();
        Ok(seq)
    }

    /// Deletes the note's file and records that. `None` when the journal
    /// held no live version of it. A note the journal holds whose file is
    /// already gone, as a change cut short leaves it, is deleted all the same.
    pub fn delete(&self, name: &str, origin: &EntryOrigin) -> Result<Option<u64>, MemoryError> {
        let name = note_name(name)?;
        self.ensure_available()?;
        self.finish_forgets()?;
        let change = JournalChange::Delete {
            name: name.clone(),
            created_ms: now_ms(),
        };
        let journal = self.journal();
        let live = journal.live(&self.scope, &name)?.is_some();
        let seq = journal.append(&self.scope, change, origin, || match live {
            true => self.remove_if_present(&name),
            false => self.source.remove(&name),
        })?;
        drop(journal);
        self.tell();
        Ok(seq)
    }

    /// Writes or deletes note `name` as the hub sync asks, as one step with
    /// `ledger`'s rows: the journal must hold `expected`, the file must hold
    /// it too at the moment it is replaced, and `ledger`'s preconditions
    /// must hold, or nothing changes and the answer is false. A change cut
    /// short is put back before the folder is read again.
    pub fn apply_synced(
        &self,
        name: &str,
        expected: Holds,
        body: BodyChange,
        ledger: SyncLedger,
    ) -> Result<bool, MemoryError> {
        let group = ChangeGroup {
            changes: vec![NoteChange {
                name: name.to_owned(),
                expected: Expected {
                    body: expected,
                    cues: None,
                },
                body,
                cues: None,
                verified: None,
            }],
            origin: EntryOrigin::Synced,
            provenance: Provenance::default(),
            ledger: Ledger::Sync(ledger),
            now_ms: now_ms(),
        };
        Ok(self.apply_group(&group)?.is_some())
    }

    /// Moves the note into `target` as one journaled step: its file is written
    /// there and removed here, and both journals record it, or nothing
    /// changes. The note keeps its writer, its evidence and its access counts.
    /// `None` when this store holds no live note of that name.
    pub fn move_to(
        &self,
        name: &str,
        target: &MemoryStore,
        origin: &EntryOrigin,
    ) -> Result<Option<[u64; 2]>, MemoryError> {
        self.move_at(name, target, origin, None)
    }

    pub fn move_at(
        &self,
        name: &str,
        target: &MemoryStore,
        origin: &EntryOrigin,
        expected: Option<u64>,
    ) -> Result<Option<[u64; 2]>, MemoryError> {
        self.move_if(name, target, origin, expected, |_| true)
    }

    pub fn move_if(
        &self,
        name: &str,
        target: &MemoryStore,
        origin: &EntryOrigin,
        expected: Option<u64>,
        reviewed: impl FnOnce(&MemoryJournal) -> bool,
    ) -> Result<Option<[u64; 2]>, MemoryError> {
        let name = note_name(name)?;
        self.ensure_available()?;
        target.ensure_available()?;
        self.reconcile()?;
        target.reconcile()?;
        let entry = self
            .journal()
            .live(&self.scope, &name)?
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        let content = self
            .source
            .image(&name)?
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        if journal_body(&content) != entry.body || expected.is_some_and(|seq| seq != entry.meta.seq)
        {
            return Err(MemoryJournalError::StaleNote.into());
        }
        let provenance = entry.meta.provenance;
        let note = JournalChange::Note {
            name: name.clone(),
            body: journal_body(&content).to_owned(),
            created_ms: now_ms(),
            provenance,
        };
        let result = self.journal().transfer_if(
            [&self.scope, &target.scope],
            Some(entry.meta.seq),
            note,
            origin,
            reviewed,
            || {
                self.source
                    .anchored()
                    .move_exact(&name, &target.source.anchored(), &content)
            },
        );
        // An external writer can still hold the moved inode open or recreate the
        // source. Record what actually survived, even when publication was refused.
        lock(&self.seen).remove(&name);
        lock(&target.seen).remove(&name);
        self.reconcile()?;
        target.reconcile()?;
        let moved = result?;
        if self.file(&name)?.is_some() || target.file(&name)?.as_ref() != Some(&content) {
            return Err(MemoryJournalError::StaleNote.into());
        }
        self.tell();
        target.tell();
        Ok(moved)
    }

    /// Purges every version of the note, its file, and every summary that
    /// could have read it. Only the user does this, to take a secret out.
    pub fn forget(&self, name: &str) -> Result<ForgetReport, MemoryError> {
        let name = note_name(name)?;
        self.recover_forget(&name)?;
        let forgot = self
            .journal()
            .forget_as(&self.scope, &name, &Erasure::Local, || {
                self.left_standing(&name, self.remove_if_present(&name))
            })?;
        self.tell();
        Ok(match forgot {
            Forgot::Erased { report, .. } => report,
            Forgot::Recorded | Forgot::Refused => ForgetReport::default(),
        })
    }

    /// [`Self::forget`] as `erasure` asks, for a Forget another machine
    /// made: the file goes only when it is reached through no symbolic link.
    pub fn forget_synced(&self, name: &str, erasure: &Erasure) -> Result<Forgot, MemoryError> {
        let name = note_name(name)?;
        self.recover_forget(&name)?;
        let forgot = self.journal().forget_as(&self.scope, &name, erasure, || {
            self.left_standing(&name, self.source.unlink(&name))
        })?;
        self.tell();
        Ok(forgot)
    }

    /// `removed`, a Forget's removal of note `name`'s file, with a folder at
    /// the name or a link on the way to it taken as no note file: it stays,
    /// and the Forget still blanks the journal.
    fn left_standing(&self, name: &str, removed: io::Result<()>) -> io::Result<()> {
        match removed {
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::InvalidInput
                        | io::ErrorKind::IsADirectory
                        | io::ErrorKind::NotADirectory
                ) =>
            {
                warn!(scope = %self.scope, note = %name, %error, "a Forget leaves what stands at the note's name");
                Ok(())
            }
            unlinked => unlinked,
        }
    }

    /// Finishes every Forget of this collection cut short between its intent
    /// and its erasure, each as its intent asked and only while the authority
    /// it was asked under stands, so nothing reads a file a Forget meant to
    /// erase. Every Forget waits while the folder is missing, as a file that
    /// is not there then may come back. A project keeps no intents.
    pub fn finish_forgets(&self) -> Result<(), MemoryError> {
        if Collection::from_scope(&self.scope).is_none() {
            return Ok(());
        }
        let intents: Vec<Intent> = self.journal().forget_intents(&self.scope)?;
        if intents.is_empty() {
            return Ok(());
        }
        if !self.folder_present() {
            info!(scope = %self.scope, intents = intents.len(), "Forgets cut short wait for the collection's folder");
            return Ok(());
        }
        for intent in &intents {
            self.recover_forget(&intent.name)?;
            let forgot = self.journal().finish_forget(&self.scope, intent, || {
                self.left_standing(&intent.name, self.source.unlink(&intent.name))?;
                match self.folder_present() {
                    true => Ok(()),
                    false => Err(io::Error::new(io::ErrorKind::NotFound, FOLDER_GONE)),
                }
            })?;
            info!(scope = %self.scope, note = %intent.name, ?forgot, "finished a Forget cut short");
        }
        self.tell();
        Ok(())
    }

    /// Recover just the scopes whose staged images could block erasure. Open
    /// their filesystem sources without recreating collections or recursively
    /// replaying their own Forget intents. Live leases still win.
    fn recover_forget(&self, name: &str) -> Result<(), MemoryError> {
        let scopes = self.journal().pending_placement_scopes(&self.scope, name)?;
        for scope in scopes {
            if scope == self.scope {
                self.recover()?;
                continue;
            }
            let subdir = Collection::from_scope(&scope)
                .map(|c| c.subdir())
                .or_else(|| {
                    // A persisted checkout ID can start with a dot (e.g. a
                    // hidden worktree). It is not a public project selector.
                    let id = scope.strip_prefix("projects/")?;
                    let mut parts = Path::new(id).components();
                    (matches!(
                        (parts.next(), parts.next()),
                        (Some(Component::Normal(_)), None)
                    ) && !id.contains(['/', '\\']))
                    .then(|| Path::new(PROJECTS_DIR).join(id))
                });
            if let Some(subdir) = subdir {
                let source = Source::Anchored(AnchoredDir::new(
                    self.state.persistent_path().to_owned(),
                    subdir.join(MEMORIES_DIR),
                ));
                Self::open(&self.state, scope, source)?.recover()?;
            }
        }
        Ok(())
    }

    /// Counts one recall of each live note among `names`.
    pub fn count_recalls(&self, names: &[&str]) -> Result<(), MemoryError> {
        let names = names
            .iter()
            .map(|name| note_name(name))
            .collect::<Result<Vec<_>, _>>()?;
        let names: Vec<_> = names.iter().map(String::as_str).collect();
        Ok(self.journal().count_recalls(&self.scope, &names)?)
    }

    /// Counts `session` reading the live note `name`, once per session: a
    /// note shown is not a note used, and a reread adds nothing.
    pub fn count_read(&self, name: &str, session: &str) -> Result<(), MemoryError> {
        self.journal()
            .count_read(&self.scope, &note_name(name)?, session, now_ms())?;
        Ok(())
    }

    /// Records that the live note `name` still holds, without an entry, so
    /// the tree and the view stay as they are. False when no live note has
    /// that name.
    pub fn confirm(&self, name: &str) -> Result<bool, MemoryError> {
        Ok(self
            .journal()
            .confirm(&self.scope, &note_name(name)?, now_ms())?)
    }

    /// Applies `group` as one step once the files' own changes are recorded:
    /// every note it names must still hold what the group expects, on disk
    /// as in the journal, or nothing changes and the answer is `None`. Files
    /// are replaced whole and never through a symbolic link, and files a
    /// failed write left half done are put back, byte for byte, before the
    /// error returns.
    pub fn apply_group(&self, group: &ChangeGroup) -> Result<Option<Vec<u64>>, MemoryError> {
        Self::apply_together(&[(self, group)], &[])
    }

    /// [`Self::apply_group`] for groups in several stores of one state
    /// directory, which apply together or not at all, keeping each of
    /// `moves` as lineage.
    pub fn apply_together(
        parts: &[(&MemoryStore, &ChangeGroup)],
        moves: &[Moved],
    ) -> Result<Option<Vec<u64>>, MemoryError> {
        let Some((first, _)) = parts.first() else {
            return Ok(Some(Vec::new()));
        };
        for (store, group) in parts {
            for change in &group.changes {
                let name = note_name(&change.name)?;
                if name != change.name {
                    return Err(MemoryError::InvalidName {
                        name: change.name.clone(),
                        reason: NAME_NOT_CANONICAL,
                    });
                }
            }
            store.ensure_available()?;
            store.reconcile()?;
        }
        let written: Vec<Vec<&NoteChange>> = parts
            .iter()
            .map(|(_, group)| {
                group
                    .changes
                    .iter()
                    .filter(|change| change.body != BodyChange::Keep)
                    .collect()
            })
            .collect();
        let images = parts
            .iter()
            .zip(&written)
            .map(|((store, _), written)| {
                written
                    .iter()
                    .map(|change| Ok((change.name.clone(), store.source.image(&change.name)?)))
                    .collect::<io::Result<HashMap<_, _>>>()
            })
            .collect::<io::Result<Vec<_>>>()?;
        let scoped: Vec<ScopedGroup<'_>> = parts
            .iter()
            .zip(&images)
            .map(|((store, group), images)| ScopedGroup {
                scope: &store.scope,
                group,
                images,
            })
            .collect();
        let moved = Cell::new(false);
        let applied = first.journal().apply_groups(&scoped, moves, || {
            for ((store, _), (written, images)) in parts.iter().zip(written.iter().zip(&images)) {
                for change in written {
                    if !store.holds_on_disk(change, &images[&change.name])? {
                        moved.set(true);
                        return Err(io::Error::other(NOTE_MOVED));
                    }
                }
            }
            for ((store, _), written) in parts.iter().zip(&written) {
                written.iter().try_for_each(|change| match &change.body {
                    BodyChange::Write(body) => store.source.replace(&change.name, body),
                    _ => store.source.unlink(&change.name),
                })?;
            }
            fault::reached(Fault::GroupWritten)
        });
        for (((store, _), images), written) in parts.iter().zip(&images).zip(&written) {
            store.unsee(written);
            match moved.get() {
                true => {
                    let untouched: HashSet<&str> = images.keys().map(String::as_str).collect();
                    store.recover_except(&untouched)?;
                }
                false if applied.is_err() => {
                    store.recover()?;
                }
                false => {}
            }
        }
        if moved.get() {
            info!(scope = %first.scope, "memory group left alone: a note changed on disk as it applied");
            return Ok(None);
        }
        for (store, _) in parts {
            store.tell();
        }
        Ok(applied?)
    }

    /// Makes the next reconcile read the files of `changes`, which a group
    /// may have written or removed, so a file it wrote and that went since
    /// is never missed.
    fn unsee(&self, changes: &[&NoteChange]) {
        let mut seen = lock(&self.seen);
        for change in changes {
            seen.insert(change.name.clone(), UNSEEN);
        }
    }

    /// Whether note `change` names still has the file it had when its group
    /// began, `image`, and that file holds what the group expects.
    fn holds_on_disk(&self, change: &NoteChange, image: &Option<String>) -> io::Result<bool> {
        let now = match self.source.image(&change.name) {
            Err(error) if error.kind() == io::ErrorKind::FileTooLarge => return Ok(false),
            now => now?,
        };
        Ok(now == *image
            && match change.expected.body {
                Holds::Any => true,
                Holds::Absent | Holds::RemovedBy(_) | Holds::NoLive | Holds::Lost(_) => {
                    now.is_none()
                }
                Holds::Body(hash) => now.is_some_and(|now| body_hash(journal_body(&now)) == hash),
            })
    }

    /// Puts back the files a group was rewriting when it stopped, once its
    /// lease on them lapsed: a file that holds what the group wrote gets what
    /// it held before, and any other file, one that cannot be read included,
    /// is left as it is. Returns how many notes were pending.
    pub fn recover(&self) -> Result<usize, MemoryError> {
        self.recover_except(&HashSet::new())
    }

    /// [`Self::recover`], leaving the files of `untouched` alone, as their
    /// group stopped before it wrote any.
    fn recover_except(&self, untouched: &HashSet<&str>) -> Result<usize, MemoryError> {
        let restored = self.journal().recover(&self.scope, now_ms(), |pending| {
            if untouched.contains(pending.name.as_str()) {
                return Ok(true);
            }
            let on_disk = match self.source.image(&pending.name) {
                Ok(on_disk) => on_disk,
                Err(error) => {
                    warn!(scope = %self.scope, note = %pending.name, %error, "an interrupted memory change waits until its note can be read");
                    return Ok(false);
                }
            };
            if on_disk != pending.after {
                return Ok(true);
            }
            match &pending.before {
                Some(before) => self.source.replace(&pending.name, before),
                None => self.source.unlink(&pending.name),
            }
            .map(|()| true)
        })?;
        if restored > 0 {
            info!(scope = %self.scope, notes = restored, "an interrupted memory change was put back");
        }
        Ok(restored)
    }

    /// Each note's cue words, by name.
    pub fn cues(&self) -> Result<HashMap<String, Vec<String>>, MemoryError> {
        Ok(self.journal().cues(&self.scope)?)
    }

    fn remove_if_present(&self, name: &str) -> io::Result<()> {
        match self.source.remove(name) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }

    /// The access counts of every note that has any, by name.
    pub fn accesses(&self) -> Result<HashMap<String, Access>, MemoryError> {
        Ok(self.journal().accesses(&self.scope)?)
    }

    /// Entries, nodes and the tree, read in one transaction.
    pub fn load(&self) -> Result<MemoryState, MemoryError> {
        let (entries, mut bodies, nodes) = self.journal().read(|journal| {
            let entries = journal.entries(&self.scope, 0)?;
            let short: Vec<u64> = entries
                .iter()
                .filter(|meta| kept_whole(meta))
                .map(|meta| meta.seq)
                .collect();
            let bodies: HashMap<u64, String> = journal
                .bodies(&self.scope, &short)?
                .into_iter()
                .map(|entry| (entry.meta.seq, entry.body))
                .collect();
            Ok((entries, bodies, journal.nodes(&self.scope)?))
        })?;
        let leaves = entries
            .iter()
            .map(|meta| leaf(meta, bodies.remove(&meta.seq)))
            .collect();
        let stored = nodes.iter().filter_map(|node| {
            let part = Part {
                level: node.level,
                index: node.index,
            };
            Some((part, node.text.clone()?))
        });
        let tree = Tree::new(leaves, stored);
        Ok(MemoryState {
            entries,
            nodes,
            tree,
        })
    }

    /// The view as the system prompt carries it.
    pub fn view(&self) -> Result<Block, MemoryError> {
        self.view_within(VIEW)
    }

    /// [`Self::view`] with `budget` bytes of lines instead of [`VIEW`].
    pub fn view_within(&self, budget: usize) -> Result<Block, MemoryError> {
        let tree = self.load()?.tree;
        Ok(tree.block(&tree.fold(budget), budget))
    }

    /// [`Self::view_within`] headed by the current rows of the topic index
    /// once the view folds, the tree's lines folded into the room the rows
    /// leave.
    pub fn view_indexed(&self, budget: usize) -> Result<Block, MemoryError> {
        let tree = self.load()?.tree;
        let parts = tree.fold(budget);
        if !index::folds(&tree, &parts, budget) {
            return Ok(tree.block(&parts, budget));
        }
        let rows = index::shown(&self.journal().index(&self.scope)?, budget);
        if rows.is_empty() {
            return Ok(tree.block(&parts, budget));
        }
        let room = budget.saturating_sub(rows.iter().map(|row| index::row_size(row)).sum());
        let mut block = tree.block(&tree.fold(room), room);
        block.index = rows;
        Ok(block)
    }

    /// The live notes as the journal last recorded them.
    pub fn current(&self) -> Result<Vec<Entry>, MemoryError> {
        Ok(self.journal().current(&self.scope)?)
    }

    /// The live version of each note, by name, as a writer that just read
    /// them all binds index rows to.
    #[cfg(test)]
    pub fn live_seqs(&self) -> Result<HashMap<String, u64>, MemoryError> {
        Ok(self
            .current()?
            .into_iter()
            .map(|entry| (entry.meta.name, entry.meta.seq))
            .collect())
    }

    /// The live notes that best match `query`, best first.
    pub fn search(&self, query: &str) -> Result<Vec<Hit>, MemoryError> {
        let current = self.journal().current(&self.scope)?;
        let cues = self.cues()?;
        Ok(search::search(
            &search::terms(query),
            current.iter().map(|entry| document(entry, &cues)),
        ))
    }

    /// [`Self::search`] widened for the decision engine to rank, each note
    /// with an excerpt of its body.
    pub fn search_pool(&self, query: &str) -> Result<Vec<Candidate>, MemoryError> {
        let current = self.journal().current(&self.scope)?;
        let cues = self.cues()?;
        Ok(search::pool(
            &search::terms(query),
            current.iter().map(|entry| document(entry, &cues)),
        ))
    }

    /// The live notes sharing the most of `words`, at most `limit`, leaving
    /// out those `skip` names.
    pub fn related(
        &self,
        words: &BTreeSet<String>,
        limit: usize,
        skip: impl Fn(&Document<'_>) -> bool,
    ) -> Result<Vec<Candidate>, MemoryError> {
        let current = self.journal().current(&self.scope)?;
        let cues = self.cues()?;
        let documents = current
            .iter()
            .map(|entry| document(entry, &cues))
            .filter(|document| !skip(document));
        Ok(search::related(words, documents, limit))
    }

    fn changed_body(
        &self,
        stat: &MemoryFileStat,
        live: &HashMap<String, [u8; 32]>,
        observed: &mut impl FnMut(&MemoryFileStat, &str),
    ) -> Result<Option<String>, MemoryError> {
        if stat.size > MAX_ENTRY_BODY_BYTES as u64 {
            return Err(MemoryError::TooLarge {
                name: stat.name.clone(),
                bytes: stat.size,
            });
        }
        let content = self.source.read(&stat.name)?;
        observed(stat, &content);
        let body = journal_body(&content);
        Ok((live.get(&stat.name) != Some(&body_hash(body))).then(|| body.to_owned()))
    }

    fn ensure_available(&self) -> Result<(), MemoryError> {
        if self.available() {
            Ok(())
        } else {
            Err(MemoryError::Unavailable(self.source.dir()))
        }
    }

    /// Forgets what the store saw of its folder and purges its whole
    /// journal, once the folder went on purpose, as when a hub stops
    /// sharing a collection with this machine. Answers how many entries
    /// went.
    pub fn purge_all(&self) -> Result<u64, MemoryError> {
        lock(&self.seen).clear();
        Ok(self.journal().purge(&self.scope)?)
    }

    fn purge(&self) -> Result<(), MemoryError> {
        let journal = self.journal();
        if journal.len(&self.scope)? > 0 {
            let entries = journal.purge(&self.scope)?;
            info!(scope = %self.scope, entries, "memory notes directory is gone, so its journal was purged");
        }
        Ok(())
    }
}

/// The journal's name for the note at `path` in the notes directory: its
/// parts joined by `/`. Refuses anything that could leave the directory, and
/// hidden parts, which reconcile skips.
pub fn note_name(path: &str) -> Result<String, MemoryError> {
    let invalid = |reason| {
        Err(MemoryError::InvalidName {
            name: path.to_owned(),
            reason,
        })
    };
    let bytes = path.as_bytes();
    let drive_letter = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    if path.contains('\0') || path.starts_with(['/', '\\']) || drive_letter {
        return invalid(NAME_MUST_BE_RELATIVE);
    }
    let mut parts = Vec::new();
    for component in Path::new(path).components() {
        match component {
            Component::Normal(part) => {
                let part = part.to_string_lossy();
                if part.starts_with(HIDDEN_PREFIX) {
                    return invalid(NAME_HIDDEN);
                }
                parts.push(part.to_lowercase());
            }
            Component::CurDir => {}
            Component::ParentDir => return invalid(NAME_TRAVERSAL),
            Component::RootDir | Component::Prefix(_) => return invalid(NAME_MUST_BE_RELATIVE),
        }
    }
    if parts.is_empty() {
        return invalid(NAME_REQUIRED);
    }
    Ok(parts.join(NAME_SEPARATOR))
}

/// A note as the journal keeps it: without the YAML frontmatter earlier
/// releases kept its tags in. A fence that never closes is text.
pub use caudra_storage::memory_groups::journal_body;

pub fn now_ms() -> i64 {
    Timestamp::now().as_millisecond()
}

/// The directory the notes of the project at `cwd` live in on this machine.
pub fn local_dir(cwd: &Path) -> Result<PathBuf, MemoryError> {
    Ok(notes_dir(&StateDir::resolve()?, &project_subdir(cwd)))
}

/// The state-directory-relative home of the project whose state directory
/// is named `id`, `None` for an id that is not one visible path segment.
fn project_dir(id: &str) -> Option<PathBuf> {
    let mut parts = Path::new(id).components();
    let segment = matches!(
        (parts.next(), parts.next()),
        (Some(Component::Normal(_)), None)
    ) && !id.starts_with(HIDDEN_PREFIX)
        && !id.contains(['/', '\\']);
    segment.then(|| Path::new(PROJECTS_DIR).join(id))
}

/// The journal scope of the memory of the project whose state directory is
/// named `id`.
pub fn project_scope(id: &str) -> String {
    format!("{PROJECTS_DIR}{NAME_SEPARATOR}{id}")
}

/// The project whose memory the journal keeps under `scope`: the name of
/// its state directory, `None` for any other scope.
pub fn project_of_scope(scope: &str) -> Option<&str> {
    local_id_of_scope(scope).filter(|id| project_dir(id).is_some())
}

/// The same, also for a folder whose name is hidden.
pub(crate) fn local_id_of_scope(scope: &str) -> Option<&str> {
    scope
        .strip_prefix(PROJECTS_DIR)?
        .strip_prefix(NAME_SEPARATOR)
}

/// A read handle for the note files in a catalog scope, without opening and
/// retaining a store (and database connection) for every project on the machine.
pub fn folder_of(state: &StateDir, scope: &str) -> Option<AnchoredDir> {
    let subdir = Collection::from_scope(scope)
        .map(|c| c.subdir())
        .or_else(|| project_of_scope(scope).and_then(project_dir))?;
    Some(AnchoredDir::new(
        state.persistent_path().to_path_buf(),
        subdir.join(MEMORIES_DIR),
    ))
}

/// The name of each project state directory under `state` that holds a
/// notes folder, sorted.
pub fn project_ids(state: &StateDir) -> io::Result<Vec<String>> {
    project_ids_while(state, || true)
}

pub fn project_ids_while(
    state: &StateDir,
    mut visit: impl FnMut() -> bool,
) -> io::Result<Vec<String>> {
    let entries = match fs::read_dir(state.persistent_path().join(PROJECTS_DIR)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut ids = Vec::new();
    for entry in entries {
        if !visit() {
            break;
        }
        let entry = entry?;
        if let Some(id) = entry.file_name().to_str()
            && project_dir(id).is_some()
            && entry.path().join(MEMORIES_DIR).is_dir()
        {
            ids.push(id.to_owned());
        }
    }
    ids.sort();
    Ok(ids)
}

/// The directory a global collection's notes live in under `state`.
pub fn collection_dir(state: &StateDir, collection: &Collection) -> PathBuf {
    notes_dir(state, &collection.subdir())
}

/// The name comes from [`project_subdir`], which plans share: any drift
/// silently orphans notes a user already wrote.
fn notes_dir(state: &StateDir, subdir: &Path) -> PathBuf {
    state.persistent_path().join(subdir).join(MEMORIES_DIR)
}

/// The store open on `scope`, or a new one when none is or the one open
/// reads another folder. A new store's scope gets its collection row.
fn shared(
    state: &StateDir,
    scope: String,
    source: Source,
    absence: Absence,
) -> Result<Arc<MemoryStore>, MemoryError> {
    let key = (state.persistent_path().to_path_buf(), scope);
    let mut stores = lock(&STORES);
    if let Some(store) = stores
        .get(&key)
        .filter(|store| store.source.serves(&source))
    {
        return Ok(Arc::clone(store));
    }
    let store = Arc::new(MemoryStore::open_kept(
        state,
        key.1.clone(),
        source,
        absence,
    )?);
    let ensured = {
        let journal = store.journal();
        let rows = journal.collections();
        match Collection::from_scope(&store.scope) {
            Some(collection) => rows.ensure_shared(&collection, CreatedBy::System, None),
            None => rows.ensure_local(&store.scope),
        }
    };
    if let Err(error) = ensured {
        warn!(scope = %store.scope, %error, "memory collection row not added");
    }
    stores.insert(key, Arc::clone(&store));
    Ok(store)
}

/// Every regular file under `dir` that is not hidden, symlinks followed, as
/// the old tool accepted any name. `None` when `dir` does not exist.
pub(crate) fn local_listing(dir: &Path) -> Result<Option<Vec<MemoryFileStat>>, MemoryError> {
    let mut files = Vec::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(relative) = pending.pop() {
        let entries = match fs::read_dir(dir.join(&relative)) {
            Ok(entries) => entries,
            Err(error)
                if error.kind() == io::ErrorKind::NotFound && relative.as_os_str().is_empty() =>
            {
                return Ok(None);
            }
            Err(error) if relative.as_os_str().is_empty() => return Err(error.into()),
            Err(error) => {
                warn!(directory = %relative.display(), %error, "memory notes directory skipped");
                continue;
            }
        };
        for entry in entries.filter_map(Result::ok) {
            let name = entry.file_name();
            if name.to_string_lossy().starts_with(HIDDEN_PREFIX) {
                continue;
            }
            let path = relative.join(&name);
            let Ok(metadata) = fs::metadata(entry.path()) else {
                continue;
            };
            if metadata.is_dir() && !entry.file_type().is_ok_and(|kind| kind.is_symlink()) {
                pending.push(path);
            } else if metadata.is_file()
                && let Some(name) = path.to_str().map(|_| joined(&path))
            {
                files.push(MemoryFileStat {
                    name,
                    size: metadata.len(),
                    modified_ms: metadata
                        .modified()
                        .ok()
                        .and_then(|modified| Timestamp::try_from(modified).ok())
                        .map_or(0, |modified| modified.as_millisecond()),
                });
            }
        }
    }
    files.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(Some(files))
}

fn joined(path: &Path) -> String {
    path.components()
        .filter_map(|component| match component {
            Component::Normal(part) => Some(part.to_string_lossy()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(NAME_SEPARATOR)
}

fn stamp(stat: &MemoryFileStat) -> (u64, i64) {
    (stat.size, stat.modified_ms)
}

/// Whether the entry may be its own line, so the tree needs its body.
fn kept_whole(meta: &EntryMeta) -> bool {
    meta.kind == EntryKind::Note
        && !meta.forgotten
        && usize::try_from(meta.body_bytes).is_ok_and(|bytes| tree::fits(&meta.name, bytes))
}

pub fn leaf_kind(meta: &EntryMeta) -> LeafKind {
    match (meta.forgotten, meta.kind) {
        (true, _) => LeafKind::Forgotten,
        (false, EntryKind::Note) => LeafKind::Note,
        (false, EntryKind::Delete) => LeafKind::Delete,
    }
}

fn leaf(meta: &EntryMeta, body: Option<String>) -> Leaf {
    Leaf {
        kind: leaf_kind(meta),
        name: meta.name.clone(),
        heading: meta.heading.clone(),
        body,
    }
}

/// `entry` as search reads it, with the cue words `cues` holds for it.
pub(super) fn document<'a>(
    entry: &'a Entry,
    cues: &'a HashMap<String, Vec<String>>,
) -> Document<'a> {
    Document {
        seq: entry.meta.seq,
        name: &entry.meta.name,
        heading: &entry.meta.heading,
        body: &entry.body,
        cues: cues.get(&entry.meta.name).map_or(&[], Vec::as_slice),
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::time::{Duration, SystemTime};

    use tempfile::TempDir;
    use test_case::test_case;

    use caudra_storage::memory_groups::{Expected, Ledger};
    use caudra_storage::memory_index::IndexRow;

    use super::*;

    const SCOPE: &str = "projects/test";
    const SESSION: &str = "session-a";
    const NOTE: &str = "a.md";
    const RELEASE: &str = "release.md";
    const LEGACY: &str = "Release.md";
    const OTHER: &str = "b.md";
    const BODY: &str = "# Alpha\nfirst body\n";
    const EDITED: &str = "# Alpha\nedited body\n";
    const TAGGED: &str = "---\ntags: [gotchas]\n---\n# Alpha\nfirst body\n";
    const COLLECTION: &str = "work";
    const EMPTY_IS_AVAILABLE: &str = "a collection that never held notes is ready to write";
    const JOURNAL_KEPT: &str = "a missing collection folder must never purge its journal";
    const NOT_RECREATED: &str = "a refused write must not create the missing folder";
    const OTHER_SESSION: &str = "session-b";
    const AUTHOR_MODEL: &str = "anthropic/claude-test";
    const EVIDENCE_REF: &str = "session-a/item";
    const READ_ONCE: &str = "a session's rereads must count once";
    const SAME_SIZE_EDIT: &str = "# Alpha\nfirst BODY\n";
    const GROUP_BODY: &str = "# Alpha\nrevised\n";
    #[cfg(unix)]
    const TARGET: &str = "target.md";
    /// Too few bytes for eight short notes a line each.
    const FOLDING_BUDGET: usize = 250;
    const INDEX_TOPIC: &str = "alpha";
    const INDEX_CUE: &str = "write the first body";
    const CRASHED: &str = "the process stopped mid group";
    const CONFIRM_APPENDED: &str =
        "a confirmation must leave the journal and the view as they were";

    struct Fixture {
        _state: TempDir,
        dir: PathBuf,
        store: MemoryStore,
    }

    fn fixture() -> Fixture {
        let state = TempDir::new().unwrap();
        let dir = state.path().join(MEMORIES_DIR);
        let store = MemoryStore::open(
            &StateDir::from_path(state.path().to_path_buf()),
            SCOPE.to_owned(),
            Source::Local(dir.clone()),
        )
        .unwrap();
        Fixture {
            _state: state,
            dir,
            store,
        }
    }

    impl Fixture {
        fn put(&self, name: &str, content: &str, age_secs: u64) {
            let path = self.dir.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, content).unwrap();
            File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(SystemTime::now() - Duration::from_secs(age_secs))
                .unwrap();
        }

        fn entries(&self) -> Vec<EntryMeta> {
            self.store.journal().entries(SCOPE, 0).unwrap()
        }

        fn names(&self) -> Vec<(EntryKind, String)> {
            self.entries()
                .into_iter()
                .map(|meta| (meta.kind, meta.name))
                .collect()
        }
    }

    fn session() -> EntryOrigin {
        EntryOrigin::Session(SESSION.to_owned())
    }

    #[test]
    fn case_variants_share_one_note_and_forget_leaves_other_files_alone() {
        let fixture = fixture();
        let store = &fixture.store;
        store.write(OTHER, BODY, &session()).unwrap();
        store.write(LEGACY, BODY, &session()).unwrap();
        assert_eq!(store.file(RELEASE).unwrap().as_deref(), Some(BODY));
        store.write(RELEASE, EDITED, &session()).unwrap();
        assert_eq!(store.file(LEGACY).unwrap().as_deref(), Some(EDITED));
        assert_eq!(store.live_count().unwrap(), 2);
        store.forget(RELEASE).unwrap();
        assert_eq!(store.file(LEGACY).unwrap(), None);
        assert_eq!(store.file(OTHER).unwrap().as_deref(), Some(BODY));
        assert!(store.reconcile().unwrap().is_empty());
        assert_eq!(store.live_count().unwrap(), 1);
    }

    #[test_case(LEGACY, RELEASE ; "plain")]
    #[test_case("Ops/Release.md", "ops/release.md" ; "nested")]
    fn reconcile_retires_the_old_spelling_once(old: &str, new: &str) {
        let fixture = fixture();
        fixture.put(old, BODY, 0);
        let store = &fixture.store;
        let note = JournalChange::Note {
            name: old.to_owned(),
            body: BODY.to_owned(),
            created_ms: now_ms(),
            provenance: Provenance::default(),
        };
        store
            .journal()
            .append(SCOPE, note, &session(), || Ok(()))
            .unwrap();
        assert_eq!(store.reconcile().unwrap().len(), 2);
        assert!(store.reconcile().unwrap().is_empty());
        assert_eq!(store.live_count().unwrap(), 1);
        assert!(store.journal().live(SCOPE, old).unwrap().is_none());
        assert_eq!(
            store.journal().live(SCOPE, new).unwrap().unwrap().body,
            BODY
        );
        assert_eq!(store.listing().unwrap().unwrap()[0].name, new);
        store.forget(old).unwrap();
        assert_eq!(store.file(new).unwrap(), None);
    }

    #[test]
    fn import_takes_every_note_oldest_first_without_frontmatter() {
        let fixture = fixture();
        fixture.put(OTHER, BODY, 10);
        fixture.put(NOTE, TAGGED, 20);
        fixture.put("nested/c", BODY, 5);
        fixture.put(".hidden.md", BODY, 30);

        assert_eq!(fixture.store.reconcile().unwrap(), [0, 1, 2]);

        let entries = fixture.entries();
        let names: Vec<&str> = entries.iter().map(|meta| meta.name.as_str()).collect();
        assert_eq!(names, [NOTE, OTHER, "nested/c"]);
        assert!(
            entries
                .iter()
                .all(|meta| meta.origin == EntryOrigin::Import)
        );
        let first = fixture.store.journal().entry(SCOPE, 0).unwrap().unwrap();
        assert_eq!(first.body, BODY);
        assert_eq!(first.meta.heading, "Alpha");
    }

    #[test]
    fn reconcile_records_edits_and_deletions_as_external() {
        let fixture = fixture();
        fixture.put(NOTE, BODY, 20);
        fixture.put(OTHER, BODY, 20);
        fixture.store.reconcile().unwrap();

        fixture.put(NOTE, EDITED, 0);
        fs::remove_file(fixture.dir.join(OTHER)).unwrap();

        assert_eq!(fixture.store.reconcile().unwrap(), [2, 3]);
        assert_eq!(
            fixture.names()[2..],
            [
                (EntryKind::Note, NOTE.to_owned()),
                (EntryKind::Delete, OTHER.to_owned())
            ]
        );
        assert!(
            fixture.entries()[2..]
                .iter()
                .all(|meta| meta.origin == EntryOrigin::External)
        );
        assert!(fixture.store.reconcile().unwrap().is_empty());
    }

    #[test]
    fn reconcile_after_a_tool_write_appends_nothing() {
        let fixture = fixture();
        assert_eq!(
            fixture.store.write(NOTE, TAGGED, &session()).unwrap(),
            Some(0)
        );

        assert!(fixture.store.reconcile().unwrap().is_empty());
        assert_eq!(fs::read_to_string(fixture.dir.join(NOTE)).unwrap(), TAGGED);
        assert_eq!(fixture.entries()[0].origin, session());
    }

    #[test]
    fn rewriting_the_same_text_appends_nothing() {
        let fixture = fixture();
        fixture.store.write(NOTE, BODY, &session()).unwrap();

        assert_eq!(fixture.store.write(NOTE, BODY, &session()).unwrap(), None);
        assert_eq!(
            fixture.store.write(NOTE, EDITED, &session()).unwrap(),
            Some(1)
        );
    }

    #[test]
    fn delete_removes_the_file_and_records_it() {
        let fixture = fixture();
        fixture.store.write(NOTE, BODY, &session()).unwrap();

        assert_eq!(fixture.store.delete(NOTE, &session()).unwrap(), Some(1));
        assert!(!fixture.dir.join(NOTE).exists());
        assert!(fixture.store.delete(NOTE, &session()).is_err());
    }

    #[test]
    fn changes_outside_the_notes_directory_are_refused() {
        let fixture = fixture();
        let escape = "../escaped.md";

        assert!(matches!(
            fixture.store.write(escape, BODY, &session()),
            Err(MemoryError::InvalidName {
                reason: NAME_TRAVERSAL,
                ..
            })
        ));
        assert!(fixture.store.delete(escape, &session()).is_err());
        assert!(fixture.store.forget(escape).is_err());
        assert!(!fixture.dir.join(escape).exists());
    }

    #[test]
    fn a_missing_directory_purges_the_journal() {
        let fixture = fixture();
        fixture.store.write(NOTE, BODY, &session()).unwrap();

        fs::remove_dir_all(&fixture.dir).unwrap();
        fixture.store.reconcile().unwrap();

        assert_eq!(fixture.store.journal().len(SCOPE).unwrap(), 0);
    }

    struct Global {
        state: TempDir,
        collection: Collection,
    }

    fn global() -> Global {
        Global {
            state: TempDir::new().unwrap(),
            collection: Collection::new(COLLECTION).unwrap(),
        }
    }

    impl Global {
        fn state(&self) -> StateDir {
            StateDir::from_path(self.state.path().to_path_buf())
        }

        fn open(&self) -> Arc<MemoryStore> {
            MemoryStore::global(&self.state(), &self.collection).unwrap()
        }

        fn dir(&self, store: &MemoryStore) -> PathBuf {
            store.source().dir()
        }

        /// A project's store in the same state directory.
        fn project(&self) -> MemoryStore {
            let dir = self.state.path().join(MEMORIES_DIR);
            MemoryStore::open(&self.state(), SCOPE.to_owned(), Source::Local(dir)).unwrap()
        }
    }

    #[test]
    fn a_move_writes_the_collection_and_deletes_the_project_note_in_one_step() {
        let global = global();
        let project = global.project();
        let collection = global.open();
        project.write(NOTE, TAGGED, &session()).unwrap();

        let moved = project
            .move_to(NOTE, &collection, &EntryOrigin::External)
            .unwrap();

        assert_eq!(moved, Some([0, 1]));
        assert!(!global.state.path().join(MEMORIES_DIR).join(NOTE).exists());
        assert_eq!(
            fs::read_to_string(global.dir(&collection).join(NOTE)).unwrap(),
            TAGGED
        );
        assert!(project.journal().live(SCOPE, NOTE).unwrap().is_none());
        assert_eq!(
            collection
                .journal()
                .live(collection.scope(), NOTE)
                .unwrap()
                .unwrap()
                .body,
            BODY
        );
        assert!(project.reconcile().unwrap().is_empty());
        assert!(collection.reconcile().unwrap().is_empty());
    }

    #[cfg(all(
        debug_assertions,
        any(
            windows,
            target_os = "linux",
            target_os = "android",
            target_vendor = "apple"
        )
    ))]
    #[test_case("destination"; "competing_create")]
    #[test_case("rewrite"; "open_inode_edited")]
    #[test_case("both"; "source_recreated_before_restore")]
    #[test_case("published"; "source_recreated_after_publish")]
    #[test_case("late_write"; "open_inode_edited_after_publish")]
    fn move_preserves_racing_files_and_reconciles_both_journals(race: &'static str) {
        use std::io::Write;
        let g = global();
        let source = g.project();
        let target = g.open();
        let seq = source
            .write(NOTE, BODY, &EntryOrigin::External)
            .unwrap()
            .unwrap();
        let original = source.source.dir().join(NOTE);
        let destination = target.source.dir().join(NOTE);
        let mut writer = fs::OpenOptions::new().write(true).open(&original).unwrap();
        fault::at(
            if matches!(race, "published" | "late_write") {
                Fault::MovePublished
            } else {
                Fault::MoveCaptured
            },
            move || match race {
                "destination" => fs::write(destination, "another destination"),
                "rewrite" | "late_write" => {
                    writer.set_len(0)?;
                    writer.write_all(b"edited through open handle")
                }
                _ => fs::write(original, "new source"),
            },
        );
        assert!(
            source
                .move_at(NOTE, &target, &EntryOrigin::External, Some(seq))
                .is_err()
        );
        for store in [&source, target.as_ref()] {
            for entry in store.journal().current(store.scope()).unwrap() {
                assert_eq!(
                    store.file(&entry.meta.name).unwrap().as_deref(),
                    Some(entry.body.as_str())
                );
            }
        }
        let (src, dst) = match race {
            "destination" => (BODY, Some("another destination")),
            "rewrite" => ("edited through open handle", None),
            "published" => ("new source", Some(BODY)),
            "late_write" => ("edited through open handle", Some(BODY)),
            _ => {
                let entries = source.journal().current(source.scope()).unwrap();
                assert!(
                    entries
                        .iter()
                        .any(|e| e.meta.name.starts_with("recovered-move-") && e.body == BODY)
                );
                ("new source", None)
            }
        };
        assert_eq!(source.file(NOTE).unwrap().as_deref(), Some(src));
        assert_eq!(target.file(NOTE).unwrap().as_deref(), dst);
        assert_eq!(
            source
                .journal()
                .live(source.scope(), NOTE)
                .unwrap()
                .unwrap()
                .body,
            src
        );
        assert_eq!(
            target
                .journal()
                .live(target.scope(), NOTE)
                .unwrap()
                .map(|e| e.body)
                .as_deref(),
            dst
        );
    }

    #[test]
    fn completed_move_is_isolated_from_a_still_open_source_writer() {
        use std::io::Write;
        let g = global();
        let source = g.project();
        let target = g.open();
        let seq = source
            .write(NOTE, BODY, &EntryOrigin::External)
            .unwrap()
            .unwrap();
        let mut writer = fs::OpenOptions::new()
            .write(true)
            .open(source.source.dir().join(NOTE))
            .unwrap();
        source
            .move_at(NOTE, &target, &EntryOrigin::External, Some(seq))
            .unwrap()
            .unwrap();
        writer.write_all(b"changed after success").unwrap();
        writer.sync_all().unwrap();
        assert_eq!(target.file(NOTE).unwrap().as_deref(), Some(BODY));
        assert_eq!(
            target
                .journal()
                .live(target.scope(), NOTE)
                .unwrap()
                .unwrap()
                .body,
            BODY
        );
    }

    #[test]
    fn a_move_keeps_the_writer_the_evidence_and_the_counts() {
        let global = global();
        let project = global.project();
        let collection = global.open();
        let provenance = Provenance {
            model: Some(AUTHOR_MODEL.to_owned()),
            evidence: vec![EVIDENCE_REF.to_owned()],
        };
        project
            .write_with(NOTE, BODY, &session(), provenance.clone())
            .unwrap();
        project.count_recalls(&[NOTE]).unwrap();

        project
            .move_to(NOTE, &collection, &EntryOrigin::External)
            .unwrap();

        let moved = collection
            .journal()
            .live(collection.scope(), NOTE)
            .unwrap()
            .unwrap();
        assert_eq!(moved.meta.provenance, provenance);
        assert_eq!(collection.accesses().unwrap()[NOTE].recalled, 1);
        assert!(project.accesses().unwrap().is_empty());
    }

    #[test_case(true ; "source")]
    #[test_case(false ; "destination")]
    #[cfg(unix)]
    fn a_move_refuses_a_link_in_place_of_the_project_notes_root(source: bool) {
        let global = global();
        let project = MemoryStore::project(&global.state(), COLLECTION)
            .unwrap()
            .unwrap();
        let shared = global.open();
        let outside = TempDir::new().unwrap();
        let dir = project.source().dir();
        fs::create_dir_all(dir.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(outside.path(), &dir).unwrap();
        let (from, to) = if source {
            fs::write(outside.path().join(NOTE), BODY).unwrap();
            (&project, &shared)
        } else {
            shared.write(NOTE, BODY, &session()).unwrap();
            (&shared, &project)
        };
        assert!(from.move_to(NOTE, to, &session()).is_err());
        assert_eq!(outside.path().join(NOTE).exists(), source);
    }

    #[test]
    fn a_move_onto_a_note_of_the_same_name_changes_nothing() {
        let global = global();
        let project = global.project();
        let collection = global.open();
        project.write(NOTE, BODY, &session()).unwrap();
        collection.write(NOTE, EDITED, &session()).unwrap();

        assert!(matches!(
            project.move_to(NOTE, &collection, &EntryOrigin::External),
            Err(MemoryError::Journal(MemoryJournalError::Taken { .. }))
        ));
        assert_eq!(
            fs::read_to_string(global.state.path().join(MEMORIES_DIR).join(NOTE)).unwrap(),
            BODY
        );
        assert_eq!(
            fs::read_to_string(global.dir(&collection).join(NOTE)).unwrap(),
            EDITED
        );
    }

    #[test]
    fn a_collection_lives_under_global_in_the_state_directory() {
        let global = global();

        let store = global.open();

        assert_eq!(store.scope(), format!("global/{COLLECTION}"));
        assert_eq!(
            global.dir(&store),
            global
                .state
                .path()
                .join("global")
                .join(COLLECTION)
                .join(MEMORIES_DIR)
        );
        assert!(store.available(), "{EMPTY_IS_AVAILABLE}");
    }

    #[test]
    fn a_missing_collection_folder_purges_nothing_and_comes_back_whole() {
        let global = global();
        let store = global.open();
        store.write(NOTE, BODY, &session()).unwrap();
        let dir = global.dir(&store);
        let parked = global.state.path().join("parked");
        fs::rename(&dir, &parked).unwrap();

        assert!(store.reconcile().unwrap().is_empty());
        assert_eq!(
            store.journal().len(store.scope()).unwrap(),
            1,
            "{JOURNAL_KEPT}"
        );
        assert!(!store.available());
        assert!(matches!(
            store.write(OTHER, BODY, &session()),
            Err(MemoryError::Unavailable(_))
        ));
        assert!(matches!(
            store.delete(NOTE, &session()),
            Err(MemoryError::Unavailable(_))
        ));
        assert!(!dir.exists(), "{NOT_RECREATED}");

        fs::rename(&parked, &dir).unwrap();

        assert!(store.available());
        assert!(store.reconcile().unwrap().is_empty());
        assert_eq!(
            store
                .journal()
                .live(store.scope(), NOTE)
                .unwrap()
                .unwrap()
                .body,
            BODY
        );
    }

    #[test]
    fn forget_removes_the_file_and_blanks_every_version() {
        let fixture = fixture();
        fixture.store.write(NOTE, BODY, &session()).unwrap();
        fixture.store.write(NOTE, EDITED, &session()).unwrap();

        let report = fixture.store.forget(NOTE).unwrap();

        assert_eq!(report.entries, 2);
        assert!(!fixture.dir.join(NOTE).exists());
        assert!(fixture.store.reconcile().unwrap().is_empty());
        let tree = fixture.store.load().unwrap().tree;
        assert_eq!(tree.line(&Part::leaf(0)), format!("forgotten {NOTE}"));
    }

    #[test]
    fn a_session_reading_a_note_again_counts_once() {
        let fixture = fixture();
        fixture.store.write(NOTE, BODY, &session()).unwrap();

        for reader in [SESSION, SESSION, OTHER_SESSION] {
            fixture.store.count_read(NOTE, reader).unwrap();
        }

        assert_eq!(
            fixture.store.accesses().unwrap()[NOTE].read,
            2,
            "{READ_ONCE}"
        );
    }

    #[test_case(FOLDING_BUDGET, true ; "a_view_that_folds_opens_with_its_index")]
    #[test_case(VIEW, false ; "a_view_with_a_line_per_entry_gets_none")]
    fn the_index_heads_only_a_view_that_folds(budget: usize, indexed: bool) {
        let fixture = fixture();
        for index in 0..8 {
            fixture
                .store
                .write(&format!("{index}.md"), BODY, &session())
                .unwrap();
        }
        let row = IndexRow {
            topic: INDEX_TOPIC.to_owned(),
            cue: INDEX_CUE.to_owned(),
            names: vec!["0.md".to_owned()],
        };
        let read = fixture.store.live_seqs().unwrap();
        fixture
            .store
            .journal()
            .replace_index(SCOPE, &[row], &read, None)
            .unwrap();

        let view = fixture.store.view_indexed(budget).unwrap();

        assert_eq!(!view.index.is_empty(), indexed);
        assert!(view.size() <= budget);
        assert_eq!(Block::parse(&view.render()), Some(view));
    }

    #[test]
    fn confirming_a_note_leaves_the_journal_and_the_view_alone() {
        let fixture = fixture();
        fixture.store.write(NOTE, BODY, &session()).unwrap();
        let lines = |store: &MemoryStore| -> Vec<String> {
            let view = store.view().unwrap();
            view.lines.into_iter().map(|line| line.text).collect()
        };
        let before = lines(&fixture.store);

        assert!(fixture.store.confirm(NOTE).unwrap());

        assert_eq!(fixture.entries().len(), 1, "{CONFIRM_APPENDED}");
        assert_eq!(lines(&fixture.store), before, "{CONFIRM_APPENDED}");
        assert!(
            fixture.store.accesses().unwrap()[NOTE]
                .last_verified_ms
                .is_some()
        );
    }

    #[test]
    fn short_notes_are_their_own_lines() {
        let fixture = fixture();
        fixture.store.write(NOTE, BODY, &session()).unwrap();
        fixture
            .store
            .write(OTHER, &"x".repeat(tree::NODE), &session())
            .unwrap();

        let view = fixture.store.view().unwrap();

        assert_eq!(
            view.lines[0].text,
            format!("note {NOTE} {}", BODY.replace('\n', " "))
        );
        assert!(view.lines[1].pending());
        assert_eq!(view.through(), 2);
    }

    fn revise(expected: &str) -> ChangeGroup {
        ChangeGroup {
            changes: vec![NoteChange {
                name: NOTE.to_owned(),
                expected: Expected {
                    body: Holds::Body(body_hash(expected)),
                    cues: None,
                },
                body: BodyChange::Write(GROUP_BODY.to_owned()),
                cues: None,
                verified: None,
            }],
            origin: EntryOrigin::Dream(1),
            provenance: Provenance::default(),
            ledger: Ledger::Silent,
            now_ms: now_ms(),
        }
    }

    #[test]
    fn a_group_leaves_a_note_edited_on_disk_behind_the_journal_s_back() {
        let fixture = fixture();
        fixture.put(NOTE, BODY, 60);
        fixture.store.reconcile().unwrap();
        let path = fixture.dir.join(NOTE);
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        fs::write(&path, SAME_SIZE_EDIT).unwrap();
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(modified)
            .unwrap();

        let applied = fixture.store.apply_group(&revise(BODY)).unwrap();

        assert_eq!(applied, None);
        assert_eq!(fs::read_to_string(&path).unwrap(), SAME_SIZE_EDIT);
        assert!(fixture.store.journal().pending(SCOPE).unwrap().is_empty());
    }

    #[test]
    fn recovery_puts_back_a_note_s_file_byte_for_byte() {
        let fixture = fixture();
        fixture.put(NOTE, TAGGED, 60);
        fixture.store.reconcile().unwrap();
        let path = fixture.dir.join(NOTE);
        let images = HashMap::from([(NOTE.to_owned(), Some(TAGGED.to_owned()))]);

        let failed = fixture
            .store
            .journal()
            .apply_group(SCOPE, &revise(BODY), &images, || {
                fs::write(&path, GROUP_BODY)?;
                Err(io::Error::other(CRASHED))
            });

        assert!(failed.is_err());
        assert_eq!(fixture.store.recover().unwrap(), 1);
        assert_eq!(fs::read_to_string(&path).unwrap(), TAGGED);
    }

    #[cfg(unix)]
    #[test]
    fn a_group_never_writes_through_a_symbolic_link() {
        let fixture = fixture();
        fixture.put(TARGET, BODY, 60);
        std::os::unix::fs::symlink(fixture.dir.join(TARGET), fixture.dir.join(NOTE)).unwrap();
        fixture.store.reconcile().unwrap();

        let refused = fixture.store.apply_group(&revise(BODY));

        assert!(
            matches!(refused, Err(MemoryError::Io(error)) if error.to_string() == NOTE_THROUGH_LINK)
        );
        assert_eq!(fs::read_to_string(fixture.dir.join(TARGET)).unwrap(), BODY);
    }

    #[test_case("Ops/Release.MD", Ok("ops/release.md") ; "each_part")]
    #[test_case("Ä/Änderung.md", Ok("ä/änderung.md") ; "unicode")]
    #[test_case("a.md", Ok("a.md") ; "plain")]
    #[test_case("./dir/./a.md", Ok("dir/a.md") ; "current_dir_parts_dropped")]
    #[test_case("", Err(NAME_REQUIRED) ; "empty")]
    #[test_case(".", Err(NAME_REQUIRED) ; "only_current_dir")]
    #[test_case("/etc/passwd", Err(NAME_MUST_BE_RELATIVE) ; "absolute")]
    #[test_case("C:notes.md", Err(NAME_MUST_BE_RELATIVE) ; "drive_letter")]
    #[test_case("../a.md", Err(NAME_TRAVERSAL) ; "parent")]
    #[test_case("dir/.a.md", Err(NAME_HIDDEN) ; "hidden")]
    fn note_names(path: &str, expected: Result<&str, &str>) {
        let name = note_name(path).map_err(|error| match error {
            MemoryError::InvalidName { reason, .. } => reason,
            other => panic!("unexpected error {other}"),
        });
        assert_eq!(name, expected.map(str::to_owned));
    }

    #[test_case(BODY, BODY ; "no_frontmatter")]
    #[test_case(TAGGED, BODY ; "frontmatter")]
    #[test_case("---\nnever closed\n", "---\nnever closed\n" ; "unclosed_fence")]
    #[test_case("---\r\ntags: [a]\r\n---\r\nbody", "body" ; "crlf")]
    fn journal_bodies(content: &str, expected: &str) {
        assert_eq!(journal_body(content), expected);
    }

    /// Forgets cut short, as a debug build's fault points stop them.
    #[cfg(all(debug_assertions, unix))]
    mod faults {
        use std::os::unix::fs::symlink;

        use test_case::test_case;

        use super::*;

        const PEER: &str = "node-a";
        const ELSEWHERE: &str = "elsewhere";
        const LINKED: &str = "linked";
        const LINKED_NOTE: &str = "linked/a.md";

        #[test]
        fn a_note_forgotten_as_reconcile_reads_it_leaves_no_text_in_the_journal() {
            let fixture = fixture();
            fs::create_dir_all(&fixture.dir).unwrap();
            let file = fixture.dir.join(NOTE);
            fs::write(&file, BODY).unwrap();
            let state = StateDir::from_path(fixture._state.path().to_path_buf());
            fault::at(Fault::ReconcileRead, move || {
                MemoryJournal::open(&state)
                    .and_then(|journal| journal.forget(SCOPE, NOTE, || fs::remove_file(&file)))
                    .map(drop)
                    .map_err(io::Error::other)
            });

            fixture.store.reconcile().unwrap();

            assert_eq!(fixture.store.journal().len(SCOPE).unwrap(), 0);
        }

        /// A collection with sync state whose Forget of `name` stopped once
        /// its intent was committed.
        fn forget_cut_short(store: &MemoryStore, name: &str) {
            store.write(name, BODY, &session()).unwrap();
            store.journal().add_sync_member(COLLECTION, PEER).unwrap();
            fault::at(Fault::ForgetIntended, || Err(io::Error::other(CRASHED)));
            assert!(store.forget(name).is_err());
        }

        fn intents(store: &MemoryStore) -> usize {
            store.journal().forget_intents(store.scope()).unwrap().len()
        }

        #[test]
        fn a_forget_cut_short_waits_while_the_collection_folder_is_missing() {
            let global = global();
            let store = global.open();
            forget_cut_short(&store, NOTE);
            let dir = global.dir(&store);
            let parked = global.state.path().join(ELSEWHERE);
            fs::rename(&dir, &parked).unwrap();

            store.finish_forgets().unwrap();
            let waiting = intents(&store);
            fs::rename(&parked, &dir).unwrap();
            store.finish_forgets().unwrap();

            assert_eq!(waiting, 1);
            assert!(!dir.join(NOTE).exists());
            assert_eq!(intents(&store), 0);
        }

        #[derive(Debug, Clone, Copy)]
        enum Occupant {
            Folder,
            LinkedFolder,
        }

        #[test_case(Occupant::Folder ; "a_folder_at_the_name")]
        #[test_case(Occupant::LinkedFolder ; "a_link_on_the_way")]
        fn a_forget_cut_short_finishes_past_what_stands_at_the_note(occupant: Occupant) {
            let global = global();
            let store = global.open();
            let dir = global.dir(&store);
            let outside = global.state.path().join(ELSEWHERE);
            let name = match occupant {
                Occupant::Folder => NOTE,
                Occupant::LinkedFolder => LINKED_NOTE,
            };
            forget_cut_short(&store, name);
            match occupant {
                Occupant::Folder => {
                    fs::remove_file(dir.join(NOTE)).unwrap();
                    fs::create_dir(dir.join(NOTE)).unwrap();
                }
                Occupant::LinkedFolder => {
                    fs::rename(dir.join(LINKED), &outside).unwrap();
                    symlink(&outside, dir.join(LINKED)).unwrap();
                }
            }

            store.finish_forgets().unwrap();

            assert_eq!(intents(&store), 0);
            assert!(store.journal().live(store.scope(), name).unwrap().is_none());
            if let Occupant::LinkedFolder = occupant {
                assert_eq!(fs::read_to_string(outside.join(NOTE)).unwrap(), BODY);
            }
            store.write(OTHER, BODY, &session()).unwrap();
        }
    }
}
