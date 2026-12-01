//! A linked node's workload limits: the directories a hub's sessions, files
//! and terminals stay in, whether a hub may start sessions, the highest
//! permission mode they run in, and the services a hub reaches. They live in
//! the node's state directory beside its hub pins, never in `caudra.toml`.
//! The hub that manages the node sets them; a node that no hub manages keeps
//! its own, which `caudra link limits` changes. The file keeps both, the
//! hub's with the hub and the management revision it set them under, so
//! when management ends the node's own come back.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use caudra_storage::private_file::{PrivateFile, PrivateFileError};
use caudra_storage::sessions::PermissionMode;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::config_version::{CONFIG_VERSION_KEY, FIRST_VERSION};
use crate::link::{LINK_TABLE, LinkService};

pub const LIMITS_FILE: &str = "link-limits.json";
pub const LIMITS_VERSION: u32 = 1;
/// The `caudra.toml` format that moved the limits out of `[link]`.
pub const LIMITS_MOVED_IN: u32 = 9;
pub const ROOTS_KEY: &str = "roots";
pub const ALLOW_NEW_SESSIONS_KEY: &str = "allow_new_sessions";
pub const MAX_PERMISSION_MODE_KEY: &str = "max_permission_mode";
pub const SERVICES_KEY: &str = "services";
pub const KEYS: [&str; 4] = [
    ROOTS_KEY,
    ALLOW_NEW_SESSIONS_KEY,
    MAX_PERMISSION_MODE_KEY,
    SERVICES_KEY,
];
pub const DEFAULT_PERMISSION_MODE: PermissionMode = PermissionMode::Auto;
const FILE_LIMIT: usize = 256 * 1024;
/// How often a write tries again while another process holds the lock.
const BUSY_TRIES: u32 = 20;
const BUSY_WAIT: Duration = Duration::from_millis(50);

/// The limits as one party set them. A key left unset takes the process's
/// default: every service, [`DEFAULT_PERMISSION_MODE`], the directory the
/// process starts in, and new sessions for `caudra node` but not the TUI.
#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct LinkLimits {
    pub roots: Option<Vec<PathBuf>>,
    pub allow_new_sessions: Option<bool>,
    pub max_permission_mode: Option<PermissionMode>,
    pub services: Option<BTreeSet<LinkService>>,
}

/// The limits the managing hub set, with whose they are.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HubLimits {
    /// The fingerprint of the hub's key.
    pub hub: String,
    /// The node's management revision when the hub set them.
    pub management_revision: u64,
    pub limits: LinkLimits,
}

/// Everything the store holds. `revision` moves with every write and is 0
/// while there is no file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StoredLimits {
    pub revision: u64,
    pub own: LinkLimits,
    pub managed: Option<HubLimits>,
}

/// Whose limits are in force.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LimitsSource {
    Own,
    Managed,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LimitsFile {
    version: u32,
    revision: u64,
    #[serde(default)]
    own: LinkLimits,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    managed: Option<HubLimits>,
}

#[derive(Debug, Error)]
pub enum LimitsError {
    #[error("invalid link limits: {ROOTS_KEY}: \"{}\" is not an absolute path", .0.display())]
    RelativeRoot(PathBuf),
    #[error("the link limits changed since they were read; read them again")]
    Stale,
    #[error("{LIMITS_FILE} does not hold valid link limits")]
    Corrupt,
    #[error("{LIMITS_FILE} has format version {0}, which this Caudra does not read; update Caudra")]
    Version(u32),
    #[error("{LIMITS_FILE}: {0}")]
    File(#[from] PrivateFileError),
    #[error("read the global caudra.toml: {0}")]
    Config(#[from] io::Error),
}

/// The store of the node whose state's persistent root is `root`.
pub struct LimitsStore {
    file: PrivateFile,
}

impl LinkLimits {
    /// Fails on a root that is not absolute.
    pub fn check(&self) -> Result<(), LimitsError> {
        match self.roots.iter().flatten().find(|root| !root.is_absolute()) {
            Some(relative) => Err(LimitsError::RelativeRoot(relative.clone())),
            None => Ok(()),
        }
    }

    /// The keys set, by name.
    pub fn set_keys(&self) -> impl Iterator<Item = &'static str> {
        [
            self.roots.is_some(),
            self.allow_new_sessions.is_some(),
            self.max_permission_mode.is_some(),
            self.services.is_some(),
        ]
        .into_iter()
        .zip(KEYS)
        .filter_map(|(set, key)| set.then_some(key))
    }

    pub fn permission_mode(&self) -> PermissionMode {
        self.max_permission_mode
            .clone()
            .unwrap_or(DEFAULT_PERMISSION_MODE)
    }

    pub fn served(&self) -> BTreeSet<LinkService> {
        self.services
            .clone()
            .unwrap_or_else(|| LinkService::ALL.into())
    }
}

impl StoredLimits {
    /// The limits in force while the hub whose key has the fingerprint
    /// `managing` manages the node, or no hub when `None`: that hub's once
    /// it set them, else the node's own.
    pub fn in_force(&self, managing: Option<&str>) -> (&LinkLimits, LimitsSource) {
        match managing.and_then(|hub| self.managed_by(hub)) {
            Some(limits) => (limits, LimitsSource::Managed),
            None => (&self.own, LimitsSource::Own),
        }
    }

