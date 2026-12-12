//! The skills, system prompt profiles and commands the hub keeps to assign
//! the nodes it manages and itself, in `serve/library.json`. An entry's files
//! live in the owner-only directory `serve/library/<id>/<revision>/`, named by
//! the digest of its kind, name and files, so it never changes once written.
//! Each edit runs alone: it writes its directory first, the JSON names it
//! once saved, so the JSON never names a missing or half-written one, and
//! every revision the saved JSON no longer names goes after. Names are
//! unique per kind, so no holder ever gets two entries of one kind and name.
//!
//! The hub's own skills, profiles and commands, in the directories its
//! sessions read, join the library as they read now, by the id
//! `own:<kind>:<name>`. One that shares its kind and name with an entry the
//! hub keeps, or a skill and a command that share a name, is listed with
//! its problem and sent to no node.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use caudra_agent::library::LibraryRoots;
use caudra_link::LinkError;
use caudra_storage::id::LibraryEntryId;
use caudra_storage::private_file::{PrivateFile, PrivateFileError};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use super::hub_library::{SKILL_COMMAND_CLASH, SKILL_COMMAND_CLASH_KIND};
use super::hub_provider_accounts::StoreError;
use crate::manage::library::mirror::{Manifest, ManifestEntry, ManifestFile};
use crate::manage::library::store::{
    self, EntryFile, Kind, LibraryError, OwnId, Stamp, is_digest, private_dir, remove_quietly,
    revision_of,
};

/// 2 adds the ids of the entries every node the hub manages holds.
pub(crate) const LIBRARY_VERSION: u32 = 2;
/// The version before those, which loading upgrades: no entry goes to
/// every node.
const PRE_ALL_NODES_LIBRARY_VERSION: u32 = 1;
const LIBRARY_FILE: &str = "library.json";
const LIBRARY_FILE_NAME: &str = "serve/library.json";
const CONTENT_DIRECTORY: &str = "library";
const LIBRARY_LIMIT: usize = 2 * 1024 * 1024;
/// The most entries the hub keeps, and gives one node.
pub(crate) const MAX_ENTRIES: usize = 1024;
/// Why an own entry is not sent: it is or holds a symbolic link.
pub(crate) const SYMLINK_PROBLEM: &str = "symlink";
/// Past the limits of its kind.
pub(crate) const TOO_LARGE_PROBLEM: &str = "too_large";
/// It does not read, or would not load.
pub(crate) const INVALID_PROBLEM: &str = "invalid";
/// The hub keeps an entry of its kind and name, which nodes get instead.
pub(crate) const NAME_CLASH_PROBLEM: &str = "name_clash";
const SYMLINK: &str = "This entry is or holds a symbolic link, which the hub never sends";
const UNREADABLE: &str = "This entry does not read";
const NAME_CLASH: &str = "The hub library keeps another entry of this kind and name, which nodes get instead. Rename one of them to send this one";
const OWN_ENTRY_CHANGED: &str = "the hub's own entry changed since its manifest was sent";
/// How long after its last change an own entry is read again each time,
/// so a change in the same tick of the file system's clock never hides
/// behind its stamp.
const SETTLED_AFTER: Duration = Duration::from_secs(1);

/// One entry as the file keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LibraryEntry {
    pub id: String,
    pub kind: Kind,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The digest of its kind, name and files, which names the directory
    /// they live in.
    pub revision: String,
    /// Paths whose mode the revision directory cannot keep.
    #[cfg(not(unix))]
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub executables: BTreeSet<String>,
}

impl LibraryEntry {
    pub(crate) fn stored(
        id: String,
        kind: Kind,
        name: String,
        files: &[EntryFile],
    ) -> Result<Self, LibraryError> {
        Ok(Self {
            id,
            kind,
            description: store::describe(kind, &name, files)?,
            revision: revision_of(kind, &name, files),
            name,
            #[cfg(not(unix))]
            executables: files
                .iter()
                .filter(|file| file.executable)
                .map(|file| file.path.clone())
                .collect(),
        })
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Stored {
    version: u32,
    pub revision: u64,
    pub entries: Vec<LibraryEntry>,
    /// The ids of the entries, kept or the hub's own, that every node the
    /// hub manages holds, those that link later too.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub all_nodes: BTreeSet<String>,
    /// The generation of each of the hub's own entries that a holder or
    /// every node holds, by id: the file or directory it was given as. One
    /// read as another generation once the hub starts is another entry.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub own_generations: BTreeMap<String, String>,
}

/// Why the hub sends an entry to no node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Problem {
    pub kind: &'static str,
    pub message: String,
    /// The entry that holds its name, for a clash.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

impl Problem {
    fn new(kind: &'static str, message: String) -> Self {
        Self {
            kind,
            message,
            id: None,
        }
    }

    fn clash(kind: &'static str, message: &str, id: &str) -> Self {
        Self {
            kind,
            message: message.to_owned(),
            id: Some(id.to_owned()),
        }
    }
}

/// Where an entry lives: the hub's own directories, or the library's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Source {
    Own,
    Library,
}

/// One of the hub's own entries, as it reads now, without its files, which
/// [`HubLibrary::own_files`] reads.
#[derive(Debug, Clone)]
pub(crate) struct OwnEntry {
    pub entry: LibraryEntry,
    pub problem: Option<Problem>,
    /// Which file or directory it is, `None` when that did not read.
    pub generation: Option<String>,
}

/// One entry of the library, as [`Catalog`] lists it.
#[derive(Clone, Copy)]
pub(crate) struct Listing<'a> {
    pub entry: &'a LibraryEntry,
    pub source: Source,
    pub problem: Option<&'a Problem>,
}

