//! Brings a hub-managed root to exactly the entries a hub assigned. Every
//! process holds [`MirrorLock`] while it changes the root, or which hub
//! manages the node, so no two changes interleave. An apply first stages
//! every entry whose files differ beside the kind directories, each fetched,
//! checked against its digests and loaded as the session's loaders would.
//! Only once the whole set is staged, and the caller's precondition still
//! holds, does it rename each into place, delete each entry no longer
//! assigned, and write `manifest.json` last. A crash while it publishes
//! leaves each entry whole, old or new, under the manifest it replaced or
//! none: the next apply finishes it, and once management ends a settle
//! empties a root without a readable manifest of a hub that may keep it.
//! Nothing here follows a symbolic link, and a root or kind directory that
//! is one is refused.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::iter;
use std::path::{Path, PathBuf};

use caudra_agent::library::notify_library_changed;
use caudra_storage::hub_managed::{MANIFEST_FILE, lock_hub_managed};
use caudra_storage::id::LibraryEntryId;
use caudra_storage::{StorageError, atomic_write_permissions};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::store::{
    self, Entry, EntryFile, FILE_MODE, HIDDEN_PREFIX, Kind, LibraryError, file_digest, is_digest,
    private_dir, read_bounded, remove_no_follow, remove_quietly, revision_of,
};

/// The first version of `manifest.json`.
pub(crate) const HUB_MANAGED_MANIFEST_VERSION: u32 = 1;
/// The most bytes of `manifest.json` a read takes.
const MAX_MANIFEST_BYTES: u64 = 32 * 1024 * 1024;
const UNREADABLE_MANIFEST: &str = "the hub-managed manifest does not load";
const OTHER_VERSION: &str = "it is of a version this build does not read:";
const TOO_LARGE: &str = "it is too large";

/// Held while a process changes a hub-managed root, or which hub manages
/// the node, so no other process or thread changes either meanwhile.
pub(crate) struct MirrorLock {
    _held: File,
}

impl MirrorLock {
    /// Waits for every other holder of the lock of the hub-managed root
    /// `root`, then holds it until dropped.
    pub(crate) fn take(root: &Path) -> Result<Self, StorageError> {
        Ok(Self {
            _held: lock_hub_managed(root)?,
        })
    }
}

/// One file of an entry, by its path relative to the entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ManifestFile {
    pub path: String,
    pub size: u64,
    /// The SHA-256 of its content, in hex.
    pub digest: String,
    pub executable: bool,
}