    /// The limits hub `hub` set while it managed the node, `None` when it
    /// set none.
    pub fn managed_by(&self, hub: &str) -> Option<&LinkLimits> {
        self.managed
            .as_ref()
            .filter(|managed| managed.hub == hub)
            .map(|managed| &managed.limits)
    }
}

impl LimitsStore {
    pub fn open(root: &Path) -> Result<Self, LimitsError> {
        Ok(Self {
            file: PrivateFile::new(root.join(LIMITS_FILE), FILE_LIMIT)?,
        })
    }

    pub fn path(&self) -> &Path {
        self.file.path()
    }

    pub fn load(&self) -> Result<StoredLimits, LimitsError> {
        decode(self.file.load()?.data.as_deref())
    }

    /// Sets the node's own limits while the store is at revision
    /// `expected`, or whatever it is at when `None`.
    pub fn set_own(
        &self,
        expected: Option<u64>,
        limits: LinkLimits,
    ) -> Result<StoredLimits, LimitsError> {
        limits.check()?;
        self.update(expected, |stored| stored.own = limits.clone())
    }

    /// Sets the limits of the hub that manages the node, as [`Self::set_own`].
    pub fn set_managed(
        &self,
        expected: Option<u64>,
        managed: HubLimits,
    ) -> Result<StoredLimits, LimitsError> {
        managed.limits.check()?;
        self.update(expected, |stored| stored.managed = Some(managed.clone()))
    }