/// The library as one read finds it: the entries the hub keeps, then its
/// own, each with why it is not sent, if it is not.
pub(crate) struct Catalog {
    pub stored: Stored,
    pub own: Vec<OwnEntry>,
    /// Every directory of the hub's own entries listed whole, so an own
    /// entry it does not list is gone.
    pub complete: bool,
}

impl Catalog {
    /// The library without the hub's own entries, which the hub never holds
    /// itself.
    pub(crate) fn stored_only(stored: Stored) -> Self {
        Self {
            stored,
            own: Vec::new(),
            complete: false,
        }
    }

    pub(crate) fn entries(&self) -> impl Iterator<Item = Listing<'_>> {
        let stored = self.stored.entries.iter().map(|entry| Listing {
            entry,
            source: Source::Library,
            problem: None,
        });
        let own = self.own.iter().map(|own| Listing {
            entry: &own.entry,
            source: Source::Own,
            problem: own.problem.as_ref(),
        });
        stored.chain(own)
    }

    pub(crate) fn entry(&self, id: &str) -> Option<Listing<'_>> {
        self.entries().find(|listing| listing.entry.id == id)
    }

    pub(crate) fn own_entry(&self, id: &str) -> Option<&OwnEntry> {
        self.own.iter().find(|own| own.entry.id == id)
    }

    /// Whether every node the hub manages holds entry `id`.
    pub(crate) fn all_nodes(&self, id: &str) -> bool {
        self.stored.all_nodes.contains(id)
    }
}

/// Why a name is taken, with the id of the entry that holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LibraryConflict {
    /// An entry of the same kind and name.
    Name(String),
    /// A skill of a command's name, or a command of a skill's.
    SkillCommandClash(String),
}

/// Why no entry other than `except` may take `name` for `kind` among
/// `named`, each entry's kind, name and id, `None` when one may.
pub(crate) fn conflict<'a>(
    named: impl Iterator<Item = (Kind, &'a str, &'a str)> + Clone,
    kind: Kind,
    name: &str,
    except: &str,
) -> Option<LibraryConflict> {
    let holder = |wanted: Kind| {
        named
            .clone()
            .find(|(held_kind, held_name, id)| {
                *held_kind == wanted && *held_name == name && *id != except
            })
            .map(|(_, _, id)| id.to_owned())
    };
    holder(kind).map(LibraryConflict::Name).or_else(|| {
        kind.clashing()
            .and_then(holder)
            .map(LibraryConflict::SkillCommandClash)
    })
}

/// Why no entry other than `except` may take `name` for `kind` among the
/// hub's own entries `own`.
pub(crate) fn own_conflict(
    own: &[OwnId],
    kind: Kind,
    name: &str,
    except: &str,
) -> Option<LibraryConflict> {
    let named: Vec<(Kind, &str, String)> = own
        .iter()
        .map(|own| (own.kind, own.name.as_str(), own.to_string()))
        .collect();
    let named = named
        .iter()
        .map(|(kind, name, id)| (*kind, *name, id.as_str()));
    conflict(named, kind, name, except)
}

/// Gives each of the hub's own entries `own` lists that reads well its
/// clash, if it has one: with an entry the hub keeps, which keeps its name,
/// or, a skill and a command, with each other.
fn resolve_clashes(stored: &Stored, own: &mut [OwnEntry]) {
    for own in own.iter_mut().filter(|own| own.problem.is_none()) {
        if let Some(taken) = stored.named(own.entry.kind, &own.entry.name, None) {
            own.problem = Some(Problem::clash(NAME_CLASH_PROBLEM, NAME_CLASH, &taken.id));
        }
    }
    let sendable: BTreeMap<(Kind, String), String> = own
        .iter()
        .filter(|own| own.problem.is_none())
        .map(|own| {
            (
                (own.entry.kind, own.entry.name.clone()),
                own.entry.id.clone(),
            )
        })
        .collect();
    for own in own.iter_mut().filter(|own| own.problem.is_none()) {
        let Some(clashing) = own.entry.kind.clashing() else {
            continue;
        };
        let taken = stored
            .named(clashing, &own.entry.name, None)
            .map(|taken| taken.id.clone())
            .or_else(|| sendable.get(&(clashing, own.entry.name.clone())).cloned());
        if let Some(taken) = taken {
            own.problem = Some(Problem::clash(
                SKILL_COMMAND_CLASH_KIND,
                SKILL_COMMAND_CLASH,
                &taken,
            ));
        }
    }
}

