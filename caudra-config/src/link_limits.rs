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
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use caudra_storage::StateDir;
use caudra_storage::private_file::{PrivateFile, PrivateFileError};
use caudra_storage::sessions::PermissionMode;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use toml::de::{DeTable, Deserializer as TomlDeserializer};

use crate::config_version::{CONFIG_VERSION_KEY, FIRST_VERSION};
use crate::global_config_path;
use crate::interpolation::{self, Lookup};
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
    /// The hash of the limits an older global `caudra.toml` set under
    /// `[link]` that `own` took up, so the file's upgrade retires only
    /// limits the store holds.
    pub adopted: Option<String>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    adopted: Option<String>,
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
    #[error("the link limits under [link] in caudra.toml do not read, so none moved: {0}")]
    Legacy(String),
    #[error(
        "caudra.toml sets link limits under [link] that {LIMITS_FILE} does not hold yet, so hubs reach nothing here. Start Caudra again or run caudra config migrate to move them"
    )]
    NotMoved,
}

/// The store of the node whose state's persistent root is `root`.
pub struct LimitsStore {
    file: PrivateFile,
    /// The global `caudra.toml` whose limits under `[link]`, from before
    /// [`LIMITS_MOVED_IN`], the store must hold before it is read.
    config: Option<PathBuf>,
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
    /// The limits in force while the hub whose key has the fingerprint in
    /// `managing` manages the node under the tenure beside it, or no hub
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
    /// Reads only once the store holds the limits the global `caudra.toml`
    /// of this machine still sets under `[link]`.
    pub fn open(root: &Path) -> Result<Self, LimitsError> {
        Self::with_config(root, global_config_path())
    }

    /// As [`Self::open`], with `config` as the global `caudra.toml`, or
    /// none.
    pub fn with_config(root: &Path, config: Option<PathBuf>) -> Result<Self, LimitsError> {
        Ok(Self {
            file: PrivateFile::new(root.join(LIMITS_FILE), FILE_LIMIT)?,
            config,
        })
    }

    pub fn path(&self) -> &Path {
        self.file.path()
    }

