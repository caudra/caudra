//! The shell variables and secrets the hub keeps to lend the nodes it
//! manages, in `serve/lent-env.json`, and the entry the hub's own shell
//! commands use for each name. A secret's value lives only in an owner-only
//! file `serve/lent-env/<file>` of its own, never in the JSON. Each value
//! goes to a new file, which the JSON names once it is saved, so the JSON
//! never names a missing or half-written file, and the file it named before
//! goes after. Each entry of the hub's own `[agent.shell_env] set` joins the
//! list as it is read, as `config:<NAME>` whether a literal, a reference or a
//! remembered secret, and changes only through the hub's own env API. A name
//! `hub_uses` does not name keeps the hub's own `set` value.
//!
//! A lent variable's digest is the hub's keyed MAC of its name, how a node
//! shows it, and its literal value or reference text. A secret's covers the
//! revision of its file, the SHA-256 the private file already keeps, so the
//! digest moves when it is replaced without the secret being read to list it.
//! A remembered secret's covers its value, as its reference never changes.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::{Duration, SystemTime};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use caudra_agent::lent_env::{
    HubChoice, LentEntry, LentEnvSource, LentKind, LentVariables, install_lent_env,
};
use caudra_agent::secrets::SecretValue;
use caudra_agent::secrets::scope::remembered_names;
use caudra_config::global_config_path;
use caudra_config::interpolation::{Lookup, expand_str, holds_reference, is_whole_reference};
use caudra_config::shell_env::GlobalShellEnvFile;
use caudra_link::LinkError;
use caudra_link::control::{HubVariable, HubVariableKind};
use caudra_storage::StateDir;
use caudra_storage::id::LentVariableId;
use caudra_storage::private_file::{FileRevision, PrivateFile, PrivateFileError};
use serde::{Deserialize, Serialize};
use workcell_tool_contract::shell_env::MAX_SET_VALUE_BYTES;

use super::hub_leases::HubLeases;
use crate::auth::Auth;
use crate::instance::SERVE_DIRECTORY;

/// The first version of the file.
pub(crate) const LENT_ENV_VERSION: u32 = 1;
const LENT_ENV_FILE: &str = "lent-env.json";
const LENT_ENV_FILE_NAME: &str = "serve/lent-env.json";
const SECRETS_DIRECTORY: &str = "lent-env";
const LENT_ENV_LIMIT: usize = 1024 * 1024;
/// The most entries the hub keeps of its own, besides its config's.
pub(crate) const MAX_ENTRIES: usize = 256;
pub(crate) const CONFIG_PREFIX: &str = "config:";
/// How old a secret file no entry names is before it is taken for one a
/// save that never finished left, far past the time a save takes.
const ORPHAN_AGE: Duration = Duration::from_secs(10 * 60);
const LOCK_SUFFIX: &str = ".lock";
/// Why the hub lends no value for an entry now: its reference reads
/// nothing on the hub, its secret file is gone, or its value holds a NUL.
pub(crate) const UNRESOLVED_KIND: &str = "unresolved";
pub(crate) const MISSING_KIND: &str = "missing_value";
pub(crate) const INVALID_VALUE_KIND: &str = "invalid_value";
/// What the hub's keyed digest of a lent variable is for, so it matches no
/// other digest the hub makes with its secret.
const DIGEST_PURPOSE: &str = "hub-env-variable";
const VARIABLE_MARK: u8 = b'v';
const SECRET_MARK: u8 = b's';

static HUB_SIDE: RwLock<Option<Arc<LentEnvStore>>> = RwLock::new(None);
static NODE_SIDE: RwLock<Option<Arc<HubLeases>>> = RwLock::new(None);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EntryKind {
    Variable,
    Secret,
}

/// One entry as the file keeps it: a variable's literal value or reference
/// text, never a secret's value.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StoredEntry {
    pub id: String,
    pub label: String,
    pub name: String,
    pub kind: EntryKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// The file a secret's value lives in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// Unix milliseconds.
    pub updated_at: u64,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Stored {
    version: u32,
    pub revision: u64,
    pub entries: Vec<StoredEntry>,
    /// The entry the hub's own shell commands use for each name, `None`
    /// for none at all.
    #[serde(default)]
    pub hub_uses: BTreeMap<String, Option<String>>,
}

/// Where an entry's value comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Source {
    Literal(String),
    /// An `{env:}` or `{file:}` reference read on the hub for each lease.
    Reference(String),
    /// One of the hub's own secrets, in the file it names.
    Secret(Option<String>),
    /// A remembered secret of the hub's config, by the reference to its file.
    Remembered(String),
}

