//! Published app revisions under `<state>/apps/`. Each revision's files are a tree in a
//! `workcell-snapshot-store` object store (`.objects`, content-addressed, verified on every
//! read, owner-only). Each app's `<name>/active` file names its active revision and the
//! revisions it had, and is the only record of what runs: a working tree never is.
//!
//! The active file is replaced atomically through [`PrivateFile`], under its exclusive lock,
//! taken with bounded retries and never waited on. Publishing compares and swaps the active
//! revision. Unreferenced objects are not collected yet. The active file also keeps, for each
//! trigger of the active revision, the fingerprint of its definition and when that definition
//! became active, so the scheduler never records an occurrence from before it, and a reader
//! that holds the shared lock sees the active revision no publish can change under it.
//!
//! A revision's compiled UI is a tree of its own in the same object store, which
//! `<name>/ui/<digest>` names with the compiler ABI it was built under.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use caudra_storage::private_file::{PrivateFile, PrivateFileError};
use serde::{Deserialize, Serialize};
use workcell_snapshot_store::{
    Content, Entry, EntryKind, Meta, ObjectId, ObjectStore, ROOT_SCOPE, SnapshotId, StoreOptions,
};

use crate::bundle::{Bundle, BundleError, MAX_FILE_BYTES};
use crate::meta::{AppMeta, MetaError, is_app_name, parse_app};
use crate::triggers::definitions;
use crate::ui::UiModules;

const OBJECTS_DIR: &str = ".objects";
const ACTIVE_FILE: &str = "active";
const UI_BUILDS_DIR: &str = "ui";
const MAX_UI_BUILD_BYTES: usize = 4096;
/// Tries to save a UI build: a writer that loses the race once tries again.
const UI_BUILD_ATTEMPTS: usize = 2;
const DIGEST_HEX_LEN: usize = 64;
/// Revisions kept in an app's history, oldest dropped first.
pub const MAX_HISTORY: usize = 64;
const MAX_ACTIVE_BYTES: usize = 1024 * 1024;
const MAX_OBJECT_BYTES: usize = 2 * MAX_FILE_BYTES;
const LOCK_ATTEMPTS: u32 = 50;
const LOCK_BACKOFF: Duration = Duration::from_millis(10);

/// One published revision of an app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Revision {
    /// See [`Bundle::digest`].
    pub digest: String,
    /// The object store's tree of the revision's files.
    pub tree: String,
    /// Unix milliseconds.
    pub published_at: u64,
    pub state_version: u32,
}

/// One file of a published revision, as the object store keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredFile {
    pub path: String,
    pub bytes: u64,
    oid: ObjectId,
}

impl StoredFile {
    /// The content's object id in hex, the same for two files exactly when their content is.
    pub fn id(&self) -> String {
        self.oid.to_string()
    }
}

/// When the definition of one trigger became active.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Activation {
    /// See [`crate::triggers::definition`].
    pub definition: String,
    /// Unix milliseconds.
    pub since: u64,
}

/// The active revision of an app and when each of its triggers' definitions became active.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Active {
    pub revision: Revision,
    /// By trigger name. A file older than these records has none, and a trigger missing here
    /// counts as active since its revision was published.
    pub triggers: BTreeMap<String, Activation>,
    /// When the revision became active, unix milliseconds.
    pub activated_at: u64,
}

impl Active {
    /// When the trigger `name`, defined as `definition` now, became active.
    pub fn since(&self, name: &str, definition: &str) -> u64 {
        self.triggers
            .get(name)
            .filter(|activation| activation.definition == definition)
            .map_or(self.revision.published_at, |activation| activation.since)
    }
}

/// What publishing or rolling back changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Published {
    pub digest: String,
    pub previous: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ActiveFile {
    active: String,
    /// Oldest first, each digest once.
    history: Vec<Revision>,
    #[serde(default)]
    triggers: BTreeMap<String, Activation>,
    /// When the active revision became active, unix milliseconds. A file older than this record
    /// has none, and its revision counts as active since it was published.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    activated_at: Option<u64>,
}