/// The hub's own entry `name` of `kind` in `dir`, as it reads now, `None`
/// once there is none, with the generation it was stamped at. A layout an
/// entry of its kind cannot take is its problem alone.
fn own_entry(kind: Kind, dir: &Path, name: String, generation: Option<String>) -> Option<OwnEntry> {
    let (files, problem, description) = match store::read(kind, dir, &name) {
        Ok(None) => return None,
        Err(error) => (
            Vec::new(),
            Some(Problem::new(
                INVALID_PROBLEM,
                format!("{UNREADABLE}: {error}"),
            )),
            None,
        ),
        Ok(Some(read)) if read.symlink => (
            read.files,
            Some(Problem::new(SYMLINK_PROBLEM, SYMLINK.to_owned())),
            None,
        ),
        Ok(Some(read)) if read.oversized => (
            read.files,
            Some(Problem::new(
                TOO_LARGE_PROBLEM,
                LibraryError::TooLarge(kind).to_string(),
            )),
            None,
        ),
        Ok(Some(read)) => {
            let layout: Vec<(&str, u64)> = read
                .files
                .iter()
                .map(|file| (file.path.as_str(), file.bytes.len() as u64))
                .collect();
            match store::checked_name(kind, &name)
                .and_then(|()| store::checked_layout(kind, &layout))
                .and_then(|()| store::describe(kind, &name, &read.files))
            {
                Ok(description) => (read.files, None, description),
                Err(error) => (
                    read.files,
                    Some(Problem::new(INVALID_PROBLEM, error.to_string())),
                    None,
                ),
            }
        }
    };
    Some(OwnEntry {
        entry: LibraryEntry {
            id: OwnId {
                kind,
                name: name.clone(),
            }
            .to_string(),
            kind,
            description,
            revision: revision_of(kind, &name, &files),
            name,
            #[cfg(not(unix))]
            executables: BTreeSet::new(),
        },
        problem,
        generation,
    })
}

impl Stored {
    pub(crate) fn entry(&self, id: &str) -> Option<&LibraryEntry> {
        self.entries.iter().find(|entry| entry.id == id)
    }

    /// The entry of `kind` named `name`, other than `except`.
    pub(crate) fn named(
        &self,
        kind: Kind,
        name: &str,
        except: Option<&str>,
    ) -> Option<&LibraryEntry> {
        self.entries.iter().find(|entry| {
            entry.kind == kind && entry.name == name && Some(entry.id.as_str()) != except
        })
    }