#[derive(Debug, Clone)]
pub(crate) struct Entry {
    pub id: String,
    pub name: String,
    pub label: String,
    pub source: Source,
    pub updated_at: Option<u64>,
}

impl Entry {
    pub(crate) fn kind(&self) -> EntryKind {
        match self.source {
            Source::Literal(_) | Source::Reference(_) => EntryKind::Variable,
            Source::Secret(_) | Source::Remembered(_) => EntryKind::Secret,
        }
    }

    /// How a node shows it: a literal stays readable, and every other value,
    /// one a reference reads or text with a reference in it included, is
    /// hidden.
    pub(crate) fn wire_kind(&self) -> HubVariableKind {
        match self.source {
            Source::Literal(_) => HubVariableKind::Variable,
            _ => HubVariableKind::Secret,
        }
    }

    pub(crate) fn config_backed(&self) -> bool {
        is_config_id(&self.id)
    }

    /// The reference text a whole-reference variable shows, never text
    /// that mixes a literal part in.
    pub(crate) fn reference(&self) -> Option<&str> {
        match &self.source {
            Source::Reference(text) if is_whole_reference(text) => Some(text),
            _ => None,
        }
    }

    pub(crate) fn literal(&self) -> Option<&str> {
        match &self.source {
            Source::Literal(value) => Some(value),
            _ => None,
        }
    }

    fn lent_entry(&self) -> LentEntry {
        LentEntry {
            name: self.name.clone(),
            id: self.id.clone(),
            label: self.label.clone(),
            kind: match self.wire_kind() {
                HubVariableKind::Variable => LentKind::Variable,
                HubVariableKind::Secret => LentKind::Secret,
            },
        }
    }
}

impl From<StoredEntry> for Entry {
    fn from(stored: StoredEntry) -> Self {
        let source = match (stored.kind, stored.value) {
            (EntryKind::Variable, Some(value)) if holds_reference(&value) => {
                Source::Reference(value)
            }
            (EntryKind::Variable, value) => Source::Literal(value.unwrap_or_default()),
            (EntryKind::Secret, _) => Source::Secret(stored.file),
        };
        Self {
            id: stored.id,
            name: stored.name,
            label: stored.label,
            source,
            updated_at: Some(stored.updated_at),
        }
    }
}

/// Whether `id` names an entry of the hub's own config.
pub(crate) fn is_config_id(id: &str) -> bool {
    id.starts_with(CONFIG_PREFIX)
}

