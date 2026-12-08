//! A linked node's workload limits: the directories a hub's sessions, files
//! and terminals stay in, whether a hub may start sessions, the highest
//! permission mode they run in, and the services a hub reaches. They live in
//! the node's state directory beside its hub pins, never in `caudra.toml`.
//! The hub that manages the node sets them; a node that no hub manages keeps
//! its own, which `caudra link limits` changes. The file keeps both, the
//! hub's with the hub and the management tenure it set them under, so when
//! management ends the node's own come back, and a later tenure starts with
//! none.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use caudra_storage::StateDir;
use caudra_storage::id::{Node, canonical_id};
use caudra_storage::private_file::{PrivateFile, PrivateFileError};
use caudra_storage::sessions::PermissionMode;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use toml::de::{DeTable, Deserializer as TomlDeserializer};

use crate::config_version::{CONFIG_VERSION_KEY, FIRST_VERSION};
use crate::interpolation::{self, Lookup};
use crate::link::{LINK_TABLE, LinkService};

pub const LIMITS_FILE: &str = "link-limits.json";
/// v2 names the managing hub by its `node_` id.
pub const LIMITS_VERSION: u32 = 2;
const PRE_NODE_ID_LIMITS_VERSION: u32 = 1;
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
    /// The hub's node id.
    pub hub: String,
    /// The hub's management tenure when it set them. They hold only while
    /// that tenure lasts, so pairing the hub again or handing management
    /// back to it never brings them back.
    pub tenure: String,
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
    #[error("the link limits under [link] in caudra.toml do not read, so none moved: {0}")]
    Legacy(String),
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
        named([
            self.roots.is_some(),
            self.allow_new_sessions.is_some(),
            self.max_permission_mode.is_some(),
            self.services.is_some(),
        ])
    }

    /// The keys `other` sets otherwise, cleared ones included, by name.
    pub fn changed_keys(&self, other: &Self) -> impl Iterator<Item = &'static str> {
        named([
            self.roots != other.roots,
            self.allow_new_sessions != other.allow_new_sessions,
            self.max_permission_mode != other.max_permission_mode,
            self.services != other.services,
        ])
    }

    /// These limits with each root resolved, symlinks and all, so a later
    /// change of a link on the way never moves a root. A root that does not
    /// resolve stays as written.
    pub fn canonical(self) -> Self {
        Self {
            roots: self.roots.map(|roots| {
                roots
                    .into_iter()
                    .map(|root| root.canonicalize().unwrap_or(root))
                    .collect()
            }),
            ..self
        }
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

fn named(flags: [bool; 4]) -> impl Iterator<Item = &'static str> {
    flags
        .into_iter()
        .zip(KEYS)
        .filter_map(|(named, key)| named.then_some(key))
}

impl StoredLimits {
    /// The limits in force while the hub with the id in `managing` manages
    /// the node under the tenure beside it, or no hub
    /// when `None`: that hub's once it set them in that tenure, else the
    /// node's own.
    pub fn in_force(&self, managing: Option<(&str, &str)>) -> (&LinkLimits, LimitsSource) {
        match managing.and_then(|(hub, tenure)| self.managed_by(hub, tenure)) {
            Some(limits) => (limits, LimitsSource::Managed),
            None => (&self.own, LimitsSource::Own),
        }
    }

    /// The limits hub `hub` set in its management tenure `tenure`, `None`
    /// when it set none then.
    pub fn managed_by(&self, hub: &str, tenure: &str) -> Option<&LinkLimits> {
        self.managed
            .as_ref()
            .filter(|managed| managed.hub == hub && managed.tenure == tenure)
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
        self.update(expected, |stored| {
            stored.own = limits.clone();
            true
        })
    }

    /// Sets the limits of the hub that manages the node, as [`Self::set_own`].
    pub fn set_managed(
        &self,
        expected: Option<u64>,
        managed: HubLimits,
    ) -> Result<StoredLimits, LimitsError> {
        managed.limits.check()?;
        self.update(expected, |stored| {
            stored.managed = Some(managed.clone());
            true
        })
    }