    /// Makes `own` the node's own limits when the store does not exist yet.
    /// False, changing nothing, when it does.
    pub fn adopt(&self, own: LinkLimits) -> Result<bool, LimitsError> {
        let snapshot = self.file.load()?;
        if snapshot.data.is_some() {
            return Ok(false);
        }
        let adopted = StoredLimits {
            revision: 1,
            own,
            managed: None,
        };
        match self
            .file
            .compare_exchange(&snapshot.revision, Some(&encode(&adopted)))
        {
            Ok(_) => Ok(true),
            Err(PrivateFileError::Conflict) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    fn update(
        &self,
        expected: Option<u64>,
        mut edit: impl FnMut(&mut StoredLimits),
    ) -> Result<StoredLimits, LimitsError> {
        let mut busy = 0;
        loop {
            let snapshot = self.file.load()?;
            let mut stored = decode(snapshot.data.as_deref())?;
            if expected.is_some_and(|expected| expected != stored.revision) {
                return Err(LimitsError::Stale);
            }
            edit(&mut stored);
            stored.revision += 1;
            match self
                .file
                .compare_exchange(&snapshot.revision, Some(&encode(&stored)))
            {
                Ok(_) => return Ok(stored),
                Err(PrivateFileError::Busy) if busy < BUSY_TRIES => {
                    busy += 1;
                    thread::sleep(BUSY_WAIT);
                }
                Err(PrivateFileError::Conflict) if expected.is_none() => continue,
                Err(PrivateFileError::Conflict) => return Err(LimitsError::Stale),
                Err(error) => return Err(error.into()),
            }
        }
    }
}

fn decode(data: Option<&[u8]>) -> Result<StoredLimits, LimitsError> {
    let Some(data) = data else {
        return Ok(StoredLimits::default());
    };
    let file: LimitsFile = serde_json::from_slice(data).map_err(|_| LimitsError::Corrupt)?;
    if file.version != LIMITS_VERSION {
        return Err(LimitsError::Version(file.version));
    }
    Ok(StoredLimits {
        revision: file.revision,
        own: file.own,
        managed: file.managed,
    })
}

fn encode(stored: &StoredLimits) -> Vec<u8> {
    let file = LimitsFile {
        version: LIMITS_VERSION,
        revision: stored.revision,
        own: stored.own.clone(),
        managed: stored.managed.clone(),
    };
    serde_json::to_vec_pretty(&file).unwrap_or_default()
}

/// What `text`, a global `caudra.toml` in a format from before
/// [`LIMITS_MOVED_IN`], sets of the limits under `[link]`. `None` when it
/// sets none of them, is newer, or does not parse.
pub fn legacy_limits(text: &str) -> Option<LinkLimits> {
    let document: toml::Table = text.parse().ok()?;
    let declared = match document.get(CONFIG_VERSION_KEY) {
        Some(version) => version.as_integer()?,
        None => i64::from(FIRST_VERSION),
    };
    if declared >= i64::from(LIMITS_MOVED_IN) {
        return None;
    }
    let link = document.get(LINK_TABLE)?.as_table()?;
    let limits: toml::Table = KEYS
        .iter()
        .filter_map(|key| Some(((*key).to_owned(), link.get(*key)?.clone())))
        .collect();
    if limits.is_empty() {
        return None;
    }
    match toml::Value::Table(limits).try_into::<LinkLimits>() {
        Ok(limits) => Some(limits),
        Err(error) => {
            tracing::warn!(%error, "the link limits under [link] do not read, so none moved");
            None
        }
    }
}

/// Moves the limits that `[link]` of the global `caudra.toml` at `config`
/// still sets into the store of the state whose persistent root is `root`,
/// before an upgrade of the file retires them. True when it moved them.
pub fn adopt_legacy(config: &Path, root: &Path) -> Result<bool, LimitsError> {
    let text = match fs::read_to_string(config) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    let Some(limits) = legacy_limits(&text) else {
        return Ok(false);
    };
    LimitsStore::open(&root.canonicalize()?)?.adopt(limits)
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    use caudra_storage::sessions::PermissionMode;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        HubLimits, LIMITS_FILE, LimitsError, LimitsSource, LimitsStore, LinkLimits, adopt_legacy,
        legacy_limits,
    };
    use crate::link::LinkService;

    const ROOT: &str = "/srv/projects";
    const RELATIVE: &str = "projects";
    const HUB: &str = "hub-key";
    const OTHER_HUB: &str = "other-key";
    const LEGACY: &str = "version = 8\n[link]\nauto_local = false\nroots = [\"/srv/projects\"]\nallow_new_sessions = false\nmax_permission_mode = \"ask\"\nservices = [\"terminal\"]\n";
    const CONFIG: &str = "caudra.toml";

    const PRIVATE_MODE: u32 = 0o700;

    fn private_dir() -> TempDir {
        let directory = TempDir::new().unwrap();
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(PRIVATE_MODE)).unwrap();
        directory
    }

    fn store(directory: &TempDir) -> LimitsStore {
        LimitsStore::open(&directory.path().canonicalize().unwrap()).unwrap()
    }

    fn legacy() -> LinkLimits {
        LinkLimits {
            roots: Some(vec![PathBuf::from(ROOT)]),
            allow_new_sessions: Some(false),
            max_permission_mode: Some(PermissionMode::Ask),
            services: Some([LinkService::Terminal].into()),
        }
    }

    fn hub_limits(hub: &str) -> HubLimits {
        HubLimits {
            hub: hub.to_owned(),
            management_revision: 3,
            limits: LinkLimits {
                max_permission_mode: Some(PermissionMode::Yolo),
                ..LinkLimits::default()
            },
        }
    }

    #[test]
    fn a_config_from_before_the_move_gives_up_its_limits() {
        assert_eq!(legacy_limits(LEGACY), Some(legacy()));
    }