/// The id of the hub's own config entry for `name`, one per name whatever
/// its kind, so a name keeps its holders when it turns into a secret.
pub(crate) fn config_id(name: &str) -> String {
    format!("{CONFIG_PREFIX}{name}")
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum LentEnvError {
    #[error(transparent)]
    File(#[from] PrivateFileError),
    #[error("{LENT_ENV_FILE_NAME} is not a lent environment file this server reads")]
    Corrupt,
    #[error("{LENT_ENV_FILE_NAME} is version {0}, which this server does not read")]
    Version(u32),
    #[error("the lent environment changed since it was read")]
    Stale,
}

/// The hub's entries and choices at one read, its config's joined in.
pub(crate) struct LentEnv {
    pub revision: u64,
    pub entries: Vec<Entry>,
    pub hub_uses: BTreeMap<String, Option<String>>,
    /// The hub's `pass` patterns, which forward its own host variables and
    /// never leave it.
    pub pass: Vec<String>,
    /// The names the hub's config sets.
    configured: BTreeSet<String>,
    config: Option<PathBuf>,
    secrets: PathBuf,
}

impl LentEnv {
    pub(crate) fn entry(&self, id: &str) -> Option<&Entry> {
        self.entries.iter().find(|entry| entry.id == id)
    }

    pub(crate) fn configures(&self, name: &str) -> bool {
        self.configured.contains(name)
    }

    /// The value `entry` lends now, each reference read again on the hub
    /// and each secret from its file, or the kind of why there is none.
    pub(crate) fn resolve(&self, entry: &Entry) -> Result<String, &'static str> {
        let value = match &entry.source {
            Source::Literal(value) => value.clone(),
            Source::Reference(text) | Source::Remembered(text) => {
                let config = self.config.as_deref().ok_or(UNRESOLVED_KIND)?;
                expand_str(text, Lookup::Global(config)).map_err(|_| UNRESOLVED_KIND)?
            }
            Source::Secret(file) => {
                let data = file
                    .as_deref()
                    .ok_or(LentEnvError::Corrupt)
                    .and_then(|file| secret_file(&self.secrets, file))
                    .and_then(|file| Ok(file.load()?))
                    .ok()
                    .and_then(|snapshot| snapshot.data)
                    .ok_or(MISSING_KIND)?;
                String::from_utf8(data).map_err(|_| INVALID_VALUE_KIND)?
            }
        };
        if value.contains('\0') {
            return Err(INVALID_VALUE_KIND);
        }
        Ok(value)
    }

    /// The hub's keyed digest of `entry` as it stands, which moves with each
    /// change to its name, how a node shows it, or its value or reference.
    pub(crate) fn digest(&self, auth: &Auth, entry: &Entry) -> String {
        let payload = match &entry.source {
            Source::Literal(text) | Source::Reference(text) => text.as_bytes().to_vec(),
            Source::Remembered(text) => [text.as_str(), &self.resolve(entry).unwrap_or_default()]
                .concat()
                .into_bytes(),
            Source::Secret(file) => match file
                .as_deref()
                .ok_or(LentEnvError::Corrupt)
                .and_then(|file| secret_file(&self.secrets, file))
                .and_then(|file| Ok(file.load()?))
                .map(|snapshot| snapshot.revision)
            {
                Ok(FileRevision::Present(revision)) => revision.to_vec(),
                Ok(FileRevision::Missing) | Err(_) => Vec::new(),
            },
        };
        let mark = match entry.wire_kind() {
            HubVariableKind::Variable => VARIABLE_MARK,
            HubVariableKind::Secret => SECRET_MARK,
        };
        let name_len = (entry.name.len() as u64).to_be_bytes();
        let message = [&name_len[..], entry.name.as_bytes(), &[mark], &payload].concat();
        URL_SAFE_NO_PAD.encode(auth.keyed_digest(DIGEST_PURPOSE, &message))
    }

    /// What a node is told of each of `ids` the hub still keeps, without a
    /// value.
    pub(crate) fn wire(&self, auth: &Auth, ids: &[String]) -> Vec<HubVariable> {
        ids.iter()
            .filter_map(|id| self.entry(id))
            .map(|entry| HubVariable {
                id: entry.id.clone(),
                name: entry.name.clone(),
                label: entry.label.clone(),
                kind: entry.wire_kind(),
                digest: self.digest(auth, entry),
            })
            .collect()
    }

    /// The hub's choice for each name its `hub_uses` names: the value of an
    /// entry of its own, nothing for its config's, and the config's value
    /// skipped when it names no entry it keeps, with each chosen entry that
    /// has no value now.
    pub(crate) fn choices(&self) -> (BTreeMap<String, HubChoice>, BTreeSet<Unresolved>) {
        let mut choices = BTreeMap::new();
        let mut unresolved = BTreeSet::new();
        for (name, chosen) in &self.hub_uses {
            let entry = chosen
                .as_deref()
                .and_then(|id| self.entry(id))
                .filter(|entry| entry.name == *name);
            match entry {
                Some(entry) if entry.config_backed() => {}
                Some(entry) => match self.resolve(entry) {
                    Ok(value) => {
                        choices.insert(
                            name.clone(),
                            HubChoice::Use {
                                entry: entry.lent_entry(),
                                value: SecretValue::new(value),
                            },
                        );
                    }
                    Err(code) => {
                        unresolved.insert(Unresolved {
                            name: name.clone(),
                            id: entry.id.clone(),
                            code,
                        });
                        choices.insert(name.clone(), HubChoice::Skip);
                    }
                },
                None if self.configures(name) => {
                    choices.insert(name.clone(), HubChoice::Skip);
                }
                None => {}
            }
        }
        (choices, unresolved)
    }
}

/// A name the hub's shell commands get no value for, as the entry it uses
/// has none now.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Unresolved {
    name: String,
    id: String,
    code: &'static str,
}

/// What a file held when read, by length, modification time and, where
/// there is one, inode, which each save by rename moves on. `None` for a
/// missing file.
type FileStamp = Option<(u64, SystemTime, u64)>;

fn stamp(path: &Path) -> FileStamp {
    let metadata = fs::metadata(path).ok()?;
    #[cfg(unix)]
    let inode = MetadataExt::ino(&metadata);
    #[cfg(not(unix))]
    let inode = 0;
    Some((metadata.len(), metadata.modified().ok()?, inode))
}

/// The store and config as the hub's own shell commands last read them,
/// kept while neither file changed, and the unresolved choices already
/// warned of.
#[derive(Default)]
struct Choosing {
    stamps: Option<(FileStamp, FileStamp)>,
    /// `None` while the store makes no choice.
    env: Option<Arc<LentEnv>>,
    warned: BTreeSet<Unresolved>,
}

/// The secret file named `name`, for a name the hub minted only.
fn secret_file(secrets: &Path, name: &str) -> Result<PrivateFile, LentEnvError> {
    let name: LentVariableId = name.parse().map_err(|_| LentEnvError::Corrupt)?;
    Ok(PrivateFile::new(
        secrets.join(name.to_string()),
        MAX_SET_VALUE_BYTES,
    )?)
}

