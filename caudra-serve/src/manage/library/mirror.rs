//! Brings a hub-managed root to exactly the entries a hub assigned: each
//! entry whose files differ is staged beside its kind's directory and renamed
//! into place, a skill swapped with the one it replaces, every entry no
//! longer assigned goes, and `manifest.json` is written last, so a manifest
//! never names an entry before it is whole. A run cut short leaves each entry
//! whole, old or new, and the next run finishes it and clears what it staged.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, ErrorKind};
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use caudra_agent::library::notify_library_changed;
use caudra_storage::hub_managed::MANIFEST_FILE;
use caudra_storage::{StorageError, atomic_write_permissions};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::store::{
    self, Entry, EntryFile, FILE_MODE, HIDDEN_PREFIX, Kind, LibraryError, STAGING_PREFIX,
    file_digest, revision_of,
};

/// The first version of `manifest.json`.
pub(crate) const HUB_MANAGED_MANIFEST_VERSION: u32 = 1;
const UNREADABLE_MANIFEST: &str = "the hub-managed manifest does not load";

/// Held by every change of a hub-managed root in this process.
static APPLYING: Mutex<()> = Mutex::new(());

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
    /// The digest of its files, as [`revision_of`] makes it.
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

#[derive(Debug, Error)]
pub(crate) enum MirrorError {
    #[error("the hub-managed directory could not be changed: {0}")]
    Io(#[from] io::Error),
    #[error("the hub-managed manifest could not be written: {0}")]
    Storage(#[from] StorageError),
    #[error("the hub's entry {id} does not load: {source}")]
    Invalid { id: String, source: LibraryError },
    #[error("the hub's entry {id} sent {path} with content that does not match its digest")]
    Digest { id: String, path: String },
    #[error("the hub's entry {id} sent files that do not make its revision")]
    Revision { id: String },
    #[error("the hub assigned two {kind} entries named {name}")]
    Duplicate { kind: &'static str, name: String },
}

/// The manifest of the root at `root`, `None` while it has none or one this
/// build does not read.
pub(crate) fn read_manifest(root: &Path) -> Option<Manifest> {
    let path = root.join(MANIFEST_FILE);
    let bytes = fs::read(&path).ok()?;
    serde_json::from_slice::<Manifest>(&bytes)
        .ok()
        .filter(|manifest| manifest.version == HUB_MANAGED_MANIFEST_VERSION)
        .or_else(|| {
            tracing::warn!(path = %path.display(), "{UNREADABLE_MANIFEST}");
            None
        })
}

/// Brings `root` to exactly `desired`, asking `fetch` for each file it holds
/// no copy of, and tells every listener once anything changed. Running it
/// again with the same `desired` changes nothing.
pub(crate) fn apply(
    root: &Path,
    desired: &Manifest,
    mut fetch: impl FnMut(&ManifestEntry, &ManifestFile) -> io::Result<Vec<u8>>,
) -> Result<(), MirrorError> {
    let named = checked(desired)?;
    let _applying = APPLYING.lock().unwrap_or_else(PoisonError::into_inner);
    clear_staged(root)?;
    let mut written = 0;
    for entry in &desired.entries {
        let dir = root.join(entry.kind.hub_dir());
        fs::create_dir_all(&dir)?;
        let current = usable(store::read(entry.kind, &dir, &entry.name)?);
        if current
            .as_ref()
            .is_some_and(|current| current.revision() == entry.revision)
        {
            continue;
        }
        let files = assembled(entry, current.as_ref(), &mut fetch)?;
        place(entry, &dir, &files, current.is_some())?;
        written += 1;
    }
    let removed = remove_undesired(root, &named)?;
    let unchanged = written == 0
        && removed == 0
        && match read_manifest(root) {
            Some(manifest) => manifest == *desired,
            None => desired.entries.is_empty(),
        };
    if unchanged {
        return Ok(());
    }
    let manifest = serde_json::to_vec_pretty(desired).map_err(io::Error::from)?;
    fs::create_dir_all(root)?;
    atomic_write_permissions(&root.join(MANIFEST_FILE), &manifest, FILE_MODE)?;
    tracing::info!(
        hub = %desired.hub,
        entries = desired.entries.len(),
        written,
        removed,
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

/// The names `desired` assigns, each of its kind, refused when two share
/// one or a name would land outside its directory.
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
    }
    Ok(named)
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

/// Empties `root`, which stays so every watch on it holds, and tells every
/// listener when it held anything.
pub(crate) fn wipe(root: &Path) -> io::Result<()> {
    let _applying = APPLYING.lock().unwrap_or_else(PoisonError::into_inner);
    let children = match fs::read_dir(root) {
        Ok(children) => children.collect::<io::Result<Vec<_>>>()?,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if children.is_empty() {
        return Ok(());
    }
    for child in &children {
        remove(&child.path())?;
    }
    tracing::info!(root = %root.display(), removed = children.len(), "wiped the hub-managed library");
    notify_library_changed();
    Ok(())
}

fn invalid(entry: &ManifestEntry) -> impl FnOnce(LibraryError) -> MirrorError + '_ {
    |source| MirrorError::Invalid {
        id: entry.id.clone(),
        source,
    }
}

/// Deletes what an earlier run staged and never placed.
fn clear_staged(root: &Path) -> io::Result<()> {
    let children = match fs::read_dir(root) {
        Ok(children) => children,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for child in children.flatten() {
        if child
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(STAGING_PREFIX))
        {
            tracing::info!(path = %child.path().display(), "deleted a hub-managed entry an earlier sync staged");
            remove(&child.path())?;
        }
    }
    Ok(())
}

/// The files of `entry`, each from `current` where it holds the same
/// content, else from `fetch`, checked against the entry's digests.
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
    let files = store::checked_files(entry.kind, &entry.name, files).map_err(invalid(entry))?;
    if revision_of(&files) != entry.revision {
        return Err(MirrorError::Revision {
            id: entry.id.clone(),
        });
    }
    Ok(files)
}

/// Puts `files` at `entry`'s path in `dir`, in place of what is there:
/// `replacing` an entry of its kind, else anything else first deleted.
fn place(
    entry: &ManifestEntry,
    dir: &Path,
    files: &[EntryFile],
    replacing: bool,
) -> Result<(), MirrorError> {
    let target = store::entry_path(entry.kind, dir, &entry.name);
    if !replacing && store::exists(&target)? {
        remove(&target)?;
    }
    match entry.kind {
        Kind::Skill => store::commit_skill(dir, &target, &target, files, replacing)?,
        Kind::Profile | Kind::Command => {
            atomic_write_permissions(&target, &files[0].bytes, FILE_MODE)?;
        }
    }
    Ok(())
}

/// Deletes every entry of `root` no name in `desired` names, and anything
/// hidden beside them, answering how many it deleted.
fn remove_undesired(root: &Path, desired: &BTreeSet<(Kind, &str)>) -> io::Result<usize> {
    let mut removed = 0;
    for kind in Kind::ALL {
        let dir = root.join(kind.hub_dir());
        let children = match fs::read_dir(&dir) {
            Ok(children) => children,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        for child in children.flatten() {
            let file_name = child.file_name();
            let kept = file_name.to_str().is_some_and(|file_name| {
                !file_name.starts_with(HIDDEN_PREFIX)
                    && desired.iter().any(|(desired_kind, name)| {
                        *desired_kind == kind && store::entry_path(kind, &dir, name) == child.path()
                    })
            });
            if !kept {
                remove(&child.path())?;
                removed += 1;
            }
        }
    }
    Ok(removed)
}

/// Deletes `path`, a directory with all it holds, never following a link.
/// One another process deleted first is gone all the same.
fn remove(path: &Path) -> io::Result<()> {
    let removed = fs::symlink_metadata(path).and_then(|metadata| match metadata.is_dir() {
        true => fs::remove_dir_all(path),
        false => fs::remove_file(path),
    });
    match removed {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use caudra_agent::tools::native::skill::SKILL_FILE;
    use caudra_storage::hub_managed::{COMMANDS_DIR, SKILLS_DIR, SYSTEM_PROMPTS_DIR};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    const HUB: &str = "node_hub";
    const SKILL_ID: &str = "lib_skill";
    const COMMAND_ID: &str = "lib_command";
    const PROFILE_ID: &str = "lib_profile";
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
        source: &mut BTreeMap<(String, String), Vec<u8>>,
    ) -> ManifestEntry {
        for file in files {
            source.insert((id.to_owned(), file.path.clone()), file.bytes.clone());
        }
        ManifestEntry {
            id: id.to_owned(),
            kind,
            name: name.to_owned(),
            revision: revision_of(files),
            files: files.iter().map(ManifestFile::of).collect(),
        }
    }

    fn skill(text: &str, source: &mut BTreeMap<(String, String), Vec<u8>>) -> ManifestEntry {
        entry(
            SKILL_ID,
            Kind::Skill,
            SKILL_NAME,
            &[
                file(SKILL_FILE, text, false),
                file(SCRIPT_PATH, SCRIPT, true),
            ],
            source,
        )
    }

    fn every_kind(source: &mut BTreeMap<(String, String), Vec<u8>>) -> Manifest {
        Manifest::new(
            HUB.to_owned(),
            vec![
                skill(SKILL_TEXT, source),
                entry(
                    COMMAND_ID,
                    Kind::Command,
                    COMMAND_NAME,
                    &[file(&format!("{COMMAND_NAME}{MD}"), COMMAND_TEXT, false)],
                    source,
                ),
                entry(
                    PROFILE_ID,
                    Kind::Profile,
                    PROFILE_NAME,
                    &[file(&format!("{PROFILE_NAME}{MD}"), PROFILE_TEXT, false)],
                    source,
                ),
            ],
        )
    }

    /// Applies `desired` from `source`, answering how many files it fetched.
    fn apply_from(
        root: &Path,
        desired: &Manifest,
        source: &BTreeMap<(String, String), Vec<u8>>,
    ) -> Result<usize, MirrorError> {
        let fetched = Cell::new(0);
        apply(root, desired, |entry, file| {
            fetched.set(fetched.get() + 1);
            source
                .get(&(entry.id.clone(), file.path.clone()))
                .cloned()
                .ok_or_else(|| io::Error::from(ErrorKind::NotFound))
        })?;
        Ok(fetched.get())
    }

    fn skill_file(root: &Path, name: &str) -> std::path::PathBuf {
        root.join(SKILLS_DIR).join(name).join(SKILL_FILE)
    }

    #[test]
    fn every_kind_lands_with_its_manifest() {
        let root = TempDir::new().unwrap();
        let mut source = BTreeMap::new();
        let desired = every_kind(&mut source);

        apply_from(root.path(), &desired, &source).unwrap();

        assert_eq!(
            fs::read_to_string(skill_file(root.path(), SKILL_NAME)).unwrap(),
            SKILL_TEXT
        );
        assert_eq!(
            fs::read_to_string(
                root.path()
                    .join(COMMANDS_DIR)
                    .join(format!("{COMMAND_NAME}{MD}"))
            )
            .unwrap(),
            COMMAND_TEXT
        );
        assert_eq!(
            fs::read_to_string(
                root.path()
                    .join(SYSTEM_PROMPTS_DIR)
                    .join(format!("{PROFILE_NAME}{MD}"))
            )
            .unwrap(),
            PROFILE_TEXT
        );
        assert_eq!(read_manifest(root.path()), Some(desired));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let script = root
                .path()
                .join(SKILLS_DIR)
                .join(SKILL_NAME)
                .join(SCRIPT_PATH);
            assert_ne!(
                fs::metadata(script).unwrap().permissions().mode() & 0o111,
                0
            );
        }
    }

    #[test]
    fn a_second_run_fetches_nothing_and_keeps_the_manifest() {
        let root = TempDir::new().unwrap();
        let mut source = BTreeMap::new();
        let desired = every_kind(&mut source);
        apply_from(root.path(), &desired, &source).unwrap();
        let written = fs::metadata(root.path().join(MANIFEST_FILE))
            .unwrap()
            .modified()
            .unwrap();

        let fetched = apply_from(root.path(), &desired, &source).unwrap();

        assert_eq!(fetched, 0);
        assert_eq!(
            fs::metadata(root.path().join(MANIFEST_FILE))
                .unwrap()
                .modified()
                .unwrap(),
            written
        );
    }

    #[test]
    fn an_edit_fetches_only_the_file_that_changed() {
        let root = TempDir::new().unwrap();
        let mut source = BTreeMap::new();
        let first = Manifest::new(HUB.to_owned(), vec![skill(SKILL_TEXT, &mut source)]);
        apply_from(root.path(), &first, &source).unwrap();
        let edited = Manifest::new(HUB.to_owned(), vec![skill(EDITED_SKILL_TEXT, &mut source)]);

        let fetched = apply_from(root.path(), &edited, &source).unwrap();

        assert_eq!(fetched, 1);
        assert_eq!(
            fs::read_to_string(skill_file(root.path(), SKILL_NAME)).unwrap(),
            EDITED_SKILL_TEXT
        );
        assert_eq!(read_manifest(root.path()), Some(edited));
    }

    #[test]
    fn only_the_files_a_root_lacks_are_wanted() {
        let root = TempDir::new().unwrap();
        let mut source = BTreeMap::new();
        let first = Manifest::new(HUB.to_owned(), vec![skill(SKILL_TEXT, &mut source)]);
        assert_eq!(
            wanted(root.path(), &first).unwrap().len(),
            first.entries[0].files.len()
        );
        apply_from(root.path(), &first, &source).unwrap();
        let edited = Manifest::new(HUB.to_owned(), vec![skill(EDITED_SKILL_TEXT, &mut source)]);

        let wanted = wanted(root.path(), &edited).unwrap();

        assert_eq!(
            wanted
                .iter()
                .map(|(id, file)| (id.as_str(), file.path.as_str()))
                .collect::<Vec<_>>(),
            [(SKILL_ID, SKILL_FILE)]
        );
    }

    #[test]
    fn a_rename_moves_the_entry_and_an_unassigned_one_goes() {
        let root = TempDir::new().unwrap();
        let mut source = BTreeMap::new();
        apply_from(root.path(), &every_kind(&mut source), &source).unwrap();
        let mut renamed = skill(SKILL_TEXT, &mut source);
        renamed.name = RENAMED.to_owned();
        let desired = Manifest::new(HUB.to_owned(), vec![renamed]);

        apply_from(root.path(), &desired, &source).unwrap();

        assert!(skill_file(root.path(), RENAMED).exists());
        assert!(!root.path().join(SKILLS_DIR).join(SKILL_NAME).exists());
        assert_eq!(
            fs::read_dir(root.path().join(COMMANDS_DIR))
                .unwrap()
                .count(),
            0
        );
        assert_eq!(read_manifest(root.path()), Some(desired));
    }

    #[test]
    fn a_stale_staging_dir_and_unassigned_entries_are_cleared() {
        let root = TempDir::new().unwrap();
        fs::create_dir_all(root.path().join(STALE_STAGING)).unwrap();
        let unassigned = root.path().join(SKILLS_DIR).join(UNASSIGNED);
        fs::create_dir_all(&unassigned).unwrap();
        fs::write(unassigned.join(SKILL_FILE), SKILL_TEXT).unwrap();
        let mut source = BTreeMap::new();
        let desired = Manifest::new(HUB.to_owned(), vec![skill(SKILL_TEXT, &mut source)]);

        apply_from(root.path(), &desired, &source).unwrap();

        assert!(!root.path().join(STALE_STAGING).exists());
        assert!(!unassigned.exists());
        assert!(skill_file(root.path(), SKILL_NAME).exists());
    }

    #[test]
    fn a_file_that_does_not_match_its_digest_changes_nothing() {
        let root = TempDir::new().unwrap();
        let mut source = BTreeMap::new();
        let desired = Manifest::new(HUB.to_owned(), vec![skill(SKILL_TEXT, &mut source)]);
        source.insert(
            (SKILL_ID.to_owned(), SKILL_FILE.to_owned()),
            EDITED_SKILL_TEXT.as_bytes().to_vec(),
        );

        let applied = apply_from(root.path(), &desired, &source);

        assert!(
            matches!(applied, Err(MirrorError::Digest { .. })),
            "{applied:?}"
        );
        assert!(!skill_file(root.path(), SKILL_NAME).exists());
        assert_eq!(read_manifest(root.path()), None);
    }

    #[test_case("../escape" ; "parent")]
    #[test_case(".hidden" ; "hidden")]
    fn a_name_outside_its_directory_is_refused(name: &str) {
        let root = TempDir::new().unwrap();
        let mut source = BTreeMap::new();
        let mut escaping = skill(SKILL_TEXT, &mut source);
        escaping.name = name.to_owned();

        let applied = apply_from(
            root.path(),
            &Manifest::new(HUB.to_owned(), vec![escaping]),
            &source,
        );

        assert!(
            matches!(applied, Err(MirrorError::Invalid { .. })),
            "{applied:?}"
        );
        assert!(!root.path().join(SKILLS_DIR).exists());
    }

    #[test]
    fn nothing_assigned_to_a_fresh_root_writes_nothing() {
        let root = TempDir::new().unwrap();
        let missing = root.path().join(UNASSIGNED);

        apply_from(
            &missing,
            &Manifest::new(HUB.to_owned(), Vec::new()),
            &BTreeMap::new(),
        )
        .unwrap();

        assert!(!missing.exists());
    }

    #[test]
    fn a_wipe_empties_the_root_and_keeps_it() {
        let root = TempDir::new().unwrap();
        let mut source = BTreeMap::new();
        apply_from(root.path(), &every_kind(&mut source), &source).unwrap();
        fs::write(root.path().join(FOREIGN_FILE), SCRIPT).unwrap();

        wipe(root.path()).unwrap();

        assert!(root.path().is_dir());
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    }
}