    /// Writes what `edit` makes of the store unless it answers false.
    fn update(
        &self,
        expected: Option<u64>,
        mut edit: impl FnMut(&mut StoredLimits) -> bool,
    ) -> Result<StoredLimits, LimitsError> {
        let mut busy = 0;
        loop {
            let snapshot = self.file.load()?;
            let mut stored = decode(snapshot.data.as_deref())?;
            if expected.is_some_and(|expected| expected != stored.revision) {
                return Err(LimitsError::Stale);
            }
            if !edit(&mut stored) {
                return Ok(stored);
            }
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
    let managed = match file.version {
        LIMITS_VERSION => file.managed,
        PRE_NODE_ID_LIMITS_VERSION => file.managed.map(|managed| HubLimits {
            hub: canonical_id::<Node>(&managed.hub),
            ..managed
        }),
        version => return Err(LimitsError::Version(version)),
    };
    Ok(StoredLimits {
        revision: file.revision,
        own: file.own,
        managed,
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

/// Whether `text`, a global `caudra.toml` in a format from before
/// [`LIMITS_MOVED_IN`], sets a limit under `[link]`. False when it is newer
/// or does not parse.
fn sets_old_limits(text: &str) -> bool {
    let Ok(document) = text.parse::<toml::Table>() else {
        return false;
    };
    let declared = match document.get(CONFIG_VERSION_KEY) {
        Some(version) => version.as_integer(),
        None => Some(i64::from(FIRST_VERSION)),
    };
    declared.is_some_and(|declared| declared < i64::from(LIMITS_MOVED_IN))
        && document
            .get(LINK_TABLE)
            .and_then(toml::Value::as_table)
            .is_some_and(|link| KEYS.iter().any(|key| link.contains_key(*key)))
}

/// The limits `text`, the global `caudra.toml` at `config`, sets under
/// `[link]` in a format from before [`LIMITS_MOVED_IN`], as that format's
/// loader read them: each reference expanded and each value checked. `None`
/// when it sets none. Fails on a value the old loader refused, so nothing
/// moves.
fn legacy_limits(config: &Path, text: &str) -> Result<Option<LinkLimits>, LimitsError> {
    if !sets_old_limits(text) {
        return Ok(None);
    }
    let mut root = DeTable::parse(text).map_err(|error| LimitsError::Legacy(error.to_string()))?;
    let link = root.get_mut().remove_entry(LINK_TABLE);
    root.get_mut().clear();
    if let Some((key, table)) = link {
        root.get_mut().insert(key, table);
    }
    interpolation::expand(root.get_mut(), text, Lookup::Global(config))
        .map_err(|error| LimitsError::Legacy(error.to_string()))?;
    let document = toml::Table::deserialize(TomlDeserializer::from(root))
        .map_err(|error| LimitsError::Legacy(error.to_string()))?;
    let link = document
        .get(LINK_TABLE)
        .and_then(toml::Value::as_table)
        .cloned()
        .unwrap_or_default();
    let limits: toml::Table = KEYS
        .iter()
        .filter_map(|key| Some(((*key).to_owned(), link.get(*key)?.clone())))
        .collect();
    let limits = toml::Value::Table(limits)
        .try_into::<LinkLimits>()
        .map_err(|error| LimitsError::Legacy(error.to_string()))?;
    limits.check()?;
    Ok(Some(limits))
}

/// Makes the own limits of the state whose persistent root is `root` the
/// ones `text`, the global `caudra.toml` at `config`, sets under `[link]`,
/// each root resolved. Leaves the store alone when it sets none.
fn move_limits(config: &Path, text: &str, root: &Path) -> Result<(), LimitsError> {
    let Some(limits) = legacy_limits(config, text)? else {
        return Ok(());
    };
    let root = root.canonicalize().map_err(PrivateFileError::from)?;
    LimitsStore::open(&root)?
        .set_own(None, limits.canonical())
        .map(drop)
}

/// Run before a rewrite of the global `caudra.toml` at `config` from
/// `original` to [`LIMITS_MOVED_IN`] retires its limits under `[link]`:
/// makes them the own limits of `state_dir`. Fails, and the rewrite with it,
/// when they do not read or the store cannot take them, so they stay in the
/// file.
pub fn keep_before_rewrite(
    state_dir: &StateDir,
    config: &Path,
    original: &str,
) -> Result<(), String> {
    move_limits(config, original, state_dir.persistent_path()).map_err(|error| error.to_string())
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::{Path, PathBuf};

    use caudra_storage::sessions::PermissionMode;
    use tempfile::TempDir;
    use test_case::test_case;

    use caudra_storage::StateDir;

    use super::{
        HubLimits, LIMITS_FILE, LIMITS_VERSION, LimitsError, LimitsSource, LimitsStore, LinkLimits,
        PRE_NODE_ID_LIMITS_VERSION, keep_before_rewrite, legacy_limits,
    };
    use crate::ENV_FILE;
    use crate::link::LinkService;

    const ROOT: &str = "/srv/projects";
    const RELATIVE: &str = "projects";
    const HUB: &str = "hub-key";
    const OTHER_HUB: &str = "other-key";
    const TENURE: &str = "tenure";
    const LATER_TENURE: &str = "later-tenure";
    const LEGACY: &str = "version = 8\n[link]\nauto_local = false\nroots = [\"/srv/projects\"]\nallow_new_sessions = false\nmax_permission_mode = \"ask\"\nservices = [\"terminal\"]\n";
    const REFERENCED: &str = "version = 8\n[link]\nroots = [\"{env:CAUDRA_TEST_LINK_LIMITS_HOME}/work\"]\nmax_permission_mode = \"{env:CAUDRA_TEST_LINK_LIMITS_MODE}\"\n";
    const REFERENCED_VALUES: &str =
        "CAUDRA_TEST_LINK_LIMITS_HOME=/srv\nCAUDRA_TEST_LINK_LIMITS_MODE=ask\n";
    const REFERENCED_ROOT: &str = "/srv/work";
    const UNSET_REFERENCE: &str =
        "version = 8\n[link]\nmax_permission_mode = \"{env:CAUDRA_TEST_LINK_LIMITS_UNSET}\"\n";
    const CONFIG: &str = "caudra.toml";
    const STATE: &str = "state";
    const TARGET: &str = "target";
    const OTHER_TARGET: &str = "other-target";
    const LINK: &str = "link";

    const PRIVATE_MODE: u32 = 0o700;
    const READ_ONLY_MODE: u32 = 0o500;
    const LEGACY_HUB: &str = "aLRxlCJBsQD_nG7nv3s6O5meCw9QWEyLt6OaKRAMFo0";
    const HUB_ID: &str = "node_38phrs88j1p40fz73ewyzqpehv";
    const VERSION_FIELD: &str = "version";
    const MANAGED_FIELD: &str = "managed";
    const HUB_FIELD: &str = "hub";

    fn private_dir() -> TempDir {
        let directory = TempDir::new().unwrap();
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(PRIVATE_MODE)).unwrap();
        directory
    }

    fn store(directory: &Path) -> LimitsStore {
        LimitsStore::open(&directory.canonicalize().unwrap()).unwrap()
    }

    /// Runs the hook a rewrite of the `caudra.toml` in `directory` from
    /// `original` runs first, with `directory` as the state.
    fn keep(directory: &Path, original: &str) -> Result<(), String> {
        let state_dir = StateDir::from_path(directory.to_path_buf());
        keep_before_rewrite(&state_dir, &directory.join(CONFIG), original)
    }

    fn legacy() -> LinkLimits {
        LinkLimits {
            roots: Some(vec![PathBuf::from(ROOT)]),
            allow_new_sessions: Some(false),
            max_permission_mode: Some(PermissionMode::Ask),
            services: Some([LinkService::Terminal].into()),
        }
    }

    fn read(text: &str) -> Option<LinkLimits> {
        legacy_limits(Path::new(CONFIG), text).unwrap()
    }

    fn hub_limits(hub: &str, tenure: &str) -> HubLimits {
        HubLimits {
            hub: hub.to_owned(),
            tenure: tenure.to_owned(),
            limits: LinkLimits {
                max_permission_mode: Some(PermissionMode::Yolo),
                ..LinkLimits::default()
            },
        }
    }

    #[test]
    fn a_config_from_before_the_move_gives_up_its_limits() {
        assert_eq!(read(LEGACY), Some(legacy()));
    }

    #[test_case("version = 9\n[link]\nroots = [\"/srv\"]\n" ; "already_moved")]
    #[test_case("version = 8\n[link]\nauto_local = false\n" ; "no_limits")]
    #[test_case("version = 8\n" ; "no_link_table")]
    fn a_rewrite_of_a_config_without_old_limits_leaves_the_store_alone(text: &str) {
        let directory = private_dir();

        assert_eq!(keep(directory.path(), text), Ok(()));
        assert!(!directory.path().join(LIMITS_FILE).exists());
    }

    #[test_case("version = 8\n[link]\nservices = [\"shell\"]\n" ; "unknown_service")]
    #[test_case("version = 8\n[link]\nroots = [\"projects\"]\n" ; "relative_root")]
    #[test_case(UNSET_REFERENCE ; "unset_reference")]
    fn old_limits_that_do_not_read_move_nothing(text: &str) {
        assert!(legacy_limits(Path::new(CONFIG), text).is_err());
    }

    #[test]
    fn an_unversioned_config_is_from_before_the_move() {
        assert!(read("[link]\nallow_new_sessions = true\n").is_some());
    }

    #[test]
    fn old_limits_read_as_their_references_expand() {
        let directory = private_dir();
        fs::write(directory.path().join(ENV_FILE), REFERENCED_VALUES).unwrap();

        let limits = legacy_limits(&directory.path().join(CONFIG), REFERENCED)
            .unwrap()
            .unwrap();

        assert_eq!(limits.roots, Some(vec![PathBuf::from(REFERENCED_ROOT)]));
        assert_eq!(limits.max_permission_mode, Some(PermissionMode::Ask));
    }

    #[test]
    fn a_rewrite_goes_ahead_only_once_the_store_holds_the_old_limits() {
        let directory = private_dir();
        let state = directory.path().join(STATE);
        fs::create_dir(&state).unwrap();
        fs::set_permissions(&state, fs::Permissions::from_mode(READ_ONLY_MODE)).unwrap();

        let refused = keep(&state, LEGACY);
        fs::set_permissions(&state, fs::Permissions::from_mode(PRIVATE_MODE)).unwrap();
        let kept = keep(&state, LEGACY);

        assert!(refused.is_err(), "{refused:?}");
        assert_eq!(kept, Ok(()));
        let stored = store(&state).load().unwrap();
        assert_eq!(stored.own, legacy());
        assert_eq!(stored.managed, None);
    }

    #[test]
    fn moving_saves_each_root_resolved() {
        let directory = private_dir();
        let target = directory.path().join(TARGET);
        fs::create_dir(&target).unwrap();
        fs::create_dir(directory.path().join(OTHER_TARGET)).unwrap();
        let link = directory.path().join(LINK);
        symlink(&target, &link).unwrap();

        keep(
            directory.path(),
            &format!("version = 8\n[link]\nroots = [\"{}\"]\n", link.display()),
        )
        .unwrap();
        fs::remove_file(&link).unwrap();
        symlink(directory.path().join(OTHER_TARGET), &link).unwrap();

        assert_eq!(
            store(directory.path()).load().unwrap().own.roots,
            Some(vec![target.canonicalize().unwrap()])
        );
    }

    #[test]
    fn a_missing_store_holds_nothing_at_revision_zero() {
        let directory = private_dir();

        let stored = store(directory.path()).load().unwrap();

        assert_eq!(stored.revision, 0);
        assert_eq!(
            stored.in_force(Some((HUB, TENURE))),
            (&LinkLimits::default(), LimitsSource::Own)
        );
        assert!(!directory.path().join(LIMITS_FILE).exists());
    }

    #[test_case(Some((HUB, TENURE)), LimitsSource::Managed ; "its_hub_manages")]
    #[test_case(Some((OTHER_HUB, TENURE)), LimitsSource::Own ; "another_hub_manages")]
    #[test_case(Some((HUB, LATER_TENURE)), LimitsSource::Own ; "its_hub_manages_again_later")]
    #[test_case(None, LimitsSource::Own ; "no_hub_manages")]
    fn the_managing_hubs_limits_hold_only_while_its_tenure_lasts(
        managing: Option<(&str, &str)>,
        expected: LimitsSource,
    ) {
        let directory = private_dir();
        let store = store(directory.path());
        store.set_own(None, legacy()).unwrap();
        let stored = store.set_managed(None, hub_limits(HUB, TENURE)).unwrap();

        let (limits, source) = stored.in_force(managing);

        assert_eq!(source, expected);
        let want = match expected {
            LimitsSource::Managed => hub_limits(HUB, TENURE).limits,
            LimitsSource::Own => legacy(),
        };
        assert_eq!(limits, &want);
    }

    #[test]
    fn a_v1_store_names_its_managing_hub_by_its_node_id() {
        let directory = private_dir();
        let store = store(directory.path());
        store
            .set_managed(None, hub_limits(LEGACY_HUB, TENURE))
            .unwrap();
        let mut file: serde_json::Value =
            serde_json::from_slice(&fs::read(store.path()).unwrap()).unwrap();
        file[VERSION_FIELD] = PRE_NODE_ID_LIMITS_VERSION.into();
        fs::write(store.path(), serde_json::to_vec(&file).unwrap()).unwrap();

        let read = store.load().unwrap();
        store.set_own(None, legacy()).unwrap();
        let saved: serde_json::Value =
            serde_json::from_slice(&fs::read(store.path()).unwrap()).unwrap();

        assert_eq!(
            read.in_force(Some((HUB_ID, TENURE))).1,
            LimitsSource::Managed
        );
        assert_eq!(saved[VERSION_FIELD], LIMITS_VERSION);
        assert_eq!(saved[MANAGED_FIELD][HUB_FIELD], HUB_ID);
    }

    #[test]
    fn a_write_against_a_stale_revision_is_refused() {
        let directory = private_dir();
        let store = store(directory.path());
        let read = store.load().unwrap().revision;
        store.set_own(Some(read), legacy()).unwrap();

        let refused = store.set_managed(Some(read), hub_limits(HUB, TENURE));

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

        let refused = store(directory.path()).set_own(None, limits);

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

    #[test]
    fn clearing_a_key_names_it_as_changed() {
        let cleared = LinkLimits {
            services: None,
            ..legacy()
        };

        assert_eq!(
            legacy().changed_keys(&cleared).collect::<Vec<_>>(),
            ["services"]
        );
    }
}