pub(crate) struct LentEnvStore {
    file: PrivateFile,
    secrets: PathBuf,
    config: Option<PathBuf>,
    state_dir: StateDir,
    writing: Mutex<()>,
    choosing: Mutex<Choosing>,
}

impl LentEnvStore {
    pub(crate) fn open(serve_directory: &Path, state_dir: StateDir) -> Result<Self, LinkError> {
        Ok(Self {
            file: PrivateFile::new(serve_directory.join(LENT_ENV_FILE), LENT_ENV_LIMIT)?,
            secrets: serve_directory.join(SECRETS_DIRECTORY),
            config: global_config_path(),
            state_dir,
            writing: Mutex::default(),
            choosing: Mutex::default(),
        })
    }

    fn writing(&self) -> MutexGuard<'_, ()> {
        self.writing.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The entries and choices as they stand, with the hub's config's.
    pub(crate) fn read(&self) -> Result<LentEnv, LentEnvError> {
        Ok(self.joined(self.stored()?))
    }

    /// The hub's choices for its own shell commands, which every shell
    /// command on this machine asks for: a stat of each file while neither
    /// changed, the store and config parsed again once one did, and only the
    /// chosen values read each time. An unresolved choice is warned of once
    /// until it changes.
    fn choices(&self) -> Result<BTreeMap<String, HubChoice>, LentEnvError> {
        let store = stamp(self.file.path());
        if store.is_none() {
            return Ok(BTreeMap::new());
        }
        let stamps = (store, self.config.as_deref().and_then(stamp));
        let mut choosing = self.choosing.lock().unwrap_or_else(PoisonError::into_inner);
        if choosing.stamps != Some(stamps) {
            let stored = self.stored()?;
            choosing.env = (!stored.hub_uses.is_empty()).then(|| Arc::new(self.joined(stored)));
            choosing.stamps = Some(stamps);
        }
        let Some(env) = choosing.env.clone() else {
            choosing.warned.clear();
            return Ok(BTreeMap::new());
        };
        let (choices, unresolved) = env.choices();
        for missing in unresolved.difference(&choosing.warned) {
            tracing::warn!(name = %missing.name, id = %missing.id, code = missing.code, "the hub's shell commands get no value for a name, as the entry it uses has none now");
        }
        choosing.warned = unresolved;
        Ok(choices)
    }

    fn stored(&self) -> Result<Stored, LentEnvError> {
        decode(self.file.load()?.data.as_deref())
    }

    fn joined(&self, stored: Stored) -> LentEnv {
        let mut entries = Vec::new();
        let mut configured = BTreeSet::new();
        let mut pass = Vec::new();
        match self.config.as_deref().map(GlobalShellEnvFile::load) {
            Some(Ok(file)) => {
                let remembered = remembered_names(&self.state_dir, file.set());
                for (name, value) in file.set() {
                    configured.insert(name.clone());
                    let source = if remembered.contains(name) {
                        Source::Remembered(value.clone())
                    } else if holds_reference(value) {
                        Source::Reference(value.clone())
                    } else {
                        Source::Literal(value.clone())
                    };
                    entries.push(Entry {
                        id: config_id(name),
                        name: name.clone(),
                        label: name.clone(),
                        source,
                        updated_at: None,
                    });
                }
                pass = file.pass().to_vec();
            }
            Some(Err(error)) => {
                tracing::warn!(%error, "lent none of the hub's own config entries: its caudra.toml did not load");
            }
            None => {}
        }
        entries.extend(stored.entries.into_iter().map(Entry::from));
        LentEnv {
            revision: stored.revision,
            entries,
            hub_uses: stored.hub_uses,
            pass,
            configured,
            config: self.config.clone(),
            secrets: self.secrets.clone(),
        }
    }

    /// Saves what `change` makes of the file while it is still at
    /// `expected`, answering the revision saved.
    pub(crate) fn save<E: From<LentEnvError>>(
        &self,
        expected: u64,
        mut change: impl FnMut(&mut Stored) -> Result<(), E>,
    ) -> Result<u64, E> {
        let _writing = self.writing();
        loop {
            let snapshot = self.file.load().map_err(LentEnvError::from)?;
            let mut stored = decode(snapshot.data.as_deref())?;
            if stored.revision != expected {
                return Err(LentEnvError::Stale.into());
            }
            change(&mut stored)?;
            stored.revision += 1;
            let bytes = serde_json::to_vec(&stored).map_err(|_| LentEnvError::Corrupt)?;
            match self.file.compare_exchange(&snapshot.revision, Some(&bytes)) {
                Ok(_) => return Ok(stored.revision),
                Err(PrivateFileError::Conflict) => {}
                Err(error) => return Err(LentEnvError::from(error).into()),
            }
        }
    }

