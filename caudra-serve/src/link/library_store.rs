//! The skills, system prompt profiles and commands the hub keeps to assign
//! the nodes it manages and itself, in `serve/library.json`. An entry's files
//! live in the owner-only directory `serve/library/<id>/<revision>/`, named by
//! the digest of what it holds, so it never changes once written. Each save
//! writes its directory first and the JSON names it once saved, so the JSON
//! never names a missing or half-written one, and the revision it named
//! before goes after. Names are unique per kind, so no holder ever gets two
//! entries of one kind and name.

use std::collections::BTreeSet;
use std::fs::{self, DirBuilder};
use std::io::{self, ErrorKind};
#[cfg(unix)]
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use caudra_link::LinkError;
use caudra_storage::id::LibraryEntryId;
use caudra_storage::private_file::{PrivateFile, PrivateFileError};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::manage::library::mirror::{Manifest, ManifestEntry, ManifestFile};
use crate::manage::library::store::{self, EntryFile, Kind, remove_quietly};

/// The first version of the file.
pub(crate) const LIBRARY_VERSION: u32 = 1;
const LIBRARY_FILE: &str = "library.json";
const LIBRARY_FILE_NAME: &str = "serve/library.json";
const CONTENT_DIRECTORY: &str = "library";
const LIBRARY_LIMIT: usize = 2 * 1024 * 1024;
/// The most entries the hub keeps.
pub(crate) const MAX_ENTRIES: usize = 1024;
#[cfg(unix)]
const DIRECTORY_MODE: u32 = 0o700;
/// How many hex digits a revision has: a SHA-256.
const REVISION_DIGITS: usize = 64;

/// One entry as the file keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LibraryEntry {
    pub id: String,
    pub kind: Kind,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The digest of its files, which names the directory they live in.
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
    /// Moves with each change of the library or of who holds its entries.
    changed: watch::Sender<u64>,
}

impl HubLibrary {
    pub(crate) fn open(serve_directory: &Path) -> Result<Self, LinkError> {
        let library = Self {
            file: PrivateFile::new(serve_directory.join(LIBRARY_FILE), LIBRARY_LIMIT)?,
            content: serve_directory.join(CONTENT_DIRECTORY),
            writing: Mutex::default(),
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
    pub(crate) fn put_files(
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
            store::write_tree(&staging, files).and_then(|()| fs::rename(&staging, &target));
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
        if !is_revision(&entry.revision) {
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
    pub(crate) fn drop_files(&self, id: &str, kept: Option<&str>) {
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
    /// hub `hub`.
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
                    files: self.files(entry)?.iter().map(ManifestFile::of).collect(),
                })
            })
            .collect::<Result<Vec<_>, LibraryStoreError>>()?;
        Ok(Manifest::new(hub.to_owned(), entries))
    }

    /// The content of `file` of `entry` at the entry's revision, which a
    /// mirror asks for.
    pub(crate) fn file(&self, entry: &ManifestEntry, file: &ManifestFile) -> io::Result<Vec<u8>> {
        self.entry_files(entry)?
            .into_iter()
            .find(|held| held.path == file.path)
            .map(|held| held.bytes)
            .ok_or_else(|| ErrorKind::NotFound.into())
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

fn is_revision(revision: &str) -> bool {
    revision.len() == REVISION_DIGITS && revision.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Creates `dir` and its parents, each only its owner may enter.
fn private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(DIRECTORY_MODE);
    builder.create(dir)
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
    use caudra_agent::tools::native::skill::SKILL_FILE;
    use tempfile::TempDir;

    use super::*;
    use crate::manage::library::store::revision_of;

    const SKILL_TEXT: &str = "---\ndescription: Review\n---\nRead the diff.\n";
    const NAME: &str = "review";

    fn library(directory: &TempDir) -> HubLibrary {
        HubLibrary::open(&directory.path().canonicalize().unwrap()).unwrap()
    }

    fn files() -> Vec<EntryFile> {
        vec![EntryFile {
            path: SKILL_FILE.to_owned(),
            executable: false,
            bytes: SKILL_TEXT.as_bytes().to_vec(),
        }]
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
        let directory = TempDir::new().unwrap();
        let kept = LibraryEntryId::generate().to_string();
        let orphan = LibraryEntryId::generate().to_string();
        let written = library(&directory);
        let revision = revision_of(&files());
        written.put_files(&kept, &revision, &files()).unwrap();
        written.put_files(&orphan, &revision, &files()).unwrap();
        let entry = LibraryEntry {
            id: kept.clone(),
            kind: Kind::Skill,
            name: NAME.to_owned(),
            description: None,
            revision: revision.clone(),
        };
        written
            .save::<LibraryStoreError>(|stored| {
                stored.entries.push(entry.clone());
                Ok(())
            })
            .unwrap();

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

    #[test]
    fn an_id_the_hub_never_minted_names_no_directory() {
        let directory = TempDir::new().unwrap();

        assert!(library(&directory).entry_dir("../escape").is_err());
    }
}
