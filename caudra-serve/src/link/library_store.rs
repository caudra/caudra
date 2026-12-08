//! The skills, system prompt profiles and commands the hub keeps to assign
//! the nodes it manages and itself, in `serve/library.json`. An entry's files
//! live in the owner-only directory `serve/library/<id>/<revision>/`, named by
//! the digest of its kind, name and files, so it never changes once written.
//! Each edit runs alone: it writes its directory first, the JSON names it
//! once saved, so the JSON never names a missing or half-written one, and
//! every revision the saved JSON no longer names goes after. Names are
//! unique per kind, so no holder ever gets two entries of one kind and name.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use caudra_link::LinkError;
use caudra_storage::id::LibraryEntryId;
use caudra_storage::private_file::{PrivateFile, PrivateFileError};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::manage::library::mirror::{Manifest, ManifestEntry, ManifestFile};
use crate::manage::library::store::{
    self, EntryFile, Kind, is_digest, private_dir, remove_quietly,
};

/// The first version of the file.
pub(crate) const LIBRARY_VERSION: u32 = 1;
const LIBRARY_FILE: &str = "library.json";
const LIBRARY_FILE_NAME: &str = "serve/library.json";
const CONTENT_DIRECTORY: &str = "library";
const LIBRARY_LIMIT: usize = 2 * 1024 * 1024;
/// The most entries the hub keeps.
pub(crate) const MAX_ENTRIES: usize = 1024;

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
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Stored {
    version: u32,
    pub revision: u64,
    pub entries: Vec<LibraryEntry>,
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
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum LibraryStoreError {
    #[error(transparent)]
    File(#[from] PrivateFileError),
    #[error("{LIBRARY_FILE_NAME} is not a hub library file this server reads")]
    Corrupt,
    #[error("{LIBRARY_FILE_NAME} is version {0}, which this server does not read")]
    Version(u32),
    #[error("the files of the hub library's entry {0} could not be read or written: {1}")]
    Content(String, io::Error),
}

pub(crate) struct HubLibrary {
    file: PrivateFile,
    content: PathBuf,
    writing: Mutex<()>,
    /// Held by each edit from writing its files to deleting the revisions
    /// it left, so none deletes a revision another is about to name.
    editing: Mutex<()>,
    /// The files of each entry at each revision, which never change, as a
    /// manifest lists them.
    listed: Mutex<HashMap<(String, String), Vec<ManifestFile>>>,
    /// Moves with each change of the library or of who holds its entries.
    changed: watch::Sender<u64>,
}

impl HubLibrary {
    pub(crate) fn open(serve_directory: &Path) -> Result<Self, LinkError> {
        let library = Self {
            file: PrivateFile::new(serve_directory.join(LIBRARY_FILE), LIBRARY_LIMIT)?,
            content: serve_directory.join(CONTENT_DIRECTORY),
            writing: Mutex::default(),
            editing: Mutex::default(),
            listed: Mutex::default(),
            changed: watch::Sender::new(0),
        };
        library.sweep();
        Ok(library)
    }

    fn writing(&self) -> MutexGuard<'_, ()> {
        self.writing.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn read(&self) -> Result<Stored, LibraryStoreError> {
        decode(self.file.load()?.data.as_deref())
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

    /// Moves with each change of the library or of who holds its entries,
    /// carrying nothing a subscriber reads: it reads what it needs again
    /// for each holder it serves.
    pub(crate) fn changes(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    /// The manifest of the entries `ids` names the library keeps, for the
    /// hub `hub`. Each entry's files are read once per revision.
    pub(crate) fn manifest(
        &self,
        hub: &str,
        ids: &[String],
    ) -> Result<Manifest, LibraryStoreError> {
        let stored = self.read()?;
        let entries = ids
            .iter()
            .filter_map(|id| stored.entry(id))
            .map(|entry| {
                Ok(ManifestEntry {
                    id: entry.id.clone(),
                    kind: entry.kind,
                    name: entry.name.clone(),
                    revision: entry.revision.clone(),
                    files: self.listed_files(entry)?,
                })
            })
            .collect::<Result<Vec<_>, LibraryStoreError>>()?;
        let named: BTreeSet<(&str, &str)> = stored
            .entries
            .iter()
            .map(|entry| (entry.id.as_str(), entry.revision.as_str()))
            .collect();
        self.listed()
            .retain(|(id, revision), _| named.contains(&(id.as_str(), revision.as_str())));
        Ok(Manifest::new(hub.to_owned(), entries))
    }

    fn listed(&self) -> MutexGuard<'_, HashMap<(String, String), Vec<ManifestFile>>> {
        self.listed.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The files of `entry` as a manifest lists them, read once per
    /// revision.
    fn listed_files(&self, entry: &LibraryEntry) -> Result<Vec<ManifestFile>, LibraryStoreError> {
        let key = (entry.id.clone(), entry.revision.clone());
        if let Some(files) = self.listed().get(&key) {
            return Ok(files.clone());
        }
        let files: Vec<ManifestFile> = self.files(entry)?.iter().map(ManifestFile::of).collect();
        self.listed().insert(key, files.clone());
        Ok(files)
    }

    /// The files of `entry` at the entry's revision, which a revision the
    /// library no longer keeps has none of.
    pub(crate) fn entry_files(&self, entry: &ManifestEntry) -> io::Result<Vec<EntryFile>> {
        let listed = LibraryEntry {
            id: entry.id.clone(),
            kind: entry.kind,
            name: entry.name.clone(),
            description: None,
            revision: entry.revision.clone(),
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
    let stored: Stored = serde_json::from_slice(data).map_err(|_| LibraryStoreError::Corrupt)?;
    if stored.version != LIBRARY_VERSION {
        return Err(LibraryStoreError::Version(stored.version));
    }
    Ok(stored)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::Barrier;
    use std::thread;

    use caudra_agent::tools::native::skill::SKILL_FILE;
    use caudra_storage::id::LibraryEntryId;
    use tempfile::TempDir;

    use super::{
        CONTENT_DIRECTORY, HubLibrary, LIBRARY_VERSION, LibraryEntry, LibraryStoreError, decode,
    };
    use crate::manage::library::store::{EntryFile, Kind, revision_of};
    use crate::test_server::private_dir;

    const SKILL_TEXT: &str = "---\ndescription: Review\n---\nRead the diff.\n";
    const NAME: &str = "review";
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
        HubLibrary::open(&directory.path().canonicalize().unwrap()).unwrap()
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
        LibraryEntry {
            id: id.to_owned(),
            kind: Kind::Skill,
            name: NAME.to_owned(),
            description: None,
            revision: revision_of(Kind::Skill, NAME, files),
        }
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