    /// Writes `value` to a new secret file, answering its name for an entry
    /// to name once saved.
    pub(crate) fn new_secret(&self, value: &str) -> Result<String, LentEnvError> {
        let name = LentVariableId::generate().to_string();
        secret_file(&self.secrets, &name)?
            .compare_exchange(&FileRevision::Missing, Some(value.as_bytes()))?;
        Ok(name)
    }

    /// Deletes the secret file `name`, which no saved entry names, warning
    /// when it stays.
    pub(crate) fn drop_secret(&self, name: &str) {
        let deleted = secret_file(&self.secrets, name).and_then(|file| {
            loop {
                let snapshot = file.load()?;
                match file.compare_exchange(&snapshot.revision, None) {
                    Ok(_) => break Ok(()),
                    Err(PrivateFileError::Conflict) => {}
                    Err(error) => break Err(error.into()),
                }
            }
        });
        match deleted {
            Ok(()) => remove_lock(&self.secrets, name),
            Err(error) => {
                tracing::warn!(%error, file = %name, "a secret file no entry names stays on disk");
            }
        }
    }

    /// Deletes each secret file no entry names, older than [`ORPHAN_AGE`],
    /// which a save that never finished left: one younger may be a save
    /// still on its way.
    pub(crate) fn sweep(&self) {
        let named: BTreeSet<String> = match self.stored() {
            Ok(stored) => stored
                .entries
                .into_iter()
                .filter_map(|entry| entry.file)
                .collect(),
            Err(error) => {
                tracing::warn!(%error, "left the hub's secret files alone: its lent environment did not load");
                return;
            }
        };
        let Ok(files) = fs::read_dir(&self.secrets) else {
            return;
        };
        for file in files.flatten() {
            let Some(name) = file.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let orphaned = name.parse::<LentVariableId>().is_ok()
                && !named.contains(&name)
                && file
                    .metadata()
                    .and_then(|metadata| metadata.modified())
                    .is_ok_and(|modified| modified.elapsed().is_ok_and(|age| age >= ORPHAN_AGE));
            if orphaned {
                tracing::info!(file = %name, "deleted a secret file no entry names");
                self.drop_secret(&name);
            }
        }
    }
}

/// Deletes the lock a secret file's writes took, once the file is gone.
fn remove_lock(secrets: &Path, name: &str) {
    let lock = secrets.join(format!("{name}{LOCK_SUFFIX}"));
    if let Err(error) = fs::remove_file(&lock)
        && error.kind() != ErrorKind::NotFound
    {
        tracing::debug!(%error, file = %name, "a secret file's lock stays on disk");
    }
}

fn decode(data: Option<&[u8]>) -> Result<Stored, LentEnvError> {
    let Some(data) = data else {
        return Ok(Stored {
            version: LENT_ENV_VERSION,
            ..Stored::default()
        });
    };
    let stored: Stored = serde_json::from_slice(data).map_err(|_| LentEnvError::Corrupt)?;
    if stored.version != LENT_ENV_VERSION {
        return Err(LentEnvError::Version(stored.version));
    }
    Ok(stored)
}

/// The one source of this process's shell commands: the choices of the hub
/// it serves, and what the hub that manages it lends, either when it is not
/// both.
struct ProcessLentEnv;

impl LentEnvSource for ProcessLentEnv {
    fn lent(&self) -> LentVariables {
        let leases = NODE_SIDE
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        leases
            .map(|leases| leases.lent_variables())
            .unwrap_or_default()
    }

    fn hub_choices(&self) -> BTreeMap<String, HubChoice> {
        let store = HUB_SIDE
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let Some(store) = store else {
            return BTreeMap::new();
        };
        match store.choices() {
            Ok(choices) => choices,
            Err(error) => {
                tracing::warn!(%error, "the hub's shell commands use its config's values alone: its lent environment did not load");
                BTreeMap::new()
            }
        }
    }
}

/// Makes the hub's choices reach this process's shell commands.
pub(crate) fn install_hub_side(store: Arc<LentEnvStore>) {
    *HUB_SIDE.write().unwrap_or_else(PoisonError::into_inner) = Some(store);
    install_lent_env(Arc::new(ProcessLentEnv));
}