    /// Fails with [`LimitsError::NotMoved`] while the global `caudra.toml`
    /// sets limits under `[link]` that the store does not hold, since
    /// reading it then would drop them.
    pub fn load(&self) -> Result<StoredLimits, LimitsError> {
        let stored = decode(self.file.load()?.data.as_deref())?;
        match &self.config {
            Some(config) if !holds_legacy(&stored, config)? => Err(LimitsError::NotMoved),
            _ => Ok(stored),
        }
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
    if file.version != LIMITS_VERSION {
        return Err(LimitsError::Version(file.version));
    }
    Ok(StoredLimits {
        revision: file.revision,
        own: file.own,
        managed: file.managed,
        adopted: file.adopted,
    })
}

fn encode(stored: &StoredLimits) -> Vec<u8> {
    let file = LimitsFile {
        version: LIMITS_VERSION,
        revision: stored.revision,
        own: stored.own.clone(),
        managed: stored.managed.clone(),
        adopted: stored.adopted.clone(),
    };
    serde_json::to_vec_pretty(&file).unwrap_or_default()
}

/// Whether `stored` holds the limits the global `caudra.toml` at `config`
/// sets under `[link]`, true when it sets none.
fn holds_legacy(stored: &StoredLimits, config: &Path) -> Result<bool, LimitsError> {
    let Some(text) = read_config(config)? else {
        return Ok(true);
    };
    Ok(
        legacy_source(&text)
            .is_none_or(|source| stored.adopted.as_deref() == Some(source.as_str())),
    )
}

fn read_config(config: &Path) -> Result<Option<String>, LimitsError> {
    match fs::read_to_string(config) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// The hash of the limits `text`, a global `caudra.toml` in a format from
/// before [`LIMITS_MOVED_IN`], sets under `[link]`, as written. `None` when
/// it sets none of them, is newer, or does not parse.
fn legacy_source(text: &str) -> Option<String> {
    let document: toml::Table = text.parse().ok()?;
    let declared = match document.get(CONFIG_VERSION_KEY) {
        Some(version) => version.as_integer()?,
        None => i64::from(FIRST_VERSION),
    };
    if declared >= i64::from(LIMITS_MOVED_IN) {
        return None;
    }
    let link = document.get(LINK_TABLE)?.as_table()?;
    let written: toml::Table = KEYS
        .iter()
        .filter_map(|key| Some(((*key).to_owned(), link.get(*key)?.clone())))
        .collect();
    if written.is_empty() {
        return None;
    }
    let digest = Sha256::digest(written.to_string().as_bytes());
    Some(digest.iter().fold(String::new(), |mut hex, byte| {
        let _ = write!(hex, "{byte:02x}");
        hex
    }))
}

/// The limits `text`, the global `caudra.toml` at `config`, sets under
/// `[link]` in a format from before [`LIMITS_MOVED_IN`], as that format's
/// loader read them: each reference expanded and each value checked, with
/// [`legacy_source`]. `None` when it sets none. Fails on a value the old
/// loader refused, so nothing moves.
fn legacy_limits(config: &Path, text: &str) -> Result<Option<(LinkLimits, String)>, LimitsError> {
    let Some(source) = legacy_source(text) else {
        return Ok(None);
    };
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
    Ok(Some((limits, source)))
}

/// Makes the store of the state whose persistent root is `root` hold the
/// limits `text`, the global `caudra.toml` at `config`, sets under `[link]`,
/// each root resolved, unless it holds them already. True when it wrote
/// them.
fn adopt_text(config: &Path, text: &str, root: &Path) -> Result<bool, LimitsError> {
    let Some((limits, source)) = legacy_limits(config, text)? else {
        return Ok(false);
    };
    let own = limits.canonical();
    let root = root.canonicalize().map_err(PrivateFileError::from)?;
    let mut wrote = false;
    LimitsStore::with_config(&root, None)?.update(None, |stored| {
        wrote = stored.adopted.as_deref() != Some(source.as_str());
        if wrote {
            stored.own = own.clone();
            stored.adopted = Some(source.clone());
        }
        wrote
    })?;
    Ok(wrote)
}

/// Moves the limits that `[link]` of the global `caudra.toml` at `config`
/// still sets into the store of the state whose persistent root is `root`,
/// so it holds them while an upgrade of the file waits. Takes them up again
/// whenever the file sets others. True when it moved them.
pub fn adopt_legacy(config: &Path, root: &Path) -> Result<bool, LimitsError> {
    match read_config(config)? {
        Some(text) => adopt_text(config, &text, root),
        None => Ok(false),
    }
}

/// Run before a rewrite of the global `caudra.toml` at `config` from
/// `original` retires its limits under `[link]`: makes the store of
/// `state_dir` hold exactly those. Fails, and the rewrite with it, when they
/// do not read or the store cannot take them, so they stay in the file.
pub fn keep_before_rewrite(
    state_dir: &StateDir,
    config: &Path,
    original: &str,
) -> Result<(), String> {
    adopt_text(config, original, state_dir.persistent_path())
        .map(drop)
        .map_err(|error| error.to_string())
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::{Path, PathBuf};

    use caudra_storage::sessions::PermissionMode;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        HubLimits, LIMITS_FILE, LimitsError, LimitsSource, LimitsStore, LinkLimits, adopt_legacy,
        keep_before_rewrite, legacy_limits,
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
    const TIGHTER: &str = "version = 8\n[link]\nauto_local = false\nroots = [\"/srv/projects\"]\nallow_new_sessions = false\nmax_permission_mode = \"ask\"\nservices = []\n";
    const ELSEWHERE_EDITED: &str = "version = 8\ntheme = \"light\"\n[link]\nauto_local = false\nroots = [\"/srv/projects\"]\nallow_new_sessions = false\nmax_permission_mode = \"ask\"\nservices = [\"terminal\"]\n";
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

    fn private_dir() -> TempDir {
        let directory = TempDir::new().unwrap();
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(PRIVATE_MODE)).unwrap();
        directory
    }

    fn store(directory: &TempDir) -> LimitsStore {
        LimitsStore::with_config(&directory.path().canonicalize().unwrap(), None).unwrap()
    }

    /// The store of `directory`, read only while it holds what the
    /// `caudra.toml` in it sets under `[link]`.
    fn guarded(directory: &TempDir) -> LimitsStore {
        LimitsStore::with_config(
            &directory.path().canonicalize().unwrap(),
            Some(directory.path().join(CONFIG)),
        )
        .unwrap()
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
        legacy_limits(Path::new(CONFIG), text)
            .unwrap()
            .map(|(limits, _)| limits)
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
    fn a_config_without_old_limits_gives_up_none(text: &str) {
        assert_eq!(read(text), None);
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

        let (limits, _) = legacy_limits(&directory.path().join(CONFIG), REFERENCED)
            .unwrap()
            .unwrap();

        assert_eq!(limits.roots, Some(vec![PathBuf::from(REFERENCED_ROOT)]));
        assert_eq!(limits.max_permission_mode, Some(PermissionMode::Ask));
    }

    #[test]
    fn adopting_moves_the_old_limits_into_a_new_store_once() {
        let directory = private_dir();
        let config = directory.path().join(CONFIG);
        fs::write(&config, LEGACY).unwrap();

        assert!(adopt_legacy(&config, directory.path()).unwrap());
        assert!(!adopt_legacy(&config, directory.path()).unwrap());

        let stored = guarded(&directory).load().unwrap();
        assert_eq!(stored.own, legacy());
        assert_eq!(stored.revision, 1);
        assert_eq!(stored.managed, None);
    }

    #[test]
    fn changed_old_limits_are_taken_up_again() {
        let directory = private_dir();
        let config = directory.path().join(CONFIG);
        fs::write(&config, LEGACY).unwrap();
        adopt_legacy(&config, directory.path()).unwrap();
        fs::write(&config, TIGHTER).unwrap();
        assert!(matches!(
            guarded(&directory).load(),
            Err(LimitsError::NotMoved)
        ));

        assert!(adopt_legacy(&config, directory.path()).unwrap());

        assert_eq!(
            guarded(&directory).load().unwrap().own.services,
            Some([].into())
        );
    }

    #[test]
    fn a_change_elsewhere_in_the_file_keeps_the_own_limits() {
        let directory = private_dir();
        let config = directory.path().join(CONFIG);
        fs::write(&config, LEGACY).unwrap();
        adopt_legacy(&config, directory.path()).unwrap();
        store(&directory)
            .set_own(None, LinkLimits::default())
            .unwrap();
        fs::write(&config, ELSEWHERE_EDITED).unwrap();

        assert!(!adopt_legacy(&config, directory.path()).unwrap());
        assert_eq!(
            guarded(&directory).load().unwrap().own,
            LinkLimits::default()
        );
    }

    #[test]
    fn a_store_without_the_old_limits_does_not_read() {
        let directory = private_dir();
        fs::write(directory.path().join(CONFIG), LEGACY).unwrap();

        assert!(matches!(
            guarded(&directory).load(),
            Err(LimitsError::NotMoved)
        ));
    }

    #[test]
    fn a_rewrite_goes_ahead_only_once_the_store_holds_the_old_limits() {
        let directory = private_dir();
        let state = directory.path().join(STATE);
        fs::create_dir(&state).unwrap();
        fs::set_permissions(&state, fs::Permissions::from_mode(READ_ONLY_MODE)).unwrap();
        let config = directory.path().join(CONFIG);
        fs::write(&config, LEGACY).unwrap();
        let state_dir = caudra_storage::StateDir::from_path(state.clone());

        let refused = keep_before_rewrite(&state_dir, &config, LEGACY);
        fs::set_permissions(&state, fs::Permissions::from_mode(PRIVATE_MODE)).unwrap();
        let kept = keep_before_rewrite(&state_dir, &config, LEGACY);

        assert!(refused.is_err(), "{refused:?}");
        assert_eq!(kept, Ok(()));
        let stored = LimitsStore::with_config(&state.canonicalize().unwrap(), Some(config))
            .unwrap()
            .load()
            .unwrap();
        assert_eq!(stored.own, legacy());
    }

    #[test]
    fn adopting_saves_each_root_resolved() {
        let directory = private_dir();
        let target = directory.path().join(TARGET);
        fs::create_dir(&target).unwrap();
        fs::create_dir(directory.path().join(OTHER_TARGET)).unwrap();
        let link = directory.path().join(LINK);
        symlink(&target, &link).unwrap();
        let config = directory.path().join(CONFIG);
        fs::write(
            &config,
            format!("version = 8\n[link]\nroots = [\"{}\"]\n", link.display()),
        )
        .unwrap();

        adopt_legacy(&config, directory.path()).unwrap();
        fs::remove_file(&link).unwrap();
        symlink(directory.path().join(OTHER_TARGET), &link).unwrap();

        assert_eq!(
            store(&directory).load().unwrap().own.roots,
            Some(vec![target.canonicalize().unwrap()])
        );
    }

    #[test]
    fn adopting_never_replaces_a_store_that_holds_the_same_limits() {
        let directory = private_dir();
        let config = directory.path().join(CONFIG);
        fs::write(&config, LEGACY).unwrap();
        adopt_legacy(&config, directory.path()).unwrap();
        let revision = store(&directory).load().unwrap().revision;

        assert!(!adopt_legacy(&config, directory.path()).unwrap());
        assert_eq!(store(&directory).load().unwrap().revision, revision);
    }

    #[test]
    fn a_missing_store_holds_nothing_at_revision_zero() {
        let directory = private_dir();

        let stored = store(&directory).load().unwrap();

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
        let store = store(&directory);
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
    fn a_write_against_a_stale_revision_is_refused() {
        let directory = private_dir();
        let store = store(&directory);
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