    #[test_case("version = 9\n[link]\nroots = [\"/srv\"]\n" ; "already_moved")]
    #[test_case("version = 8\n[link]\nauto_local = false\n" ; "no_limits")]
    #[test_case("version = 8\n" ; "no_link_table")]
    #[test_case("version = 8\n[link]\nservices = [\"shell\"]\n" ; "unknown_service")]
    fn a_config_without_old_limits_gives_up_none(text: &str) {
        assert_eq!(legacy_limits(text), None);
    }

    #[test]
    fn an_unversioned_config_is_from_before_the_move() {
        assert!(legacy_limits("[link]\nallow_new_sessions = true\n").is_some());
    }

    #[test]
    fn adopting_moves_the_old_limits_into_a_new_store_once() {
        let directory = private_dir();
        let config = directory.path().join(CONFIG);
        fs::write(&config, LEGACY).unwrap();

        assert!(adopt_legacy(&config, directory.path()).unwrap());
        assert!(!adopt_legacy(&config, directory.path()).unwrap());

        let stored = store(&directory).load().unwrap();
        assert_eq!(stored.own, legacy());
        assert_eq!(stored.revision, 1);
        assert_eq!(stored.managed, None);
    }

    #[test]
    fn adopting_never_replaces_a_store_that_exists() {
        let directory = private_dir();
        let config = directory.path().join(CONFIG);
        fs::write(&config, LEGACY).unwrap();
        store(&directory)
            .set_own(None, LinkLimits::default())
            .unwrap();

        assert!(!adopt_legacy(&config, directory.path()).unwrap());
        assert_eq!(store(&directory).load().unwrap().own, LinkLimits::default());
    }

    #[test]
    fn a_missing_store_holds_nothing_at_revision_zero() {
        let directory = private_dir();

        let stored = store(&directory).load().unwrap();

        assert_eq!(stored.revision, 0);
        assert_eq!(
            stored.in_force(Some(HUB)),
            (&LinkLimits::default(), LimitsSource::Own)
        );
        assert!(!directory.path().join(LIMITS_FILE).exists());
    }

    #[test_case(Some(HUB), LimitsSource::Managed ; "its_hub_manages")]
    #[test_case(Some(OTHER_HUB), LimitsSource::Own ; "another_hub_manages")]
    #[test_case(None, LimitsSource::Own ; "no_hub_manages")]
    fn the_managing_hubs_limits_hold_only_while_it_manages(
        managing: Option<&str>,
        expected: LimitsSource,
    ) {
        let directory = private_dir();
        let store = store(&directory);
        store.set_own(None, legacy()).unwrap();
        let stored = store.set_managed(None, hub_limits(HUB)).unwrap();

        let (limits, source) = stored.in_force(managing);

        assert_eq!(source, expected);
        let want = match expected {
            LimitsSource::Managed => hub_limits(HUB).limits,
            LimitsSource::Own => legacy(),
        };
        assert_eq!(limits, &want);
    }

    #[test]
    fn a_write_against_a_stale_revision_is_refused() {
        let directory = private_dir();
        let store = store(&directory);
        let read = store.load().unwrap().revision;
        store.set_own(Some(read), legacy()).unwrap();

        let refused = store.set_managed(Some(read), hub_limits(HUB));

        assert!(matches!(refused, Err(LimitsError::Stale)));
        assert_eq!(store.load().unwrap().managed, None);
    }

    #[test]
    fn a_relative_root_is_refused() {
        let directory = private_dir();
        let limits = LinkLimits {
            roots: Some(vec![PathBuf::from(RELATIVE)]),
            ..LinkLimits::default()
        };

        let refused = store(&directory).set_own(None, limits);

        assert!(
            matches!(refused, Err(LimitsError::RelativeRoot(root)) if root == Path::new(RELATIVE))
        );
    }

    #[test]
    fn the_set_keys_are_named() {
        assert_eq!(
            legacy().set_keys().collect::<Vec<_>>(),
            [
                "roots",
                "allow_new_sessions",
                "max_permission_mode",
                "services"
            ]
        );
        assert_eq!(LinkLimits::default().set_keys().count(), 0);
    }
}