/// Where a revision's compiled UI is, and the compiler ABI that built it.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct UiBuild {
    abi: String,
    tree: String,
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error(transparent)]
    Bundle(#[from] BundleError),
    #[error(transparent)]
    Meta(#[from] MetaError),
    #[error("the app object store failed: {0}")]
    Objects(#[from] workcell_snapshot_store::StoreError),
    #[error("the active revision file failed: {0}")]
    Active(#[from] PrivateFileError),
    #[error("could not write {}: {source}", path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("{0:?} is not an app name")]
    InvalidName(String),
    #[error("app {name} is active at {}, not at the expected {}", show(.found), show(.expected))]
    Conflict {
        name: String,
        expected: Option<String>,
        found: Option<String>,
    },
    #[error("app {0} has no published revision")]
    NotPublished(String),
    #[error("app {name} has no revision {digest} in its history")]
    UnknownRevision { name: String, digest: String },
    #[error("revision {digest} holds no {path}")]
    MissingFile { digest: String, path: String },
    #[error("{} already exists; checkout writes only into a directory it creates", .0.display())]
    DestinationExists(PathBuf),
    #[error("the active revision file of {0} is corrupt")]
    Corrupt(String),
    #[error("revision {0} does not hold the files its digest names")]
    DigestMismatch(String),
    #[error("{0:?} is not a revision digest")]
    InvalidDigest(String),
}

fn show(digest: &Option<String>) -> &str {
    digest.as_deref().unwrap_or("no revision")
}

/// The published revisions of every app under one state directory.
pub struct RevisionStore {
    root: PathBuf,
    objects: ObjectStore,
}

impl RevisionStore {
    /// Opens the store at `root`, normally `<state>/apps`, creating it owner-only.
    pub fn open(root: &Path) -> Result<Self, StoreError> {
        let root = std::path::absolute(root).map_err(|source| StoreError::Io {
            path: root.to_path_buf(),
            source,
        })?;
        let objects = ObjectStore::open(
            &root.join(OBJECTS_DIR),
            StoreOptions {
                private: true,
                max_object_bytes: Some(MAX_OBJECT_BYTES),
            },
        )?;
        Ok(Self { root, objects })
    }

    /// Snapshots `bundle` and makes it the app's active revision, if the active revision is still
    /// `expected` (`None`: the app was never published) and `admit` accepts the new revision once
    /// the active file is about to change. Publishing the active revision again changes nothing.
    pub fn publish<E: From<StoreError>>(
        &self,
        bundle: &Bundle,
        expected: Option<&str>,
        admit: impl Fn(&Revision) -> Result<(), E>,
    ) -> Result<Published, E> {
        let meta = parse_app(bundle.source().map_err(StoreError::from)?)
            .map_err(StoreError::from)?
            .meta;
        let digest = bundle.digest();
        let defined = definitions(&meta);
        let tree = self.write(bundle)?;
        let revision = Revision {
            digest: digest.clone(),
            tree,
            published_at: now_ms(),
            state_version: meta.state_version,
        };
        self.update(&meta.name, |active| {
            let found = active.as_ref().map(|active| active.active.clone());
            if found.as_deref() != expected {
                return Err(StoreError::Conflict {
                    name: meta.name.clone(),
                    expected: expected.map(str::to_owned),
                    found,
                }
                .into());
            }
            admit(&revision)?;
            let mut next = active.unwrap_or_default();
            next.triggers = activate(&next.triggers, &defined, revision.published_at);
            next.history.retain(|kept| kept.digest != digest);
            next.history.push(revision.clone());
            let excess = next.history.len().saturating_sub(MAX_HISTORY);
            next.history.drain(..excess);
            next.active.clone_from(&digest);
            next.activated_at = Some(revision.published_at);
            Ok((
                Some(next),
                Published {
                    digest: digest.clone(),
                    previous: found,
                },
            ))
        })
    }

    /// Makes `digest`, a revision in the app's history, active again, if `admit` accepts it once
    /// the active file is about to change.
    pub fn rollback<E: From<StoreError>>(
        &self,
        name: &str,
        digest: &str,
        expected: &str,
        admit: impl Fn(&Revision) -> Result<(), E>,
    ) -> Result<Published, E> {
        let defined = self.definitions(&self.revision(name, Some(digest))?)?;
        self.update(name, |active| {
            let mut active = active.ok_or_else(|| StoreError::NotPublished(name.to_owned()))?;
            if active.active != expected {
                return Err(StoreError::Conflict {
                    name: name.to_owned(),
                    expected: Some(expected.to_owned()),
                    found: Some(active.active),
                }
                .into());
            }
            let target = active
                .history
                .iter()
                .find(|kept| kept.digest == digest)
                .ok_or_else(|| StoreError::UnknownRevision {
                    name: name.to_owned(),
                    digest: digest.to_owned(),
                })?;
            admit(target)?;
            let now = now_ms();
            active.triggers = activate(&active.triggers, &defined, now);
            active.activated_at = Some(now);
            let previous = std::mem::replace(&mut active.active, digest.to_owned());
            Ok((
                Some(active),
                Published {
                    digest: digest.to_owned(),
                    previous: Some(previous),
                },
            ))
        })
    }

    /// Forgets the app, its active revision and its history, if the active revision is still
    /// `expected`, and drops its compiled UIs. The objects stay, as every unreferenced object
    /// does.
    pub fn remove(&self, name: &str, expected: &str) -> Result<(), StoreError> {
        self.update(name, |active| {
            let found = active.map(|active| active.active);
            if found.as_deref() != Some(expected) {
                return Err(StoreError::Conflict {
                    name: name.to_owned(),
                    expected: Some(expected.to_owned()),
                    found,
                });
            }
            Ok((None, ()))
        })?;
        let builds = self.root.join(name).join(UI_BUILDS_DIR);
        match fs::remove_dir_all(&builds) {
            Err(source) if source.kind() != io::ErrorKind::NotFound => Err(StoreError::Io {
                path: builds,
                source,
            }),
            _ => Ok(()),
        }
    }

    pub fn active(&self, name: &str) -> Result<Option<Revision>, StoreError> {
        Ok(self.activations(name)?.map(|active| active.revision))
    }

    /// The active revision and when its triggers' definitions became active.
    pub fn activations(&self, name: &str) -> Result<Option<Active>, StoreError> {
        let Some(active) = self.load(name)? else {
            return Ok(None);
        };
        let revision = active
            .history
            .into_iter()
            .find(|revision| revision.digest == active.active)
            .ok_or_else(|| StoreError::Corrupt(name.to_owned()))?;
        Ok(Some(Active {
            activated_at: active.activated_at.unwrap_or(revision.published_at),
            revision,
            triggers: active.triggers,
        }))
    }

    /// Runs `read` on the app's active revision while holding the shared lock of its active
    /// file, so no publish or rollback changes the revision until `read` returns. The lock is
    /// taken with bounded retries, as a publish takes it.
    pub fn while_active<T, E: From<StoreError>>(
        &self,
        name: &str,
        read: impl FnOnce(Option<Active>) -> Result<T, E>,
    ) -> Result<T, E> {
        let _shared = self.shared_lock(name)?;
        read(self.activations(name)?)
    }

    fn shared_lock(&self, name: &str) -> Result<File, StoreError> {
        let file = self.active_file(name)?;
        let mut attempts = 0;
        loop {
            match file.try_lease(false) {
                Err(PrivateFileError::Busy) if attempts < LOCK_ATTEMPTS => {
                    attempts += 1;
                    thread::sleep(LOCK_BACKOFF);
                }
                leased => return Ok(leased?),
            }
        }
    }

    /// The definitions of `revision`'s triggers.
    fn definitions(&self, revision: &Revision) -> Result<BTreeMap<String, String>, StoreError> {
        let bundle = self.bundle(revision)?;
        let meta: AppMeta = parse_app(bundle.source()?)?.meta;
        Ok(definitions(&meta))
    }

    /// The app's revisions, newest first.
    pub fn history(&self, name: &str) -> Result<Vec<Revision>, StoreError> {
        Ok(self
            .load(name)?
            .map(|active| active.history.into_iter().rev().collect())
            .unwrap_or_default())
    }

    /// A revision of the app from its history: `digest`, or the active one.
    pub fn revision(&self, name: &str, digest: Option<&str>) -> Result<Revision, StoreError> {
        let Some(digest) = digest else {
            return self
                .active(name)?
                .ok_or_else(|| StoreError::NotPublished(name.to_owned()));
        };
        self.history(name)?
            .into_iter()
            .find(|revision| revision.digest == digest)
            .ok_or_else(|| StoreError::UnknownRevision {
                name: name.to_owned(),
                digest: digest.to_owned(),
            })
    }

    /// One file of a revision, read and verified from the object store.
    pub fn read(&self, revision: &Revision, path: &str) -> Result<Vec<u8>, StoreError> {
        let entry = self
            .entries(revision)?
            .into_iter()
            .find(|entry| entry.path == path)
            .ok_or_else(|| StoreError::MissingFile {
                digest: revision.digest.clone(),
                path: path.to_owned(),
            })?;
        Ok(self.objects.read_blob(&entry.content.oid)?)
    }

    /// Whether a revision holds `path`, without reading any file.
    pub fn holds(&self, revision: &Revision, path: &str) -> Result<bool, StoreError> {
        Ok(self
            .entries(revision)?
            .iter()
            .any(|entry| entry.path == path))
    }

    /// Every file of a revision in path byte order, sized from the object store without reading
    /// any.
    pub fn files(&self, revision: &Revision) -> Result<Vec<StoredFile>, StoreError> {
        let mut files = self
            .entries(revision)?
            .into_iter()
            .map(|entry| {
                Ok(StoredFile {
                    bytes: self.objects.blob_size(&entry.content.oid)?,
                    path: entry.path,
                    oid: entry.content.oid,
                })
            })
            .collect::<Result<Vec<_>, StoreError>>()?;
        files.sort_by(|left, right| left.path.cmp(&right.path));
        Ok(files)
    }

    /// The content of a file [`Self::files`] listed, verified against its object id.
    pub fn read_file(&self, file: &StoredFile) -> Result<Vec<u8>, StoreError> {
        Ok(self.objects.read_blob(&file.oid)?)
    }

    /// Every file of a revision, checked against its digest.
    pub fn bundle(&self, revision: &Revision) -> Result<Bundle, StoreError> {
        let files = self
            .entries(revision)?
            .into_iter()
            .map(|entry| Ok((entry.path, self.objects.read_blob(&entry.content.oid)?)))
            .collect::<Result<Vec<_>, StoreError>>()?;
        let bundle = Bundle::new(files)?;
        if bundle.digest() != revision.digest {
            return Err(StoreError::DigestMismatch(revision.digest.clone()));
        }
        Ok(bundle)
    }

    /// Writes a revision's files into `dest`, which this call creates and which must not exist
    /// yet, and returns the revision's digest.
    pub fn checkout(
        &self,
        name: &str,
        digest: Option<&str>,
        dest: &Path,
    ) -> Result<String, StoreError> {
        let revision = self.revision(name, digest)?;
        let bundle = self.bundle(&revision)?;
        bundle.write(dest).map_err(|source| match source.kind() {
            io::ErrorKind::AlreadyExists => StoreError::DestinationExists(dest.to_path_buf()),
            _ => StoreError::Io {
                path: dest.to_path_buf(),
                source,
            },
        })?;
        Ok(revision.digest)
    }

    /// The UI modules of revision `digest` of the app, compiled under `abi`, or `None` when they
    /// were never compiled or another ABI compiled them.
    pub fn ui_build(
        &self,
        name: &str,
        digest: &str,
        abi: &str,
    ) -> Result<Option<UiModules>, StoreError> {
        let Some(data) = self.ui_build_file(name, digest)?.load()?.data else {
            return Ok(None);
        };
        let build: UiBuild =
            serde_json::from_slice(&data).map_err(|_| StoreError::Corrupt(name.to_owned()))?;
        if build.abi != abi {
            return Ok(None);
        }
        let tree: SnapshotId = build.tree.parse()?;
        self.objects
            .entries(&tree)?
            .into_iter()
            .map(|entry| Ok((entry.path, self.objects.read_blob(&entry.content.oid)?)))
            .collect::<Result<UiModules, StoreError>>()
            .map(Some)
    }

    /// Keeps `modules`, compiled under `abi` from revision `digest` of the app, in place of a
    /// build under another ABI. Once this returns, a build of exactly that revision under `abi`
    /// is kept: this one, or one another writer saved first.
    pub fn save_ui_build(
        &self,
        name: &str,
        digest: &str,
        abi: &str,
        modules: &UiModules,
    ) -> Result<(), StoreError> {
        let tree = self.write_files(
            modules
                .iter()
                .map(|(path, content)| (path.as_str(), content.as_slice())),
        )?;
        let file = self.ui_build_file(name, digest)?;
        let encoded = serde_json::to_vec(&UiBuild {
            abi: abi.to_owned(),
            tree,
        })
        .map_err(|_| StoreError::Corrupt(name.to_owned()))?;
        let mut attempts = 0;
        loop {
            let snapshot = file.load()?;
            if let Some(data) = &snapshot.data
                && serde_json::from_slice::<UiBuild>(data).is_ok_and(|kept| kept.abi == abi)
            {
                return Ok(());
            }
            attempts += 1;
            match file.compare_exchange(&snapshot.revision, Some(&encoded)) {
                Ok(_) => return Ok(()),
                Err(PrivateFileError::Busy | PrivateFileError::Conflict)
                    if attempts < UI_BUILD_ATTEMPTS => {}
                Err(error) => return Err(error.into()),
            }
        }
    }

    fn ui_build_file(&self, name: &str, digest: &str) -> Result<PrivateFile, StoreError> {
        if !is_app_name(name) {
            return Err(StoreError::InvalidName(name.to_owned()));
        }
        if digest.len() != DIGEST_HEX_LEN || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(StoreError::InvalidDigest(digest.to_owned()));
        }
        Ok(PrivateFile::new(
            self.root.join(name).join(UI_BUILDS_DIR).join(digest),
            MAX_UI_BUILD_BYTES,
        )?)
    }

    fn write(&self, bundle: &Bundle) -> Result<String, StoreError> {
        self.write_files(
            bundle
                .files()
                .iter()
                .map(|(path, content)| (path.as_str(), content.as_slice())),
        )
    }

    fn write_files<'a>(
        &self,
        files: impl ExactSizeIterator<Item = (&'a str, &'a [u8])>,
    ) -> Result<String, StoreError> {
        let mut entries = Vec::with_capacity(files.len());
        let mut total_bytes = 0;
        for (path, content) in files {
            let written = self.objects.write_blob(content)?;
            total_bytes += content.len() as u64;
            entries.push(Entry {
                path: path.to_owned(),
                content: Content {
                    kind: EntryKind::File,
                    oid: written.oid,
                },
            });
        }
        let meta = Meta {
            scope: ROOT_SCOPE.to_owned(),
            pruned: Vec::new(),
            exclusions: Vec::new(),
            skipped: Default::default(),
            file_count: entries.len() as u64,
            total_bytes,
        };
        let tree = self.objects.build(&entries, &meta)?;
        self.objects.sync()?;
        Ok(tree.to_string())
    }

    fn entries(&self, revision: &Revision) -> Result<Vec<Entry>, StoreError> {
        let tree: SnapshotId = revision.tree.parse()?;
        Ok(self.objects.entries(&tree)?)
    }

    fn active_file(&self, name: &str) -> Result<PrivateFile, StoreError> {
        if !is_app_name(name) {
            return Err(StoreError::InvalidName(name.to_owned()));
        }
        Ok(PrivateFile::new(
            self.root.join(name).join(ACTIVE_FILE),
            MAX_ACTIVE_BYTES,
        )?)
    }

    fn load(&self, name: &str) -> Result<Option<ActiveFile>, StoreError> {
        let data = self.active_file(name)?.load()?.data;
        decode(name, data.as_deref())
    }

    /// Replaces the active file with what `change` makes of it, or removes it when `change`
    /// makes nothing, retrying when another writer holds the lock or replaced the file between
    /// the read and the write.
    fn update<T, E: From<StoreError>>(
        &self,
        name: &str,
        change: impl Fn(Option<ActiveFile>) -> Result<(Option<ActiveFile>, T), E>,
    ) -> Result<T, E> {
        let file = self.active_file(name)?;
        let mut attempts = 0;
        loop {
            let snapshot = file.load().map_err(StoreError::from)?;
            let (next, result) = change(decode(name, snapshot.data.as_deref())?)?;
            let encoded = next
                .map(|next| serde_json::to_vec(&next))
                .transpose()
                .map_err(|_| StoreError::Corrupt(name.to_owned()))?;
            match file.compare_exchange(&snapshot.revision, encoded.as_deref()) {
                Ok(_) => return Ok(result),
                Err(PrivateFileError::Busy | PrivateFileError::Conflict)
                    if attempts < LOCK_ATTEMPTS =>
                {
                    attempts += 1;
                    thread::sleep(LOCK_BACKOFF);
                }
                Err(error) => return Err(StoreError::from(error).into()),
            }
        }
    }
}

/// The activations of `defined`, the triggers of a revision becoming active at `now`: each
/// keeps when it became active while its definition is the one `before` holds.
fn activate(
    before: &BTreeMap<String, Activation>,
    defined: &BTreeMap<String, String>,
    now: u64,
) -> BTreeMap<String, Activation> {
    defined
        .iter()
        .map(|(name, definition)| {
            let since = before
                .get(name)
                .filter(|kept| &kept.definition == definition)
                .map_or(now, |kept| kept.since);
            (
                name.clone(),
                Activation {
                    definition: definition.clone(),
                    since,
                },
            )
        })
        .collect()
}

fn decode(name: &str, data: Option<&[u8]>) -> Result<Option<ActiveFile>, StoreError> {
    data.map(|data| serde_json::from_slice(data).map_err(|_| StoreError::Corrupt(name.to_owned())))
        .transpose()
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

#[cfg(test)]
mod tests {
    use std::fs;
    #[cfg(unix)]
    use std::fs::Permissions;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::bundle::APP_SOURCE;

    #[cfg(unix)]
    const OWNER_ONLY: u32 = 0o700;
    const NAME: &str = "notes";
    const TEST_FILE: &str = "tests/add.json";
    const TEST_CONTENT: &str = "{\"tool\": \"add\"}";
    const ABI: &str = "compiler-one";
    const OTHER_ABI: &str = "compiler-two";
    const UI_MODULE: &str = "ui/index.js";
    const UI_JAVASCRIPT: &[u8] = b"export default () => null;";

    fn source(description: &str) -> String {
        format!(
            "export const meta = {{ name: \"{NAME}\", description: \"{description}\", tools: {{ add: {{ description: \"Add\", input: {{ type: \"object\" }} }} }} }};\nexport async function add() {{ return 1; }}\n"
        )
    }

    fn draft(description: &str) -> TempDir {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join(APP_SOURCE), source(description)).unwrap();
        fs::create_dir(dir.path().join("tests")).unwrap();
        fs::write(dir.path().join(TEST_FILE), TEST_CONTENT).unwrap();
        dir
    }

    fn bundle(description: &str) -> Bundle {
        Bundle::new(vec![
            (APP_SOURCE.to_owned(), source(description).into_bytes()),
            (TEST_FILE.to_owned(), TEST_CONTENT.as_bytes().to_vec()),
        ])
        .unwrap()
    }

    fn admit(_: &Revision) -> Result<(), StoreError> {
        Ok(())
    }

    fn publish(
        store: &RevisionStore,
        description: &str,
        expected: Option<&str>,
    ) -> Result<Published, StoreError> {
        store.publish(&bundle(description), expected, admit)
    }

    fn store() -> (TempDir, RevisionStore) {
        let builder = &mut tempfile::Builder::new();
        #[cfg(unix)]
        builder.permissions(Permissions::from_mode(OWNER_ONLY));
        let root = builder.tempdir().unwrap();
        let store = RevisionStore::open(root.path()).unwrap();
        (root, store)
    }

    #[test]
    fn publishing_compares_and_swaps_the_active_revision() {
        let (_root, store) = store();
        let first = publish(&store, "One", None).unwrap();
        assert_eq!(first.previous, None);
        let conflict = publish(&store, "Two", None).unwrap_err();
        assert!(
            matches!(conflict, StoreError::Conflict { found: Some(ref found), .. } if *found == first.digest)
        );
        let second = publish(&store, "Two", Some(&first.digest)).unwrap();
        assert_eq!(second.previous.as_deref(), Some(first.digest.as_str()));
        assert_eq!(store.active(NAME).unwrap().unwrap().digest, second.digest);
        let history: Vec<String> = store
            .history(NAME)
            .unwrap()
            .into_iter()
            .map(|revision| revision.digest)
            .collect();
        assert_eq!(history, [second.digest, first.digest]);
    }

    #[test]
    fn the_digest_depends_on_content_only() {
        let (_root, store) = store();
        let first = publish(&store, "One", None).unwrap();
        let again = publish(&store, "One", Some(&first.digest)).unwrap();
        assert_eq!(again.digest, first.digest);
        assert_eq!(store.history(NAME).unwrap().len(), 1);
        assert_eq!(
            Bundle::read(draft("One").path()).unwrap().digest(),
            first.digest
        );
    }

    #[test]
    fn rollback_switches_only_from_the_expected_revision_to_one_in_the_history() {
        let (_root, store) = store();
        let first = publish(&store, "One", None).unwrap();
        let second = publish(&store, "Two", Some(&first.digest)).unwrap();
        let unknown = store
            .rollback(NAME, "0".repeat(64).as_str(), &second.digest, admit)
            .unwrap_err();
        assert!(matches!(unknown, StoreError::UnknownRevision { .. }));
        let stale = store
            .rollback(NAME, &first.digest, &first.digest, admit)
            .unwrap_err();
        assert!(matches!(stale, StoreError::Conflict { .. }));
        let rolled = store
            .rollback(NAME, &first.digest, &second.digest, admit)
            .unwrap();
        assert_eq!(rolled.previous, Some(second.digest));
        assert_eq!(store.active(NAME).unwrap().unwrap().digest, first.digest);
    }

    #[test]
    fn checkout_materializes_a_revision_only_into_a_new_directory() {
        let (_root, store) = store();
        let published = publish(&store, "One", None).unwrap();
        let dest = TempDir::new().unwrap();
        let target = dest.path().join("checkout");
        assert_eq!(
            store.checkout(NAME, None, &target).unwrap(),
            published.digest
        );
        assert_eq!(
            fs::read_to_string(target.join(APP_SOURCE)).unwrap(),
            source("One")
        );
        assert_eq!(
            fs::read_to_string(target.join(TEST_FILE)).unwrap(),
            TEST_CONTENT
        );
        let refused = store.checkout(NAME, None, &target).unwrap_err();
        assert!(matches!(refused, StoreError::DestinationExists(_)));
    }

    #[test]
    fn a_revisions_files_are_listed_in_path_order_and_read_one_at_a_time() {
        let (_root, store) = store();
        let first = publish(&store, "One", None).unwrap();
        let second = publish(&store, "Two", Some(&first.digest)).unwrap();
        let listed = |digest: &str| {
            store
                .files(&store.revision(NAME, Some(digest)).unwrap())
                .unwrap()
        };

        let (before, after) = (listed(&first.digest), listed(&second.digest));

        let expected = bundle("Two");
        assert_eq!(
            after
                .iter()
                .map(|file| (file.path.as_str(), file.bytes))
                .collect::<Vec<_>>(),
            expected
                .files()
                .iter()
                .map(|(path, content)| (path.as_str(), content.len() as u64))
                .collect::<Vec<_>>()
        );
        for (file, (_, content)) in after.iter().zip(expected.files()) {
            assert_eq!(&store.read_file(file).unwrap(), content);
        }
        assert_ne!(before[0].id(), after[0].id());
        assert_eq!(before[1].id(), after[1].id());
    }

    #[test_case("../active" ; "a_path")]
    #[test_case("0123" ; "too_short")]
    fn a_ui_build_is_named_only_by_a_revision_digest(digest: &str) {
        let (_root, store) = store();
        assert!(matches!(
            store.ui_build(NAME, digest, ABI),
            Err(StoreError::InvalidDigest(_))
        ));
    }

    #[test]
    fn a_ui_build_is_kept_under_the_abi_that_built_it() {
        let (_root, store) = store();
        let digest = publish(&store, "One", None).unwrap().digest;
        let modules = UiModules::from([(UI_MODULE.to_owned(), UI_JAVASCRIPT.to_vec())]);

        store.save_ui_build(NAME, &digest, ABI, &modules).unwrap();

        assert_eq!(store.ui_build(NAME, &digest, ABI).unwrap(), Some(modules));
        assert_eq!(store.ui_build(NAME, &digest, OTHER_ABI).unwrap(), None);
    }

    #[test]
    fn a_ui_build_another_writer_saved_under_the_same_abi_is_kept() {
        let (_root, store) = store();
        let digest = publish(&store, "One", None).unwrap().digest;
        let first = UiModules::from([(UI_MODULE.to_owned(), UI_JAVASCRIPT.to_vec())]);
        store.save_ui_build(NAME, &digest, ABI, &first).unwrap();

        store
            .save_ui_build(NAME, &digest, ABI, &UiModules::new())
            .unwrap();

        assert_eq!(store.ui_build(NAME, &digest, ABI).unwrap(), Some(first));
    }

    #[test]
    fn an_app_never_published_has_no_revision() {
        let (_root, store) = store();
        assert_eq!(store.active(NAME).unwrap(), None);
        assert!(matches!(
            store.revision(NAME, None),
            Err(StoreError::NotPublished(_))
        ));
        assert!(matches!(
            store.active("../escape"),
            Err(StoreError::InvalidName(_))
        ));
    }
}