/// Makes the choices of the hub served from `state_dir` reach this process's
/// shell commands, so every Caudra process on the hub's machine honours them
/// whether or not it serves the hub.
pub fn install_hub_choices(state_dir: &StateDir) -> Result<(), LinkError> {
    let root = state_dir
        .persistent_path()
        .canonicalize()
        .map_err(LinkError::Io)?;
    let store = LentEnvStore::open(&root.join(SERVE_DIRECTORY), StateDir::from_path(root))?;
    install_hub_side(Arc::new(store));
    Ok(())
}

/// Makes what the managing hub lends reach this process's shell commands.
pub(crate) fn install_node_side(leases: Arc<HubLeases>) {
    *NODE_SIDE.write().unwrap_or_else(PoisonError::into_inner) = Some(leases);
    install_lent_env(Arc::new(ProcessLentEnv));
}

#[cfg(test)]
mod tests {
    use std::{env, fs};

    use caudra_agent::secrets::scope::{ForeignEntry, save_remembered};
    use caudra_agent::shell_environment::local_command_environment;
    use caudra_config::config_file::{CONFIG_FILE, CONFIG_VERSION};
    use caudra_config::shell_env::ShellEnvConfig;
    use caudra_link::control::HUB_VARIABLE_DIGEST_CHARS;
    use caudra_storage::id::LentVariableId;
    use jiff::Timestamp;
    use tempfile::TempDir;
    use test_case::test_case;
    use tokio_util::sync::CancellationToken;

    use super::*;
    use crate::auth::Secret;
    use crate::devices::Devices;
    use crate::test_server::{OWN_CONFIG_DONE, OWN_CONFIG_ENV, in_own_config};

    const INSTALLED_TEST: &str =
        "link::lent_env::tests::a_process_that_serves_no_hub_honours_its_choices";
    const NAME: &str = "DEPLOY_TOKEN";
    const SKIPPED_NAME: &str = "BUILD_FLAVOR";
    const CONFIG_VALUE: &str = "config-value";
    const LABEL: &str = "staging";
    const LITERAL: &str = "plain-value";
    const REFERENCE: &str = "{env:CAUDRA_LENT_ENV_TEST_UNSET_VARIABLE}";
    const MIXED: &str = "token-canary{env:CAUDRA_LENT_ENV_TEST_UNSET_VARIABLE}";
    const SECRET: &str = "sk-canary-lent-env";
    const OTHER_SECRET: &str = "sk-canary-replaced";
    const NOW_MS: u64 = 1_000;

    fn store(directory: &TempDir) -> LentEnvStore {
        let root = directory.path().canonicalize().unwrap();
        LentEnvStore::open(&root, StateDir::from_path(root.clone())).unwrap()
    }

    fn auth(directory: &TempDir) -> Auth {
        let devices = Devices::load(
            &directory.path().join(SERVE_DIRECTORY),
            CancellationToken::new(),
            Timestamp::now(),
        )
        .unwrap();
        Auth::new(Secret::generate().unwrap(), devices)
    }

    fn entry(kind: EntryKind, value: Option<&str>) -> StoredEntry {
        StoredEntry {
            id: LentVariableId::generate().to_string(),
            label: LABEL.to_owned(),
            name: NAME.to_owned(),
            kind,
            value: value.map(str::to_owned),
            file: None,
            updated_at: NOW_MS,
        }
    }

    fn secret(store: &LentEnvStore, value: &str) -> StoredEntry {
        StoredEntry {
            file: Some(store.new_secret(value).unwrap()),
            ..entry(EntryKind::Secret, None)
        }
    }

    fn add(store: &LentEnvStore, added: StoredEntry, used: Option<Option<String>>) {
        let revision = store.read().unwrap().revision;
        store
            .save::<LentEnvError>(revision, |stored| {
                stored.entries.push(added.clone());
                if let Some(used) = &used {
                    stored.hub_uses.insert(NAME.to_owned(), used.clone());
                }
                Ok(())
            })
            .unwrap();
    }

    #[test_case(EntryKind::Variable, Some(LITERAL), HubVariableKind::Variable ; "literal")]
    #[test_case(EntryKind::Variable, Some(REFERENCE), HubVariableKind::Secret ; "reference")]
    #[test_case(EntryKind::Secret, None, HubVariableKind::Secret ; "secret")]
    fn only_a_literal_shows_on_a_node(
        kind: EntryKind,
        value: Option<&str>,
        shown: HubVariableKind,
    ) {
        assert_eq!(Entry::from(entry(kind, value)).wire_kind(), shown);
    }

    #[test]
    fn a_secret_lives_only_in_its_own_file() {
        let directory = TempDir::new().unwrap();
        let store = store(&directory);
        let secret = secret(&store, SECRET);
        add(&store, secret.clone(), None);

        let env = store.read().unwrap();

        let json = fs::read_to_string(directory.path().join(LENT_ENV_FILE)).unwrap();
        assert!(!json.contains(SECRET), "{json}");
        assert_eq!(
            env.resolve(env.entry(&secret.id).unwrap()),
            Ok(SECRET.to_owned())
        );
    }