    /// Why entry `except` may not take `name` for `kind` among the entries
    /// the hub keeps.
    pub(crate) fn conflict(&self, kind: Kind, name: &str, except: &str) -> Option<LibraryConflict> {
        let named = self
            .entries
            .iter()
            .map(|entry| (entry.kind, entry.name.as_str(), entry.id.as_str()));
        conflict(named, kind, name, except)
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum LibraryStoreError {
    #[error(transparent)]
    File(#[from] PrivateFileError),
    #[error(transparent)]
    Holders(#[from] StoreError),
    #[error("{LIBRARY_FILE_NAME} is not a hub library file this server reads")]
    Corrupt,
    #[error("{LIBRARY_FILE_NAME} is version {0}, which this server does not read")]
    Version(u32),
    #[error("the files of the hub library's entry {0} could not be read or written: {1}")]
    Content(String, io::Error),
    #[error("the hub's own {0} did not list: {1}")]
    OwnUnlisted(&'static str, io::Error),
}

/// One of the hub's own entries as last read, while it stays stamped alike.
struct Cached {
    stamp: Stamp,
    own: OwnEntry,
}

pub(crate) struct HubLibrary {
    file: PrivateFile,
    content: PathBuf,
    /// Where the hub's own entries live, the directories its sessions read.
    own_roots: LibraryRoots,
    /// Held while an own entry moves, or its assignments go, so no read
    /// drops the assignments of an id a rename is moving.
    own_edits: Mutex<()>,
    /// Held by each change through the library's routes from its checks to
    /// its last save, so none lands between another's checks and saves.
    mutations: Mutex<()>,
    writing: Mutex<()>,
    /// Held by each edit from writing its files to deleting the revisions
    /// it left, so none deletes a revision another is about to name.
    editing: Mutex<()>,
    /// The files of each entry at each revision, which never change, as a
    /// manifest lists them.
    listed: Mutex<HashMap<(String, String), Vec<ManifestFile>>>,
    /// Each of the hub's own entries as last read, by its path.
    own_read: Mutex<HashMap<PathBuf, Cached>>,
    /// Moves with each change of the library or of who holds its entries.
    changed: watch::Sender<u64>,
    /// Moves with each change of the hub's own entries' files.
    own_changed: watch::Sender<u64>,
}

impl HubLibrary {
    /// The library of the serve directory `serve_directory`, with the hub's
    /// own entries under `own_roots`.
    pub(crate) fn open(serve_directory: &Path, own_roots: LibraryRoots) -> Result<Self, LinkError> {
        let library = Self {
            file: PrivateFile::new(serve_directory.join(LIBRARY_FILE), LIBRARY_LIMIT)?,
            content: serve_directory.join(CONTENT_DIRECTORY),
            own_roots,
            own_edits: Mutex::default(),
            mutations: Mutex::default(),
            writing: Mutex::default(),
            editing: Mutex::default(),
            listed: Mutex::default(),
            own_read: Mutex::default(),
            changed: watch::Sender::new(0),
            own_changed: watch::Sender::new(0),
        };
        library.sweep();
        Ok(library)
    }

    /// Held by a change through the library's routes, until dropped.
    pub(crate) fn mutating(&self) -> MutexGuard<'_, ()> {
        self.mutations
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn writing(&self) -> MutexGuard<'_, ()> {
        self.writing.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn read(&self) -> Result<Stored, LibraryStoreError> {
        decode(self.file.load()?.data.as_deref())
    }

    pub(crate) fn own_roots(&self) -> &LibraryRoots {
        &self.own_roots
    }

    /// Held while an own entry moves or its assignments go, until dropped.
    pub(crate) fn own_edits(&self) -> MutexGuard<'_, ()> {
        self.own_edits
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The directory of the hub's own entries of `kind` and the name of
    /// each that an id carries, refused unless the directory listed whole.
    fn own_names(&self, kind: Kind) -> io::Result<Option<(PathBuf, Vec<String>)>> {
        let Some(dir) = store::listed_own_dir(kind, &self.own_roots)? else {
            return Ok(None);
        };
        let mut names = store::names(kind, &dir)?;
        names.retain(|name| {
            let carried = store::is_entry_name(name);
            if !carried {
                tracing::debug!(
                    kind = kind.segment(),
                    name,
                    "left out an own library entry whose name is no single file name"
                );
            }
            carried
        });
        Ok(Some((dir, names)))
    }

    /// The ids of the hub's own entries, without reading them, refused
    /// unless each directory listed whole.
    pub(crate) fn own_ids(&self) -> Result<Vec<OwnId>, LibraryStoreError> {
        let mut ids = Vec::new();
        for kind in Kind::ALL {
            let listed = self
                .own_names(kind)
                .map_err(|error| LibraryStoreError::OwnUnlisted(kind.segment(), error))?;
            ids.extend(
                listed
                    .into_iter()
                    .flat_map(|(_, names)| names)
                    .map(|name| OwnId { kind, name }),
            );
        }
        Ok(ids)
    }

    /// The library as it reads now: the entries the hub keeps, then its
    /// own, each with its problem. An own entry is read again only once its
    /// stamp moved, and a directory that does not list whole leaves the
    /// catalog incomplete.
    pub(crate) fn catalog(&self) -> Result<Catalog, LibraryStoreError> {
        let stored = self.read()?;
        let mut own = Vec::new();
        let mut complete = true;
        let mut seen = BTreeSet::new();
        for kind in Kind::ALL {
            let (dir, names) = match self.own_names(kind) {
                Ok(Some(listed)) => listed,
                Ok(None) => continue,
                Err(error) => {
                    tracing::warn!(%error, kind = kind.segment(), "the hub's own library entries of a kind did not list");
                    complete = false;
                    continue;
                }
            };
            for name in names {
                let path = store::entry_path(kind, &dir, &name);
                if let Some(read) = self.own_read_now(kind, &dir, name) {
                    seen.insert(path);
                    own.push(read);
                }
            }
        }
        self.own_cache().retain(|path, _| seen.contains(path));
        resolve_clashes(&stored, &mut own);
        Ok(Catalog {
            stored,
            own,
            complete,
        })
    }

    fn own_cache(&self) -> MutexGuard<'_, HashMap<PathBuf, Cached>> {
        self.own_read.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The hub's own entry `name` of `kind` in `dir`, as last read while its
    /// stamp has not moved, else read now. A stamp that does not read
    /// leaves it unkept.
    fn own_read_now(&self, kind: Kind, dir: &Path, name: String) -> Option<OwnEntry> {
        let path = store::entry_path(kind, dir, &name);
        let settled = SystemTime::now()
            .checked_sub(SETTLED_AFTER)
            .unwrap_or(UNIX_EPOCH);
        let stamped = match store::stamp(kind, dir, &name) {
            Ok(None) => return None,
            Ok(Some(stamped)) => Some(stamped),
            Err(error) => {
                tracing::debug!(%error, path = %path.display(), "an own library entry's metadata did not read");
                None
            }
        };
        if let Some((_, stamp)) = &stamped
            && let Some(cached) = self.own_cache().get(&path)
            && cached.stamp == *stamp
        {
            return Some(cached.own.clone());
        }
        let generation = stamped.as_ref().map(|(generation, _)| generation.clone());
        let own = own_entry(kind, dir, name, generation);
        let mut cache = self.own_cache();
        match (stamped, &own) {
            (Some((_, stamp)), Some(own)) if stamp.settled_before(settled) => {
                let own = own.clone();
                cache.insert(path, Cached { stamp, own });
            }
            _ => {
                cache.remove(&path);
            }
        }
        own
    }

    /// Writes `files`, when given, as entry `id`'s at their revision, saves
    /// what `change` makes of the file, then deletes every revision of `id`
    /// the file no longer names, and the entry's directory once it names
    /// none. No other edit runs meanwhile. Answers the revision saved.
    pub(crate) fn edit<E: From<LibraryStoreError>>(
        &self,
        id: &str,
        files: Option<(&str, &[EntryFile])>,
        change: impl FnMut(&mut Stored) -> Result<(), E>,
    ) -> Result<u64, E> {
        let _editing = self.editing.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((revision, files)) = files {
            self.put_files(id, revision, files)?;
        }
        let saved = self.save(change);
        match self.read() {
            Ok(stored) => {
                let named = stored.entry(id).map(|entry| entry.revision.as_str());
                self.drop_files(id, named);
            }
            Err(error) => {
                tracing::warn!(%error, %id, "left the files of a hub library entry: its list did not load");
            }
        }
        saved
    }

    /// Saves what `change` makes of the file, answering the revision saved.
    pub(crate) fn save<E: From<LibraryStoreError>>(
        &self,
        mut change: impl FnMut(&mut Stored) -> Result<(), E>,
    ) -> Result<u64, E> {
        let _writing = self.writing();
        loop {
            let snapshot = self.file.load().map_err(LibraryStoreError::from)?;
            let mut stored = decode(snapshot.data.as_deref())?;
            change(&mut stored)?;
            stored.revision += 1;
            let bytes = serde_json::to_vec(&stored).map_err(|_| LibraryStoreError::Corrupt)?;
            match self.file.compare_exchange(&snapshot.revision, Some(&bytes)) {
                Ok(_) => return Ok(stored.revision),
                Err(PrivateFileError::Conflict) => {}
                Err(error) => return Err(LibraryStoreError::from(error).into()),
            }
        }
    }

    /// Writes `files` as entry `id`'s at `revision`, unless they are there.
    fn put_files(
        &self,
        id: &str,
        revision: &str,
        files: &[EntryFile],
    ) -> Result<(), LibraryStoreError> {
        let content = |error| LibraryStoreError::Content(id.to_owned(), error);
        let entry_dir = self.entry_dir(id)?;
        let target = entry_dir.join(revision);
        if target.is_dir() {
            return Ok(());
        }
        private_dir(&entry_dir).map_err(content)?;
        let staging = store::staging_path(&target).map_err(content)?;
        let placed =
            store::write_tree(&staging, files, None).and_then(|()| fs::rename(&staging, &target));
        if let Err(error) = placed {
            remove_quietly(&staging);
            if !target.is_dir() {
                return Err(content(error));
            }
        }
        Ok(())
    }

    /// The files of `entry`, read from its directory.
    pub(crate) fn files(&self, entry: &LibraryEntry) -> Result<Vec<EntryFile>, LibraryStoreError> {
        let content = |error| LibraryStoreError::Content(entry.id.clone(), error);
        if !is_digest(&entry.revision) {
            return Err(LibraryStoreError::Corrupt);
        }
        let read = store::read(Kind::Skill, &self.entry_dir(&entry.id)?, &entry.revision)
            .map_err(content)?
            .filter(|read| !read.symlink && !read.oversized)
            .ok_or_else(|| content(ErrorKind::NotFound.into()))?;
        #[cfg(not(unix))]
        let mut read = read;
        #[cfg(not(unix))]
        for file in &mut read.files {
            file.executable = entry.executables.contains(&file.path);
        }
        Ok(read.files)
    }

    /// Deletes every revision of entry `id` but `kept`, and the whole entry
    /// without one.
    fn drop_files(&self, id: &str, kept: Option<&str>) {
        let Ok(entry_dir) = self.entry_dir(id) else {
            return;
        };
        let Some(kept) = kept else {
            remove_quietly(&entry_dir);
            return;
        };
        let Ok(revisions) = fs::read_dir(&entry_dir) else {
            return;
        };
        for revision in revisions.flatten() {
            if revision.file_name().to_str() != Some(kept) {
                remove_quietly(&revision.path());
            }
        }
    }

    /// Deletes each directory no entry names, which a save that never
    /// finished left. Only this server writes the library, and it sweeps
    /// before it saves anything.
    fn sweep(&self) {
        let stored = match self.read() {
            Ok(stored) => stored,
            Err(error) => {
                tracing::warn!(%error, "left the hub library's files alone: its list did not load");
                return;
            }
        };
        let named: BTreeSet<(&str, &str)> = stored
            .entries
            .iter()
            .map(|entry| (entry.id.as_str(), entry.revision.as_str()))
            .collect();
        let Ok(entries) = fs::read_dir(&self.content) else {
            return;
        };
        for entry_dir in entries.flatten() {
            let id = entry_dir.file_name().to_string_lossy().into_owned();
            let Ok(revisions) = fs::read_dir(entry_dir.path()) else {
                continue;
            };
            for revision in revisions.flatten() {
                let revision_name = revision.file_name().to_string_lossy().into_owned();
                if !named.contains(&(id.as_str(), revision_name.as_str())) {
                    tracing::info!(%id, revision = %revision_name, "deleted files no hub library entry names");
                    remove_quietly(&revision.path());
                }
            }
            if !named.iter().any(|(named_id, _)| *named_id == id) {
                remove_quietly(&entry_dir.path());
            }
        }
    }

    /// Tells each subscriber the library or who holds its entries changed.
    pub(crate) fn announce(&self) {
        self.changed.send_modify(|generation| *generation += 1);
    }

    /// Tells each subscriber the files of the hub's own entries changed,
    /// and so the library.
    pub(crate) fn own_files_changed(&self) {
        self.own_changed.send_modify(|generation| *generation += 1);
        self.announce();
    }

    /// Moves with each change of the files of the hub's own entries.
    pub(crate) fn own_changes(&self) -> watch::Receiver<u64> {
        self.own_changed.subscribe()
    }

    /// The generation of the hub's own entry `own` now, `None` while there
    /// is none.
    pub(crate) fn own_generation(&self, own: &OwnId) -> Result<Option<String>, LibraryStoreError> {
        let unlisted = |error| LibraryStoreError::OwnUnlisted(own.kind.segment(), error);
        let Some(dir) = store::listed_own_dir(own.kind, &self.own_roots).map_err(unlisted)? else {
            return Ok(None);
        };
        match fs::symlink_metadata(store::entry_path(own.kind, &dir, &own.name)) {
            Ok(metadata) => Ok(Some(store::generation(&metadata))),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(unlisted(error)),
        }
    }

    /// Moves with each change of the library or of who holds its entries,
    /// carrying nothing a subscriber reads: it reads what it needs again
    /// for each holder it serves.
    pub(crate) fn changes(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    /// The manifest of the entries of `catalog` that `ids` names, in order,
    /// for the hub `hub`: those it sends, at most [`MAX_ENTRIES`]. Each
    /// entry's files are listed once per revision.
    pub(crate) fn manifest(
        &self,
        hub: &str,
        catalog: &Catalog,
        ids: &[String],
    ) -> Result<Manifest, LibraryStoreError> {
        let by_id: HashMap<&str, Listing<'_>> = catalog
            .entries()
            .map(|listing| (listing.entry.id.as_str(), listing))
            .collect();
        let mut entries = Vec::new();
        for listing in ids.iter().filter_map(|id| by_id.get(id.as_str())) {
            if listing.problem.is_some() {
                continue;
            }
            let entry = listing.entry;
            let files = match OwnId::parse(&entry.id) {
                Some(own) => {
                    let read = || {
                        self.own_files(&own, &entry.revision)
                            .map_err(|error| LibraryStoreError::Content(entry.id.clone(), error))
                    };
                    match self.listed_files(entry, read) {
                        Ok(files) => files,
                        Err(error) => {
                            tracing::debug!(%error, entry = %entry.id, "left out of a manifest an own entry that changed since the library read it");
                            continue;
                        }
                    }
                }
                None => self.listed_files(entry, || self.files(entry))?,
            };
            entries.push(ManifestEntry {
                id: entry.id.clone(),
                kind: entry.kind,
                name: entry.name.clone(),
                revision: entry.revision.clone(),
                files,
            });
        }
        if entries.len() > MAX_ENTRIES {
            tracing::warn!(%hub, given = entries.len(), sent = MAX_ENTRIES, "sent a node only the first library entries it holds: it takes no more");
            entries.truncate(MAX_ENTRIES);
        }
        self.listed().retain(|(id, revision), _| {
            by_id
                .get(id.as_str())
                .is_some_and(|listing| listing.entry.revision == *revision)
        });
        Ok(Manifest::new(hub.to_owned(), entries))
    }

    fn listed(&self) -> MutexGuard<'_, HashMap<(String, String), Vec<ManifestFile>>> {
        self.listed.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The files of `entry` as a manifest lists them, which `read` reads
    /// once per revision.
    fn listed_files(
        &self,
        entry: &LibraryEntry,
        read: impl FnOnce() -> Result<Vec<EntryFile>, LibraryStoreError>,
    ) -> Result<Vec<ManifestFile>, LibraryStoreError> {
        let key = (entry.id.clone(), entry.revision.clone());
        if let Some(files) = self.listed().get(&key) {
            return Ok(files.clone());
        }
        let files: Vec<ManifestFile> = read()?.iter().map(ManifestFile::of).collect();
        self.listed().insert(key, files.clone());
        Ok(files)
    }

    /// The files of the hub's own entry `own` while it reads at
    /// `revision`. Once it reads otherwise, or not at all, every subscriber
    /// hears the library changed, so each node gets what it holds now.
    pub(crate) fn own_files(&self, own: &OwnId, revision: &str) -> io::Result<Vec<EntryFile>> {
        let read = store::own_dir(own.kind, &self.own_roots)
            .map(|dir| store::read(own.kind, &dir, &own.name))
            .transpose()?
            .flatten()
            .filter(|read| !read.symlink && !read.oversized && read.revision() == revision);
        match read {
            Some(read) => Ok(read.files),
            None => {
                tracing::info!(entry = %own, "an own library entry changed since its manifest went out");
                self.announce();
                Err(io::Error::new(ErrorKind::NotFound, OWN_ENTRY_CHANGED))
            }
        }
    }

    /// The files of `entry` at the entry's revision, which a revision the
    /// library no longer keeps has none of, nor one of the hub's own entries
    /// that no longer reads at it.
    pub(crate) fn entry_files(&self, entry: &ManifestEntry) -> io::Result<Vec<EntryFile>> {
        if let Some(own) = OwnId::parse(&entry.id) {
            return self.own_files(&own, &entry.revision);
        }
        let listed = LibraryEntry {
            id: entry.id.clone(),
            kind: entry.kind,
            name: entry.name.clone(),
            description: None,
            revision: entry.revision.clone(),
            #[cfg(not(unix))]
            executables: entry
                .files
                .iter()
                .filter(|file| file.executable)
                .map(|file| file.path.clone())
                .collect(),
        };
        self.files(&listed).map_err(io::Error::other)
    }

    /// The directory of entry `id`, for an id the hub minted only.
    fn entry_dir(&self, id: &str) -> Result<PathBuf, LibraryStoreError> {
        let id: LibraryEntryId = id.parse().map_err(|_| LibraryStoreError::Corrupt)?;
        Ok(self.content.join(id.to_string()))
    }
}

fn decode(data: Option<&[u8]>) -> Result<Stored, LibraryStoreError> {
    let Some(data) = data else {
        return Ok(Stored {
            version: LIBRARY_VERSION,
            ..Stored::default()
        });
    };
    let mut stored: Stored =
        serde_json::from_slice(data).map_err(|_| LibraryStoreError::Corrupt)?;
    match stored.version {
        LIBRARY_VERSION => {}
        PRE_ALL_NODES_LIBRARY_VERSION => stored.version = LIBRARY_VERSION,
        version => return Err(LibraryStoreError::Version(version)),
    }
    Ok(stored)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::Barrier;
    use std::thread;

    use caudra_agent::library::LibraryRoots;
    use caudra_agent::tools::native::skill::SKILL_FILE;
    use caudra_storage::id::LibraryEntryId;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        CONTENT_DIRECTORY, HubLibrary, INVALID_PROBLEM, LIBRARY_VERSION, LibraryEntry,
        LibraryStoreError, NAME_CLASH_PROBLEM, OwnEntry, PRE_ALL_NODES_LIBRARY_VERSION, Problem,
        Stored, decode, resolve_clashes,
    };
    use crate::link::hub_library::SKILL_COMMAND_CLASH_KIND;
    use crate::manage::library::store::{EntryFile, Kind, OwnId, checked_files, revision_of};
    use crate::test_server::private_dir;

    const SKILL_TEXT: &str = "---\ndescription: Review\n---\nRead the diff.\n";
    const SCRIPT_PATH: &str = "scripts/review.sh";
    const SCRIPT: &[u8] = b"#!/bin/sh\ngit diff\n";
    const NAME: &str = "review";
    const OLD_REVISION: u64 = 3;
    const KEPT_ID: &str = "kept";
    const OWN_SKILL_ID: &str = "own:skill:review";
    const OWN_COMMAND_ID: &str = "own:command:review";
    const EDITORS: usize = 2;

    /// Why a test edit changed nothing.
    #[derive(Debug)]
    enum Refused {
        Stale,
        Store(LibraryStoreError),
    }

    impl From<LibraryStoreError> for Refused {
        fn from(error: LibraryStoreError) -> Self {
            Self::Store(error)
        }
    }

    fn library(directory: &TempDir) -> HubLibrary {
        HubLibrary::open(
            &directory.path().canonicalize().unwrap(),
            LibraryRoots::default(),
        )
        .unwrap()
    }

    fn files_saying(text: &str) -> Vec<EntryFile> {
        vec![EntryFile {
            path: SKILL_FILE.to_owned(),
            executable: false,
            bytes: text.as_bytes().to_vec(),
        }]
    }

    fn files() -> Vec<EntryFile> {
        files_saying(SKILL_TEXT)
    }

    fn entry(id: &str, files: &[EntryFile]) -> LibraryEntry {
        LibraryEntry::stored(id.to_owned(), Kind::Skill, NAME.to_owned(), files).unwrap()
    }

    /// Adds `entry` with `files` to `library`.
    fn add(library: &HubLibrary, entry: &LibraryEntry, files: &[EntryFile]) {
        library
            .edit::<LibraryStoreError>(&entry.id, Some((&entry.revision, files)), |stored| {
                stored.entries.push(entry.clone());
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn another_version_is_refused() {
        let data = format!(
            "{{\"version\":{},\"revision\":0,\"entries\":[]}}",
            LIBRARY_VERSION + 1
        );

        assert!(matches!(
            decode(Some(data.as_bytes())),
            Err(LibraryStoreError::Version(version)) if version == LIBRARY_VERSION + 1
        ));
    }

    #[test]
    fn a_file_from_before_all_nodes_gives_no_entry_to_every_node() {
        let data = format!(
            "{{\"version\":{PRE_ALL_NODES_LIBRARY_VERSION},\"revision\":{OLD_REVISION},\"entries\":[]}}"
        );

        let stored = decode(Some(data.as_bytes())).unwrap();

        assert_eq!(stored.version, LIBRARY_VERSION);
        assert_eq!(stored.revision, OLD_REVISION);
        assert!(stored.all_nodes.is_empty());
    }

    fn kept(kind: Kind, name: &str) -> LibraryEntry {
        LibraryEntry {
            id: KEPT_ID.to_owned(),
            kind,
            name: name.to_owned(),
            description: None,
            revision: revision_of(kind, name, &[]),
            #[cfg(not(unix))]
            executables: Default::default(),
        }
    }

    fn own(kind: Kind, name: &str, broken: bool) -> OwnEntry {
        OwnEntry {
            entry: LibraryEntry {
                id: OwnId {
                    kind,
                    name: name.to_owned(),
                }
                .to_string(),
                ..kept(kind, name)
            },
            problem: broken.then(|| Problem::new(INVALID_PROBLEM, String::new())),
            generation: None,
        }
    }

    #[test_case(&[(Kind::Skill, NAME)], &[(Kind::Skill, NAME, false)], &[Some((NAME_CLASH_PROBLEM, KEPT_ID))] ; "a_kept_entry_of_its_kind_and_name")]
    #[test_case(&[(Kind::Command, NAME)], &[(Kind::Skill, NAME, false)], &[Some((SKILL_COMMAND_CLASH_KIND, KEPT_ID))] ; "a_kept_command_of_its_name")]
    #[test_case(&[(Kind::Profile, NAME)], &[(Kind::Skill, NAME, false)], &[None] ; "a_kept_profile_of_its_name")]
    #[test_case(&[], &[(Kind::Skill, NAME, false), (Kind::Command, NAME, false)], &[Some((SKILL_COMMAND_CLASH_KIND, OWN_COMMAND_ID)), Some((SKILL_COMMAND_CLASH_KIND, OWN_SKILL_ID))] ; "an_own_skill_and_command")]
    #[test_case(&[], &[(Kind::Skill, NAME, true), (Kind::Command, NAME, false)], &[Some((INVALID_PROBLEM, "")), None] ; "a_broken_skill_and_a_command")]
    fn an_own_entry_clashes_with_what_would_load_in_its_place(
        kept_entries: &[(Kind, &str)],
        own_entries: &[(Kind, &str, bool)],
        expected: &[Option<(&str, &str)>],
    ) {
        let stored = Stored {
            entries: kept_entries
                .iter()
                .map(|(kind, name)| kept(*kind, name))
                .collect(),
            ..Stored::default()
        };
        let mut owned: Vec<OwnEntry> = own_entries
            .iter()
            .map(|(kind, name, broken)| own(*kind, name, *broken))
            .collect();

        resolve_clashes(&stored, &mut owned);

        let problems: Vec<Option<(&str, &str)>> = owned
            .iter()
            .map(|own| {
                own.problem
                    .as_ref()
                    .map(|problem| (problem.kind, problem.id.as_deref().unwrap_or_default()))
            })
            .collect();
        assert_eq!(problems, expected);
    }

    #[test]
    fn a_stored_skill_keeps_its_executable_script_and_revision_when_sent() {
        let directory = private_dir();
        let id = LibraryEntryId::generate().to_string();
        let mut sent = files();
        sent.push(EntryFile {
            path: SCRIPT_PATH.to_owned(),
            executable: true,
            bytes: SCRIPT.to_vec(),
        });
        let revision = revision_of(Kind::Skill, NAME, &sent);
        let checked = checked_files(Kind::Skill, NAME, sent.clone()).unwrap();
        add(&library(&directory), &entry(&id, &checked), &checked);

        let reopened = library(&directory);
        let catalog = reopened.catalog().unwrap();
        let stored = catalog.stored.entry(&id).unwrap();
        assert_eq!(stored.revision, revision);
        assert_eq!(reopened.files(stored).unwrap(), sent);

        let manifest = reopened.manifest(NAME, &catalog, &[id]).unwrap();
        let listed = &manifest.entries[0];
        assert_eq!(listed.revision, revision);
        assert!(
            listed
                .files
                .iter()
                .any(|file| file.path == SCRIPT_PATH && file.executable)
        );
        let synced = reopened.entry_files(listed).unwrap();
        assert_eq!(revision_of(listed.kind, &listed.name, &synced), revision);
        assert_eq!(synced, sent);
    }

    #[test]
    fn files_no_entry_names_are_swept_when_the_library_opens() {
        let directory = private_dir();
        let kept = LibraryEntryId::generate().to_string();
        let orphan = LibraryEntryId::generate().to_string();
        let written = library(&directory);
        let revision = revision_of(Kind::Skill, NAME, &files());
        written.put_files(&orphan, &revision, &files()).unwrap();
        let entry = entry(&kept, &files());
        add(&written, &entry, &files());

        let reopened = library(&directory);

        assert_eq!(reopened.files(&entry).unwrap(), files());
        assert!(
            !directory
                .path()
                .join(CONTENT_DIRECTORY)
                .join(orphan)
                .exists()
        );
    }

    /// Two edits that read the same revision race to replace it: one wins,
    /// the other is refused as stale, and the winner's files stay readable.
    #[test]
    fn concurrent_replaces_keep_the_winners_files() {
        let directory = private_dir();
        let library = library(&directory);
        let id = LibraryEntryId::generate().to_string();
        let first = entry(&id, &files());
        add(&library, &first, &files());
        let texts: Vec<String> = (0..EDITORS)
            .map(|editor| format!("{SKILL_TEXT}{editor}\n"))
            .collect();
        let start = Barrier::new(EDITORS);

        let outcomes: Vec<(Vec<EntryFile>, Result<u64, Refused>)> = thread::scope(|scope| {
            let editors: Vec<_> = texts
                .iter()
                .map(|text| {
                    let (library, start, id, first) = (&library, &start, &id, &first);
                    scope.spawn(move || {
                        let files = files_saying(text);
                        let revision = revision_of(Kind::Skill, NAME, &files);
                        start.wait();
                        let saved = library.edit(id, Some((&revision, &files)), |stored| {
                            let held = stored
                                .entries
                                .iter_mut()
                                .find(|held| held.id == *id)
                                .ok_or(Refused::Stale)?;
                            if held.revision != first.revision {
                                return Err(Refused::Stale);
                            }
                            held.revision.clone_from(&revision);
                            Ok(())
                        });
                        (files, saved)
                    })
                })
                .collect();
            editors
                .into_iter()
                .map(|editor| editor.join().unwrap())
                .collect()
        });

        let winners: Vec<&Vec<EntryFile>> = outcomes
            .iter()
            .filter(|(_, saved)| saved.is_ok())
            .map(|(files, _)| files)
            .collect();
        assert_eq!(winners.len(), 1, "{outcomes:?}");
        for (_, saved) in &outcomes {
            if let Err(Refused::Store(error)) = saved {
                panic!("{error}");
            }
        }
        let stored = library.read().unwrap();
        let held = stored.entry(&id).unwrap();
        assert_eq!(library.files(held).unwrap(), *winners[0]);
        assert_eq!(
            fs::read_dir(
                directory
                    .path()
                    .canonicalize()
                    .unwrap()
                    .join(CONTENT_DIRECTORY)
                    .join(&id)
            )
            .unwrap()
            .count(),
            1
        );
    }

    #[test]
    fn an_id_the_hub_never_minted_names_no_directory() {
        let directory = private_dir();

        assert!(library(&directory).entry_dir("../escape").is_err());
    }
}