impl ManifestFile {
    pub(crate) fn of(file: &EntryFile) -> Self {
        Self {
            path: file.path.clone(),
            size: file.bytes.len() as u64,
            digest: file_digest(&file.bytes),
            executable: file.executable,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ManifestEntry {
    /// The hub library's id of the entry.
    pub id: String,
    pub kind: Kind,
    /// The bare name it loads under, as `hub:<name>`.
    pub name: String,
    /// The digest of its kind, name and files, as [`revision_of`] makes it.
    pub revision: String,
    pub files: Vec<ManifestFile>,
}

/// What a hub assigned this root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Manifest {
    pub version: u32,
    /// The node id of the hub that manages the root.
    pub hub: String,
    pub entries: Vec<ManifestEntry>,
}

impl Manifest {
    pub(crate) fn new(hub: String, entries: Vec<ManifestEntry>) -> Self {
        Self {
            version: HUB_MANAGED_MANIFEST_VERSION,
            hub,
            entries,
        }
    }
}

/// What a version check reads of a manifest of any version.
#[derive(Deserialize)]
struct Versioned {
    version: u32,
}

/// What a hub-managed root says of who wrote it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ManifestState {
    /// The root holds no manifest.
    Absent,
    Current(Manifest),
    /// The manifest does not read, or a newer build wrote it, and why. An
    /// apply never writes over it, and a settle empties the root.
    Unreadable(String),
}

impl ManifestState {
    pub(crate) fn current(self) -> Option<Manifest> {
        match self {
            Self::Current(manifest) => Some(manifest),
            Self::Absent | Self::Unreadable(_) => None,
        }
    }
}

#[derive(Debug, Error)]
pub(crate) enum MirrorError {
    #[error("the hub-managed directory could not be changed: {0}")]
    Io(#[from] io::Error),
    #[error("the hub-managed directory could not be changed: {0}")]
    Storage(#[from] StorageError),
    #[error("the hub's entry {id} does not load: {source}")]
    Invalid { id: String, source: LibraryError },
    #[error("the hub's entry {id} names an id, revision or digest that is none")]
    Malformed { id: String },
    #[error("the hub's entry {id} sent {path} with content that does not match its digest")]
    Digest { id: String, path: String },
    #[error("the hub's entry {id} sent files that do not make its revision")]
    Revision { id: String },
    #[error("the hub assigned two {kind} entries named {name}")]
    Duplicate { kind: &'static str, name: String },
    #[error("{} is a symbolic link or no directory, which is never followed", .0.display())]
    Linked(PathBuf),
    #[error("{UNREADABLE_MANIFEST}: {0}. It stays until no hub manages this node")]
    Unreadable(String),
    #[error("{0}")]
    Precondition(String),
}

/// What the manifest of the root at `root` says.
pub(crate) fn read_manifest(root: &Path) -> ManifestState {
    let path = root.join(MANIFEST_FILE);
    let bytes = match read_bounded(&path, MAX_MANIFEST_BYTES) {
        Ok((bytes, _)) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return ManifestState::Absent,
        Err(error) => return unreadable(&path, error.to_string()),
    };
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return unreadable(&path, TOO_LARGE.to_owned());
    }
    let parsed = serde_json::from_slice::<Versioned>(&bytes)
        .map_err(|error| error.to_string())
        .and_then(|versioned| match versioned.version {
            HUB_MANAGED_MANIFEST_VERSION => {
                serde_json::from_slice::<Manifest>(&bytes).map_err(|error| error.to_string())
            }
            version => Err(format!("{OTHER_VERSION} {version}")),
        });
    match parsed {
        Ok(manifest) => ManifestState::Current(manifest),
        Err(reason) => unreadable(&path, reason),
    }
}

fn unreadable(path: &Path, reason: String) -> ManifestState {
    tracing::warn!(path = %path.display(), %reason, "{UNREADABLE_MANIFEST}");
    ManifestState::Unreadable(reason)
}

/// Brings `root` to exactly `desired`, asking `fetch` for each file it holds
/// no copy of, and tells every listener once anything changed. `still` is
/// asked, once everything is staged, whether the change may land. Running
/// it again with the same `desired` changes nothing.
pub(crate) fn apply(
    _lock: &MirrorLock,
    root: &Path,
    desired: &Manifest,
    mut fetch: impl FnMut(&ManifestEntry, &ManifestFile) -> io::Result<Vec<u8>>,
    still: impl FnOnce() -> Result<(), String>,
) -> Result<(), MirrorError> {
    let named = checked(desired)?;
    unlinked(root)?;
    let recorded = match read_manifest(root) {
        ManifestState::Unreadable(reason) => {
            tracing::error!(root = %root.display(), %reason, "left the hub-managed library as it is: its manifest does not load");
            return Err(MirrorError::Unreadable(reason));
        }
        recorded => recorded,
    };
    store::clear_staged(root)?;
    let mut staged = Staged::default();
    for entry in &desired.entries {
        let dir = root.join(entry.kind.hub_dir());
        let current = usable(store::read(entry.kind, &dir, &entry.name)?);
        if current
            .as_ref()
            .is_some_and(|current| holds(current, entry))
        {
            continue;
        }
        let files = assembled(entry, current.as_ref(), &mut fetch)?;
        private_dir(root)?;
        let staging = store::staging_path(&dir)?;
        staged.entries.push((entry, staging.clone()));
        store::write_tree(&staging, &files, None)?;
    }
    let undesired = undesired(root, &named)?;
    let unchanged = staged.entries.is_empty()
        && undesired.is_empty()
        && match &recorded {
            ManifestState::Current(manifest) => manifest == desired,
            ManifestState::Absent | ManifestState::Unreadable(_) => desired.entries.is_empty(),
        };
    if unchanged {
        return Ok(());
    }
    still().map_err(MirrorError::Precondition)?;
    private_dir(root)?;
    for (entry, staging) in &staged.entries {
        publish(root, entry, staging)?;
    }
    for path in &undesired {
        remove_no_follow(path)?;
    }
    let manifest = serde_json::to_vec_pretty(desired).map_err(io::Error::from)?;
    atomic_write_permissions(&root.join(MANIFEST_FILE), &manifest, FILE_MODE)?;
    tracing::info!(
        hub = %desired.hub,
        entries = desired.entries.len(),
        written = staged.entries.len(),
        removed = undesired.len(),
        root = %root.display(),
        "brought the hub-managed library to what the hub assigned"
    );
    notify_library_changed();
    Ok(())
}

/// The files of `desired` that `root` holds no copy of, which [`apply`]
/// would fetch, each by its entry's id.
pub(crate) fn wanted(
    root: &Path,
    desired: &Manifest,
) -> Result<Vec<(String, ManifestFile)>, MirrorError> {
    checked(desired)?;
    unlinked(root)?;
    let mut wanted = Vec::new();
    for entry in &desired.entries {
        let dir = root.join(entry.kind.hub_dir());
        let current = usable(store::read(entry.kind, &dir, &entry.name)?);
        let held = held_files(current.as_ref());
        wanted.extend(
            entry
                .files
                .iter()
                .filter(|file| held_copy(&held, file).is_none())
                .map(|file| (entry.id.clone(), file.clone())),
        );
    }
    Ok(wanted)
}

/// Empties `root`, which stays so every watch on it holds, its manifest
/// first, and tells every listener when it held anything. A root that is a
/// symbolic link is refused.
pub(crate) fn wipe(_lock: &MirrorLock, root: &Path) -> Result<(), MirrorError> {
    match fs::symlink_metadata(root) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => {
            tracing::error!(root = %root.display(), "left the hub-managed library as it is: it is a symbolic link or no directory");
            return Err(MirrorError::Linked(root.to_path_buf()));
        }
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    }
    let mut children = fs::read_dir(root)?
        .map(|child| child.map(|child| child.path()))
        .collect::<io::Result<Vec<_>>>()?;
    if children.is_empty() {
        return Ok(());
    }
    let manifest = root.join(MANIFEST_FILE);
    children.sort_by_key(|child| *child != manifest);
    for child in &children {
        remove_no_follow(child)?;
    }
    tracing::info!(root = %root.display(), removed = children.len(), "emptied the hub-managed library");
    notify_library_changed();
    Ok(())
}

/// What an apply staged, each beside the kind directory of its entry, all
/// deleted once it is dropped, whatever landed.
#[derive(Default)]
struct Staged<'a> {
    entries: Vec<(&'a ManifestEntry, PathBuf)>,
}

impl Drop for Staged<'_> {
    fn drop(&mut self) {
        for (_, staging) in &self.entries {
            remove_quietly(staging);
        }
    }
}

/// The names `desired` assigns, each of its kind, refused when two share
/// one, a name would land outside its directory, an id, revision or digest
/// is none, or an entry's files do not fit its kind.
fn checked(desired: &Manifest) -> Result<BTreeSet<(Kind, &str)>, MirrorError> {
    let mut named = BTreeSet::new();
    for entry in &desired.entries {
        if !named.insert((entry.kind, entry.name.as_str())) {
            return Err(MirrorError::Duplicate {
                kind: entry.kind.manifest_kind(),
                name: entry.name.clone(),
            });
        }
        store::checked_name(entry.kind, &entry.name).map_err(invalid(entry))?;
        let well_formed = entry.id.parse::<LibraryEntryId>().is_ok()
            && is_digest(&entry.revision)
            && entry.files.iter().all(|file| is_digest(&file.digest));
        if !well_formed {
            return Err(MirrorError::Malformed {
                id: entry.id.clone(),
            });
        }
        let layout: Vec<(&str, u64)> = entry
            .files
            .iter()
            .map(|file| (file.path.as_str(), file.size))
            .collect();
        store::checked_layout(entry.kind, &layout).map_err(invalid(entry))?;
    }
    Ok(named)
}

/// Refuses `root`, or a kind directory in it, that is a symbolic link or no
/// directory. A missing one passes.
fn unlinked(root: &Path) -> Result<(), MirrorError> {
    let kinds = Kind::ALL.map(|kind| root.join(kind.hub_dir()));
    for dir in iter::once(root.to_path_buf()).chain(kinds) {
        match fs::symlink_metadata(&dir) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => {
                tracing::error!(dir = %dir.display(), "left the hub-managed library as it is: a directory of it is a symbolic link or no directory");
                return Err(MirrorError::Linked(dir));
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

/// `read`, unless it is or holds a symbolic link or is past its kind's
/// limits, which a mirror replaces whole.
fn usable(read: Option<Entry>) -> Option<Entry> {
    read.filter(|current| !current.symlink && !current.oversized)
}

fn held_files(current: Option<&Entry>) -> BTreeMap<&str, &EntryFile> {
    current
        .map(|current| {
            current
                .files
                .iter()
                .map(|file| (file.path.as_str(), file))
                .collect()
        })
        .unwrap_or_default()
}

/// The copy of `wanted` that `held` holds, at its path with its content.
fn held_copy<'a>(
    held: &BTreeMap<&str, &'a EntryFile>,
    wanted: &ManifestFile,
) -> Option<&'a EntryFile> {
    held.get(wanted.path.as_str())
        .copied()
        .filter(|file| file_digest(&file.bytes) == wanted.digest)
}

/// Whether `current` holds exactly the files of `entry`, each executable as
/// it says where a file system keeps that.
fn holds(current: &Entry, entry: &ManifestEntry) -> bool {
    let held = held_files(Some(current));
    held.len() == entry.files.len()
        && entry.files.iter().all(|wanted| {
            held_copy(&held, wanted)
                .is_some_and(|file| cfg!(not(unix)) || file.executable == wanted.executable)
        })
}

fn invalid(entry: &ManifestEntry) -> impl FnOnce(LibraryError) -> MirrorError + '_ {
    |source| MirrorError::Invalid {
        id: entry.id.clone(),
        source,
    }
}

/// The files of `entry`, each from `current` where it holds the same
/// content, else from `fetch`, checked against the entry's digests and
/// revision, and loaded as the session's loaders would.
fn assembled(
    entry: &ManifestEntry,
    current: Option<&Entry>,
    fetch: &mut impl FnMut(&ManifestEntry, &ManifestFile) -> io::Result<Vec<u8>>,
) -> Result<Vec<EntryFile>, MirrorError> {
    let held = held_files(current);
    let mut files = Vec::with_capacity(entry.files.len());
    for wanted in &entry.files {
        let bytes = match held_copy(&held, wanted) {
            Some(file) => file.bytes.clone(),
            None => fetch(entry, wanted)?,
        };
        if bytes.len() as u64 != wanted.size || file_digest(&bytes) != wanted.digest {
            return Err(MirrorError::Digest {
                id: entry.id.clone(),
                path: wanted.path.clone(),
            });
        }
        files.push(EntryFile {
            path: wanted.path.clone(),
            executable: wanted.executable,
            bytes,
        });
    }
    if revision_of(entry.kind, &entry.name, &files) != entry.revision {
        return Err(MirrorError::Revision {
            id: entry.id.clone(),
        });
    }
    store::checked_files(entry.kind, &entry.name, files).map_err(invalid(entry))
}

/// Puts the entry staged at `staging` in place in `root`, over whatever its
/// path holds: a skill swapped with the one it replaces, a profile or
/// command renamed over its file.
fn publish(root: &Path, entry: &ManifestEntry, staging: &Path) -> io::Result<()> {
    let dir = root.join(entry.kind.hub_dir());
    private_dir(&dir)?;
    let target = store::entry_path(entry.kind, &dir, &entry.name);
    let held = match fs::symlink_metadata(&target) {
        Ok(metadata) => Some(metadata.is_dir()),
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    match (entry.kind, held) {
        (Kind::Skill, Some(true)) => store::swap(&dir, staging, &target),
        (Kind::Skill, held) => {
            if held.is_some() {
                remove_no_follow(&target)?;
            }
            fs::rename(staging, &target)
        }
        (Kind::Profile | Kind::Command, held) => {
            if held == Some(true) {
                remove_no_follow(&target)?;
            }
            fs::rename(staging.join(store::single_file_name(&entry.name)), &target)
        }
    }
}

/// Every child of `root`'s kind directories no name in `desired` names,
/// and anything hidden beside them.
fn undesired(root: &Path, desired: &BTreeSet<(Kind, &str)>) -> io::Result<Vec<PathBuf>> {
    let mut undesired = Vec::new();
    for kind in Kind::ALL {
        let dir = root.join(kind.hub_dir());
        let children = match fs::read_dir(&dir) {
            Ok(children) => children,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        for child in children {
            let child = child?;
            let file_name = child.file_name();
            let kept = file_name.to_str().is_some_and(|file_name| {
                !file_name.starts_with(HIDDEN_PREFIX)
                    && desired.iter().any(|(desired_kind, name)| {
                        *desired_kind == kind && store::entry_path(kind, &dir, name) == child.path()
                    })
            });
            if !kept {
                undesired.push(child.path());
            }
        }
    }
    Ok(undesired)
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::BTreeMap;
    use std::fs;
    use std::io::{self, ErrorKind};
    #[cfg(unix)]
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::{Path, PathBuf};

    use caudra_agent::tools::native::skill::SKILL_FILE;
    use caudra_storage::hub_managed::{
        COMMANDS_DIR, HUB_MANAGED_DIR, MANIFEST_FILE, SKILLS_DIR, SYSTEM_PROMPTS_DIR,
    };
    use caudra_storage::id::LibraryEntryId;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        Manifest, ManifestEntry, ManifestFile, ManifestState, MirrorError, MirrorLock, apply,
        read_manifest, wanted, wipe,
    };
    use crate::manage::library::store::{EntryFile, Kind, revision_of};

    const HUB: &str = "node_hub";
    const SKILL_NAME: &str = "review";
    const RENAMED: &str = "audit";
    const COMMAND_NAME: &str = "deploy";
    const PROFILE_NAME: &str = "terse";
    const SKILL_TEXT: &str = "---\ndescription: Review\n---\nRead the diff.\n";
    const EDITED_SKILL_TEXT: &str = "---\ndescription: Review\n---\nRead the diff twice.\n";
    const SCRIPT_PATH: &str = "scripts/run.sh";
    const SCRIPT: &str = "#!/bin/sh\necho run\n";
    const COMMAND_TEXT: &str = "---\ndescription: Deploy\n---\nDeploy $ARGUMENTS\n";
    const PROFILE_TEXT: &str = "---\ndescription: Terse\n---\nAnswer in one line.\n";
    const MD: &str = ".md";
    const STALE_STAGING: &str = ".caudra-library-0000000000000000";
    const UNASSIGNED: &str = "left-behind";
    const FOREIGN_FILE: &str = "stray.txt";
    const ELSEWHERE: &str = "elsewhere";
    const REFUSED: &str = "the hub no longer manages this node";
    const NEWER_MANIFEST: &str = "{\"version\":2,\"hub\":\"node_hub\",\"entries\":[]}";
    #[cfg(unix)]
    const OWNER_FILE: u32 = 0o600;
    #[cfg(unix)]
    const OWNER_EXECUTABLE: u32 = 0o700;
    #[cfg(unix)]
    const MODE_BITS: u32 = 0o777;

    type Source = BTreeMap<(String, String), Vec<u8>>;

    /// A fresh state directory and the hub-managed root in it.
    fn state() -> (TempDir, PathBuf) {
        let state = TempDir::new().unwrap();
        let root = state.path().join(HUB_MANAGED_DIR);
        (state, root)
    }

    fn file(path: &str, text: &str, executable: bool) -> EntryFile {
        EntryFile {
            path: path.to_owned(),
            executable,
            bytes: text.as_bytes().to_vec(),
        }
    }

    /// The manifest entry of `files`, which `source` holds for a fetch.
    fn entry(
        id: &str,
        kind: Kind,
        name: &str,
        files: &[EntryFile],
        source: &mut Source,
    ) -> ManifestEntry {
        for file in files {
            source.insert((id.to_owned(), file.path.clone()), file.bytes.clone());
        }
        ManifestEntry {
            id: id.to_owned(),
            kind,
            name: name.to_owned(),
            revision: revision_of(kind, name, files),
            files: files.iter().map(ManifestFile::of).collect(),
        }
    }

    struct Ids {
        skill: String,
        command: String,
        profile: String,
    }

    impl Ids {
        fn new() -> Self {
            Self {
                skill: LibraryEntryId::generate().to_string(),
                command: LibraryEntryId::generate().to_string(),
                profile: LibraryEntryId::generate().to_string(),
            }
        }

        fn skill_named(&self, name: &str, text: &str, source: &mut Source) -> ManifestEntry {
            entry(
                &self.skill,
                Kind::Skill,
                name,
                &[
                    file(SKILL_FILE, text, false),
                    file(SCRIPT_PATH, SCRIPT, true),
                ],
                source,
            )
        }

        fn skill(&self, text: &str, source: &mut Source) -> ManifestEntry {
            self.skill_named(SKILL_NAME, text, source)
        }

        fn command(&self, source: &mut Source) -> ManifestEntry {
            entry(
                &self.command,
                Kind::Command,
                COMMAND_NAME,
                &[file(&format!("{COMMAND_NAME}{MD}"), COMMAND_TEXT, false)],
                source,
            )
        }

        fn every_kind(&self, source: &mut Source) -> Manifest {
            Manifest::new(
                HUB.to_owned(),
                vec![
                    self.skill(SKILL_TEXT, source),
                    self.command(source),
                    entry(
                        &self.profile,
                        Kind::Profile,
                        PROFILE_NAME,
                        &[file(&format!("{PROFILE_NAME}{MD}"), PROFILE_TEXT, false)],
                        source,
                    ),
                ],
            )
        }
    }

    /// Applies `desired` from `source` while `still` allows it, answering
    /// how many files it fetched.
    fn apply_while(
        root: &Path,
        desired: &Manifest,
        source: &Source,
        still: Result<(), String>,
    ) -> Result<usize, MirrorError> {
        let fetched = Cell::new(0);
        let lock = MirrorLock::take(root).unwrap();
        apply(
            &lock,
            root,
            desired,
            |entry, file| {
                fetched.set(fetched.get() + 1);
                source
                    .get(&(entry.id.clone(), file.path.clone()))
                    .cloned()
                    .ok_or_else(|| io::Error::from(ErrorKind::NotFound))
            },
            || still,
        )?;
        Ok(fetched.get())
    }

    fn apply_from(root: &Path, desired: &Manifest, source: &Source) -> Result<usize, MirrorError> {
        apply_while(root, desired, source, Ok(()))
    }

    fn wiped(root: &Path) -> Result<(), MirrorError> {
        wipe(&MirrorLock::take(root).unwrap(), root)
    }

    fn skill_file(root: &Path, name: &str) -> PathBuf {
        root.join(SKILLS_DIR).join(name).join(SKILL_FILE)
    }

    fn command_file(root: &Path) -> PathBuf {
        root.join(COMMANDS_DIR).join(format!("{COMMAND_NAME}{MD}"))
    }

    #[test]
    fn every_kind_lands_with_its_manifest() {
        let (_state, root) = state();
        let mut source = BTreeMap::new();
        let desired = Ids::new().every_kind(&mut source);

        apply_from(&root, &desired, &source).unwrap();

        assert_eq!(
            fs::read_to_string(skill_file(&root, SKILL_NAME)).unwrap(),
            SKILL_TEXT
        );
        assert_eq!(
            fs::read_to_string(command_file(&root)).unwrap(),
            COMMAND_TEXT
        );
        assert_eq!(
            fs::read_to_string(
                root.join(SYSTEM_PROMPTS_DIR)
                    .join(format!("{PROFILE_NAME}{MD}"))
            )
            .unwrap(),
            PROFILE_TEXT
        );
        assert_eq!(read_manifest(&root), ManifestState::Current(desired));
    }

    /// Hub copies are only their owner's to read, even under a umask that
    /// leaves new files readable by everyone.
    #[cfg(unix)]
    #[test]
    fn hub_copies_are_private() {
        let (_state, root) = state();
        let mut source = BTreeMap::new();

        apply_from(&root, &Ids::new().every_kind(&mut source), &source).unwrap();

        let mode = |path: PathBuf| fs::metadata(path).unwrap().permissions().mode() & MODE_BITS;
        let skill = root.join(SKILLS_DIR).join(SKILL_NAME);
        assert_eq!(mode(root.clone()), OWNER_EXECUTABLE);
        assert_eq!(mode(root.join(SKILLS_DIR)), OWNER_EXECUTABLE);
        assert_eq!(mode(skill.clone()), OWNER_EXECUTABLE);
        assert_eq!(mode(skill.join(SKILL_FILE)), OWNER_FILE);
        assert_eq!(mode(skill.join(SCRIPT_PATH)), OWNER_EXECUTABLE);
        assert_eq!(mode(command_file(&root)), OWNER_FILE);
        assert_eq!(mode(root.join(MANIFEST_FILE)), OWNER_FILE);
    }

    #[test]
    fn a_second_run_fetches_nothing_and_keeps_the_manifest() {
        let (_state, root) = state();
        let mut source = BTreeMap::new();
        let desired = Ids::new().every_kind(&mut source);
        apply_from(&root, &desired, &source).unwrap();
        let written = fs::metadata(root.join(MANIFEST_FILE))
            .unwrap()
            .modified()
            .unwrap();

        let fetched = apply_from(&root, &desired, &source).unwrap();

        assert_eq!(fetched, 0);
        assert_eq!(
            fs::metadata(root.join(MANIFEST_FILE))
                .unwrap()
                .modified()
                .unwrap(),
            written
        );
    }

    #[test]
    fn an_edit_fetches_only_the_file_that_changed() {
        let (_state, root) = state();
        let (ids, mut source) = (Ids::new(), BTreeMap::new());
        let first = Manifest::new(HUB.to_owned(), vec![ids.skill(SKILL_TEXT, &mut source)]);
        apply_from(&root, &first, &source).unwrap();
        let edited = Manifest::new(
            HUB.to_owned(),
            vec![ids.skill(EDITED_SKILL_TEXT, &mut source)],
        );

        let fetched = apply_from(&root, &edited, &source).unwrap();

        assert_eq!(fetched, 1);
        assert_eq!(
            fs::read_to_string(skill_file(&root, SKILL_NAME)).unwrap(),
            EDITED_SKILL_TEXT
        );
        assert_eq!(read_manifest(&root), ManifestState::Current(edited));
    }

    #[test]
    fn only_the_files_a_root_lacks_are_wanted() {
        let (_state, root) = state();
        let (ids, mut source) = (Ids::new(), BTreeMap::new());
        let first = Manifest::new(HUB.to_owned(), vec![ids.skill(SKILL_TEXT, &mut source)]);
        assert_eq!(
            wanted(&root, &first).unwrap().len(),
            first.entries[0].files.len()
        );
        apply_from(&root, &first, &source).unwrap();
        let edited = Manifest::new(
            HUB.to_owned(),
            vec![ids.skill(EDITED_SKILL_TEXT, &mut source)],
        );

        let wanted = wanted(&root, &edited).unwrap();

        assert_eq!(
            wanted
                .iter()
                .map(|(id, file)| (id.as_str(), file.path.as_str()))
                .collect::<Vec<_>>(),
            [(ids.skill.as_str(), SKILL_FILE)]
        );
    }

    #[test]
    fn a_rename_moves_the_entry_and_an_unassigned_one_goes() {
        let (_state, root) = state();
        let (ids, mut source) = (Ids::new(), BTreeMap::new());
        apply_from(&root, &ids.every_kind(&mut source), &source).unwrap();
        let desired = Manifest::new(
            HUB.to_owned(),
            vec![ids.skill_named(RENAMED, SKILL_TEXT, &mut source)],
        );

        apply_from(&root, &desired, &source).unwrap();

        assert!(skill_file(&root, RENAMED).exists());
        assert!(!root.join(SKILLS_DIR).join(SKILL_NAME).exists());
        assert_eq!(fs::read_dir(root.join(COMMANDS_DIR)).unwrap().count(), 0);
        assert_eq!(read_manifest(&root), ManifestState::Current(desired));
    }

    #[test]
    fn a_stale_staging_dir_and_unassigned_entries_are_cleared() {
        let (_state, root) = state();
        fs::create_dir_all(root.join(STALE_STAGING)).unwrap();
        let unassigned = root.join(SKILLS_DIR).join(UNASSIGNED);
        fs::create_dir_all(&unassigned).unwrap();
        fs::write(unassigned.join(SKILL_FILE), SKILL_TEXT).unwrap();
        let mut source = BTreeMap::new();
        let desired = Manifest::new(
            HUB.to_owned(),
            vec![Ids::new().skill(SKILL_TEXT, &mut source)],
        );

        apply_from(&root, &desired, &source).unwrap();

        assert!(!root.join(STALE_STAGING).exists());
        assert!(!unassigned.exists());
        assert!(skill_file(&root, SKILL_NAME).exists());
    }

    /// Every entry is staged and checked before any lands, so one that
    /// does not match its digest leaves the root as it was.
    #[test]
    fn one_entry_that_does_not_match_its_digest_lands_nothing() {
        let (_state, root) = state();
        let (ids, mut source) = (Ids::new(), BTreeMap::new());
        let desired = Manifest::new(
            HUB.to_owned(),
            vec![ids.command(&mut source), ids.skill(SKILL_TEXT, &mut source)],
        );
        source.insert(
            (ids.skill.clone(), SKILL_FILE.to_owned()),
            EDITED_SKILL_TEXT.as_bytes().to_vec(),
        );

        let applied = apply_from(&root, &desired, &source);

        assert!(
            matches!(applied, Err(MirrorError::Digest { .. })),
            "{applied:?}"
        );
        assert!(!command_file(&root).exists());
        assert!(!skill_file(&root, SKILL_NAME).exists());
        assert_eq!(read_manifest(&root), ManifestState::Absent);
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    }

    #[test]
    fn a_precondition_that_no_longer_holds_lands_nothing() {
        let (_state, root) = state();
        let mut source = BTreeMap::new();
        let desired = Ids::new().every_kind(&mut source);

        let applied = apply_while(&root, &desired, &source, Err(REFUSED.to_owned()));

        assert!(matches!(&applied, Err(MirrorError::Precondition(reason)) if reason == REFUSED));
        assert_eq!(read_manifest(&root), ManifestState::Absent);
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    }

    #[test]
    fn a_manifest_of_a_newer_build_is_never_written_over_but_is_wiped() {
        let (_state, root) = state();
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join(MANIFEST_FILE), NEWER_MANIFEST).unwrap();
        let mut source = BTreeMap::new();

        let applied = apply_from(&root, &Ids::new().every_kind(&mut source), &source);

        assert!(
            matches!(applied, Err(MirrorError::Unreadable(_))),
            "{applied:?}"
        );
        assert_eq!(
            fs::read_to_string(root.join(MANIFEST_FILE)).unwrap(),
            NEWER_MANIFEST
        );
        wiped(&root).unwrap();
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    }

    #[test_case("../escape" ; "parent")]
    #[test_case(".hidden" ; "hidden")]
    fn a_name_outside_its_directory_is_refused(name: &str) {
        let (_state, root) = state();
        let mut source = BTreeMap::new();
        let escaping = Ids::new().skill_named(name, SKILL_TEXT, &mut source);

        let applied = apply_from(
            &root,
            &Manifest::new(HUB.to_owned(), vec![escaping]),
            &source,
        );

        assert!(
            matches!(applied, Err(MirrorError::Invalid { .. })),
            "{applied:?}"
        );
        assert!(!root.exists());
    }

    #[test_case("../x" ; "parent")]
    #[test_case("/abs" ; "absolute")]
    fn a_file_path_outside_its_skill_is_refused(path: &str) {
        let (_state, root) = state();
        let mut source = BTreeMap::new();
        let mut escaping = Ids::new().skill(SKILL_TEXT, &mut source);
        escaping.files[1].path = path.to_owned();

        let desired = Manifest::new(HUB.to_owned(), vec![escaping]);

        assert!(matches!(
            wanted(&root, &desired),
            Err(MirrorError::Invalid { .. })
        ));
        assert!(matches!(
            apply_from(&root, &desired, &source),
            Err(MirrorError::Invalid { .. })
        ));
    }

    #[test]
    fn nothing_assigned_to_a_fresh_root_writes_nothing() {
        let (_state, root) = state();

        apply_from(
            &root,
            &Manifest::new(HUB.to_owned(), Vec::new()),
            &BTreeMap::new(),
        )
        .unwrap();

        assert!(!root.exists());
    }

    #[test]
    fn a_wipe_empties_the_root_and_keeps_it() {
        let (_state, root) = state();
        let mut source = BTreeMap::new();
        apply_from(&root, &Ids::new().every_kind(&mut source), &source).unwrap();
        fs::write(root.join(FOREIGN_FILE), SCRIPT).unwrap();

        wiped(&root).unwrap();

        assert!(root.is_dir());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    }

    /// A root that is a symbolic link is neither written through nor
    /// emptied, and what it leads to stays.
    #[cfg(unix)]
    #[test]
    fn a_linked_root_is_refused() {
        let (state, root) = state();
        let elsewhere = state.path().join(ELSEWHERE);
        fs::create_dir_all(&elsewhere).unwrap();
        fs::write(elsewhere.join(FOREIGN_FILE), SCRIPT).unwrap();
        symlink(&elsewhere, &root).unwrap();
        let mut source = BTreeMap::new();

        let applied = apply_from(&root, &Ids::new().every_kind(&mut source), &source);

        assert!(
            matches!(applied, Err(MirrorError::Linked(_))),
            "{applied:?}"
        );
        assert!(matches!(wiped(&root), Err(MirrorError::Linked(_))));
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 1);
    }

    /// A kind directory that is a symbolic link is never written through,
    /// and a wipe deletes the link alone.
    #[cfg(unix)]
    #[test]
    fn a_linked_kind_directory_is_refused() {
        let (state, root) = state();
        let elsewhere = state.path().join(ELSEWHERE);
        fs::create_dir_all(elsewhere.join(UNASSIGNED)).unwrap();
        fs::create_dir_all(&root).unwrap();
        symlink(&elsewhere, root.join(SKILLS_DIR)).unwrap();
        let mut source = BTreeMap::new();
        let desired = Manifest::new(
            HUB.to_owned(),
            vec![Ids::new().skill(SKILL_TEXT, &mut source)],
        );

        let applied = apply_from(&root, &desired, &source);

        assert!(
            matches!(applied, Err(MirrorError::Linked(_))),
            "{applied:?}"
        );
        assert!(matches!(
            wanted(&root, &desired),
            Err(MirrorError::Linked(_))
        ));
        wiped(&root).unwrap();
        assert!(elsewhere.join(UNASSIGNED).is_dir());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    }
}