    #[test]
    fn a_replaced_secret_moves_its_digest() {
        let directory = TempDir::new().unwrap();
        let store = store(&directory);
        let auth = auth(&directory);
        let secret = secret(&store, SECRET);
        add(&store, secret.clone(), None);
        let before = {
            let env = store.read().unwrap();
            env.digest(&auth, env.entry(&secret.id).unwrap())
        };

        let replaced = store.new_secret(OTHER_SECRET).unwrap();
        store
            .save::<LentEnvError>(store.read().unwrap().revision, |stored| {
                stored.entries[0].file = Some(replaced.clone());
                Ok(())
            })
            .unwrap();

        let env = store.read().unwrap();
        let after = env.digest(&auth, env.entry(&secret.id).unwrap());
        assert_ne!(before, after);
        assert_eq!(after.len(), HUB_VARIABLE_DIGEST_CHARS);
    }

    #[test]
    fn a_missing_secret_lends_nothing() {
        let directory = TempDir::new().unwrap();
        let store = store(&directory);
        let secret = entry(EntryKind::Secret, None);
        add(&store, secret.clone(), None);

        let env = store.read().unwrap();

        assert_eq!(
            env.resolve(env.entry(&secret.id).unwrap()),
            Err(MISSING_KIND)
        );
    }

    #[test]
    fn a_stale_save_changes_nothing() {
        let directory = TempDir::new().unwrap();
        let store = store(&directory);
        add(&store, entry(EntryKind::Variable, Some(LITERAL)), None);

        let saved = store.save::<LentEnvError>(0, |stored| {
            stored.entries.clear();
            Ok(())
        });

        assert!(matches!(saved, Err(LentEnvError::Stale)));
        assert_eq!(store.read().unwrap().entries.len(), 1);
    }

    #[test]
    fn another_version_is_refused() {
        let data = format!(
            "{{\"version\":{},\"revision\":0,\"entries\":[]}}",
            LENT_ENV_VERSION + 1
        );

        assert!(matches!(
            decode(Some(data.as_bytes())),
            Err(LentEnvError::Version(version)) if version == LENT_ENV_VERSION + 1
        ));
    }

    #[test]
    fn a_chosen_entry_of_the_hub_replaces_the_value() {
        let directory = TempDir::new().unwrap();
        let store = store(&directory);
        let chosen = entry(EntryKind::Variable, Some(LITERAL));
        add(&store, chosen.clone(), Some(Some(chosen.id.clone())));

        let (choices, _) = store.read().unwrap().choices();

        assert!(matches!(
            choices.get(NAME),
            Some(HubChoice::Use { entry, value }) if entry.id == chosen.id && value.expose() == LITERAL
        ));
    }

    #[test]
    fn an_entry_no_longer_kept_leaves_the_name_alone_without_a_config_value() {
        let directory = TempDir::new().unwrap();
        let store = store(&directory);
        add(
            &store,
            entry(EntryKind::Variable, Some(LITERAL)),
            Some(Some(LentVariableId::generate().to_string())),
        );

        assert!(store.read().unwrap().choices().0.is_empty());
    }

    #[test]
    fn an_unresolved_choice_is_skipped() {
        let directory = TempDir::new().unwrap();
        let store = store(&directory);
        let chosen = entry(EntryKind::Variable, Some(REFERENCE));
        add(&store, chosen.clone(), Some(Some(chosen.id.clone())));

        let (choices, unresolved) = store.read().unwrap().choices();

        assert!(matches!(choices.get(NAME), Some(HubChoice::Skip)));
        assert_eq!(unresolved.len(), 1);
    }

    /// A standalone TUI on the hub's machine opens no link hub, yet its shell
    /// commands take the hub's choice for a name, or go without the name.
    #[test]
    fn a_process_that_serves_no_hub_honours_its_choices() {
        if env::var_os(OWN_CONFIG_ENV).is_none() {
            in_own_config(INSTALLED_TEST, &[]);
            return;
        }
        let config_file = global_config_path().unwrap();
        fs::create_dir_all(config_file.parent().unwrap()).unwrap();
        fs::write(
            &config_file,
            format!(
                "version = {CONFIG_VERSION}\n[agent.shell_env]\nset = {{ {NAME} = \"{CONFIG_VALUE}\", {SKIPPED_NAME} = \"{CONFIG_VALUE}\" }}\n"
            ),
        )
        .unwrap();
        let directory = TempDir::new().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let hub = LentEnvStore::open(
            &root.join(SERVE_DIRECTORY),
            StateDir::from_path(root.clone()),
        )
        .unwrap();
        let chosen = entry(EntryKind::Variable, Some(LITERAL));
        add(&hub, chosen.clone(), Some(Some(chosen.id)));
        hub.save::<LentEnvError>(hub.read().unwrap().revision, |stored| {
            stored.hub_uses.insert(SKIPPED_NAME.to_owned(), None);
            Ok(())
        })
        .unwrap();
        let config = ShellEnvConfig {
            set: BTreeMap::from([
                (NAME.to_owned(), CONFIG_VALUE.to_owned()),
                (SKIPPED_NAME.to_owned(), CONFIG_VALUE.to_owned()),
            ]),
            ..ShellEnvConfig::default()
        };
        let shell_value = |name: &str| {
            local_command_environment(&config, None)
                .into_iter()
                .find(|(variable, _)| variable == name)
                .map(|(_, value)| value.into_string().unwrap())
        };
        assert_eq!(shell_value(NAME).as_deref(), Some(CONFIG_VALUE));

        install_hub_choices(&StateDir::from_path(root)).unwrap();

        assert_eq!(shell_value(NAME).as_deref(), Some(LITERAL));
        assert_eq!(shell_value(SKIPPED_NAME), None);
        println!("{OWN_CONFIG_DONE}");
    }

    #[test_case("env_../../escape" ; "traversal")]
    #[test_case("config:NAME" ; "config_entry")]
    fn a_secret_file_is_only_for_an_id_the_hub_minted(id: &str) {
        let directory = TempDir::new().unwrap();

        assert!(secret_file(directory.path(), id).is_err());
    }

    #[test]
    fn a_reference_with_literal_text_is_masked_as_a_secret() {
        let mixed = Entry::from(entry(EntryKind::Variable, Some(MIXED)));

        assert_eq!(mixed.reference(), None);
        assert_eq!(mixed.literal(), None);
        assert_eq!(mixed.wire_kind(), HubVariableKind::Secret);
    }

    #[test]
    fn a_config_entry_keeps_its_id_when_it_turns_into_a_secret() {
        let directory = TempDir::new().unwrap();
        let mut store = store(&directory);
        let config = directory.path().join(CONFIG_FILE);
        fs::write(
            &config,
            format!(
                "version = {CONFIG_VERSION}\n[agent.shell_env]\nset = {{ {NAME} = \"{CONFIG_VALUE}\" }}\n"
            ),
        )
        .unwrap();
        store.config = Some(config.clone());
        let id = config_id(NAME);
        assert_eq!(
            store.read().unwrap().entry(&id).unwrap().kind(),
            EntryKind::Variable
        );

        save_remembered(
            &store.state_dir,
            &config,
            NAME,
            &SecretValue::new(SECRET.to_owned()),
            ForeignEntry::Replace,
        )
        .unwrap();

        let env = store.read().unwrap();
        let remembered = env.entry(&id).unwrap();
        assert_eq!(remembered.kind(), EntryKind::Secret);
        assert_eq!(env.resolve(remembered), Ok(SECRET.to_owned()));
    }

    #[test]
    fn a_sweep_deletes_only_old_secret_files_no_entry_names() {
        let directory = TempDir::new().unwrap();
        let store = store(&directory);
        let named = secret(&store, SECRET);
        add(&store, named.clone(), None);
        let orphan = store.new_secret(OTHER_SECRET).unwrap();
        let young = store.new_secret(OTHER_SECRET).unwrap();
        let path = |name: &str| directory.path().join(SECRETS_DIRECTORY).join(name);
        fs::File::options()
            .write(true)
            .open(path(&orphan))
            .unwrap()
            .set_modified(SystemTime::now() - ORPHAN_AGE)
            .unwrap();

        store.sweep();

        assert!(!path(&orphan).exists());
        assert!(path(&young).exists());
        assert!(path(named.file.as_deref().unwrap()).exists());
    }

    #[test]
    fn the_hubs_choices_follow_each_save() {
        let directory = TempDir::new().unwrap();
        let store = store(&directory);
        assert!(store.choices().unwrap().is_empty());
        let chosen = entry(EntryKind::Variable, Some(LITERAL));
        add(&store, chosen.clone(), Some(Some(chosen.id.clone())));
        assert!(matches!(
            store.choices().unwrap().get(NAME),
            Some(HubChoice::Use { .. })
        ));

        store
            .save::<LentEnvError>(store.read().unwrap().revision, |stored| {
                stored.hub_uses.clear();
                Ok(())
            })
            .unwrap();

        assert!(store.choices().unwrap().is_empty());
    }
}
