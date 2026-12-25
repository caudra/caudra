//! Secrets the user hands a session's local shell commands as environment variables. The value
//! never enters chat, a tool result or the transcript: the vault keeps it, persisted owner-only
//! under `sessions/<id>/secrets/` until [`SESSION_SECRET_TTL`] runs out, and every shell command
//! of the session tree receives it. One process-wide registry hands the agent and the TUI the same
//! vault for a session.

pub mod redact;
pub mod scope;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, LazyLock, Mutex, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard, Weak,
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{fmt, fs};

use caudra_config::limits::Refusal;
use caudra_config::shell_env::ShellEnvFileError;
use caudra_storage::auth::now_millis;
use caudra_storage::id::{SessionId, SpaceId};
use caudra_storage::secrets::{
    StoredSecret, delete_session_secret, is_remembered_secret, load_remembered_secret,
    load_session_secrets, save_session_secret, session_secrets_dir, sweep_session_secrets,
};
use caudra_storage::spaces::{GENERAL, SpaceError, split_scoped};
use caudra_storage::{StateDir, StorageError};
use thiserror::Error;
use tracing::warn;
use workcell_tool_contract::shell_env::{
    BASE_ALLOWLIST, FORCED_VARIABLES, MAX_SET_VALUE_BYTES, is_shell_startup_variable,
    is_valid_variable_name, is_workcell_variable,
};

use crate::mcp::elicitation::MASKED_ANSWER;
use redact::Redactor;
use scope::SpaceShellEnv;

/// How long a session secret lives after it was last saved.
pub const SESSION_SECRET_TTL: Duration = Duration::from_secs(24 * 60 * 60);
pub(crate) const SESSION_SECRET_TTL_MS: u64 = SESSION_SECRET_TTL.as_millis() as u64;
const NUL: char = '\0';
/// FAT's two seconds, the coarsest modification time a state directory may keep.
const TIMESTAMP_GRANULARITY: Duration = Duration::from_secs(2);

type VaultKey = (PathBuf, SessionId);
/// A directory's modification time, `None` while it does not exist.
type Modified = Option<SystemTime>;

static VAULTS: LazyLock<Mutex<HashMap<VaultKey, Weak<Vault>>>> = LazyLock::new(Mutex::default);

#[derive(Debug, Error)]
pub enum SecretError {
    #[error("{0} is not a variable name. Use letters, digits and _, and start with a letter or _")]
    InvalidName(String),
    #[error("shell commands get {0} from Caudra itself, so a secret cannot set it")]
    ReservedName(String),
    #[error("a secret needs a value")]
    EmptyValue,
    #[error("a secret holds at most {} bytes", MAX_SET_VALUE_BYTES)]
    TooLong,
    #[error("a secret cannot hold a NUL character")]
    Nul,
    #[error("no secret named {0} is saved here")]
    NotFound(String),
    #[error("{0} expired, so it needs a new value")]
    Expired(String),
    /// `remember` would replace a `[agent.shell_env] set` entry it does not own. The UI asks
    /// before calling again with [`scope::ForeignEntry::Replace`].
    #[error("[agent.shell_env] already sets {0}")]
    ForeignEntry(String),
    #[error("a secret named {0} is already saved there")]
    Taken(String),
    /// The session is not stored here, and there is more than one space to remember for.
    #[error("this machine does not know which space this session works in")]
    Undecided,
    #[error("{} cannot be named in a {{file:…}} reference", .0.display())]
    UnreferenceablePath(PathBuf),
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error(transparent)]
    Config(#[from] ShellEnvFileError),
    #[error(transparent)]
    Space(#[from] SpaceError),
    #[error(transparent)]
    Refused(#[from] Refusal),
}

/// A secret's value. It has no `Display` and no `Serialize`, and `Debug` masks it, so it reaches
/// a log or a transcript only through [`Self::expose`].
#[derive(Clone)]
pub struct SecretValue(String);

impl SecretValue {
    /// Surrounding whitespace is dropped, as a `{file:…}` reference drops it.
    pub fn new(value: String) -> Self {
        match value.trim() {
            trimmed if trimmed.len() == value.len() => Self(value),
            trimmed => Self(trimmed.to_owned()),
        }
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    fn check(&self) -> Result<(), SecretError> {
        if self.0.is_empty() {
            return Err(SecretError::EmptyValue);
        }
        if self.0.len() > MAX_SET_VALUE_BYTES {
            return Err(SecretError::TooLong);
        }
        if self.0.contains(NUL) {
            return Err(SecretError::Nul);
        }
        Ok(())
    }
}

impl fmt::Debug for SecretValue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(MASKED_ANSWER)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretScope {
    /// This session tree, until [`SESSION_SECRET_TTL`] runs out.
    Session,
    /// Every session of the space, in General through `[agent.shell_env] set NAME = "{file:…}"`.
    Remembered,
}

/// A secret by name, never by value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretListing {
    pub name: String,
    pub scope: SecretScope,
    /// `None` for a remembered secret, which never expires.
    pub expires_at: Option<SystemTime>,
}

impl SecretListing {
    pub fn expired(&self) -> bool {
        self.expires_at
            .is_some_and(|expires_at| expires_at <= SystemTime::now())
    }
}

/// Refuses a name a shell command cannot receive as set: one that is not a variable, one that
/// decides how Bash starts, and one Workcell already forwards or forces.
pub fn check_name(name: &str) -> Result<(), SecretError> {
    if !is_valid_variable_name(name) {
        return Err(SecretError::InvalidName(name.to_owned()));
    }
    let reserved = is_shell_startup_variable(name)
        || is_workcell_variable(name)
        || BASE_ALLOWLIST
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(name))
        || FORCED_VARIABLES
            .iter()
            .any(|(forced, _)| forced.eq_ignore_ascii_case(name));
    if reserved {
        return Err(SecretError::ReservedName(name.to_owned()));
    }
    Ok(())
}

/// The registry of open vaults, keyed by state directory and root session.
pub struct SecretVaults;

impl SecretVaults {
    /// The vault of `root_session_id`, loaded from disk unless another holder has it open.
    pub fn for_session(state_dir: &StateDir, root_session_id: SessionId) -> SessionSecrets {
        let key = (state_dir.path().to_path_buf(), root_session_id);
        let mut vaults = VAULTS.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(vault) = vaults.get(&key).and_then(Weak::upgrade) {
            return SessionSecrets(vault);
        }
        vaults.retain(|_, vault| vault.strong_count() > 0);
        let vault = Arc::new(Vault::load(state_dir.clone(), root_session_id));
        vaults.insert(key, Arc::downgrade(&vault));
        SessionSecrets(vault)
    }
}

/// One session tree's secrets. Clones share the vault.
#[derive(Clone)]
pub struct SessionSecrets(Arc<Vault>);

struct Vault {
    state_dir: StateDir,
    session_id: SessionId,
    entries: RwLock<BTreeMap<String, Entry>>,
    /// The secrets directory's modification time when `entries` were last read from it, once
    /// that time is old enough that a later write in another process must change it. `None`
    /// reads the directory again.
    settled: Mutex<Option<Modified>>,
    /// General's names this session moved to every session or replaced there. The running config
    /// holds their values only from its next reload, which waits for the turn to end, so until
    /// then they are read from their files.
    remembered: Mutex<BTreeSet<String>>,
}

struct Entry {
    value: SecretValue,
    /// Where its lifetime starts, in Unix milliseconds: the last save, one lifetime later for
    /// each extension.
    saved_at: u64,
}

impl Entry {
    fn expired(&self, now: u64) -> bool {
        now.saturating_sub(self.saved_at) >= SESSION_SECRET_TTL_MS
    }

    fn expires_at(&self) -> SystemTime {
        UNIX_EPOCH + Duration::from_millis(self.saved_at.saturating_add(SESSION_SECRET_TTL_MS))
    }
}

impl Vault {
    fn load(state_dir: StateDir, session_id: SessionId) -> Self {
        let vault = Self {
            state_dir,
            session_id,
            entries: RwLock::default(),
            settled: Mutex::default(),
            remembered: Mutex::default(),
        };
        if let Err(error) =
            sweep_session_secrets(&vault.state_dir, vault.session_id, SESSION_SECRET_TTL)
        {
            warn!(session = %vault.session_id, %error, "expired session secrets were not deleted");
        }
        vault.refresh();
        vault
    }

    /// Reads the directory again once it changed, which another process's write or delete does:
    /// one stat while nothing did. It only reads, so an expired secret stays listed until its
    /// file goes.
    fn refresh(&self) {
        let directory = session_secrets_dir(&self.state_dir, self.session_id);
        let mut settled = self.settled.lock().unwrap_or_else(PoisonError::into_inner);
        if *settled == Some(modified(&directory)) {
            return;
        }
        let mut entries = self.entries.write().unwrap_or_else(PoisonError::into_inner);
        let modified = modified(&directory);
        *entries = load_session_secrets(&self.state_dir, self.session_id)
            .unwrap_or_else(|error| {
                warn!(session = %self.session_id, %error, "session secrets did not load");
                BTreeMap::new()
            })
            .into_iter()
            .map(|(name, stored)| {
                let entry = Entry {
                    value: SecretValue(stored.value),
                    saved_at: stored.saved_at,
                };
                (name, entry)
            })
            .collect();
        *settled = is_settled(modified).then_some(modified);
    }
}

fn modified(directory: &Path) -> Modified {
    fs::metadata(directory)
        .and_then(|metadata| metadata.modified())
        .ok()
}

/// Whether any later write must change `modified`, however coarse the file system's clock.
fn is_settled(modified: Modified) -> bool {
    modified.is_none_or(|modified| {
        SystemTime::now()
            .duration_since(modified)
            .is_ok_and(|age| age >= TIMESTAMP_GRANULARITY)
    })
}

impl SessionSecrets {
    pub fn state_dir(&self) -> &StateDir {
        &self.0.state_dir
    }

    /// Saves `value` under `name` with a fresh lifetime, replacing any earlier one.
    pub fn set(&self, name: &str, value: SecretValue) -> Result<(), SecretError> {
        check_name(name)?;
        value.check()?;
        let saved_at = now_millis();
        let mut entries = self.write();
        self.save(name, &value, saved_at)?;
        entries.insert(name.to_owned(), Entry { value, saved_at });
        Ok(())
    }

    /// Adds [`SESSION_SECRET_TTL`] to what is left of a live secret. An expired one needs a new
    /// value instead.
    pub fn extend(&self, name: &str) -> Result<(), SecretError> {
        let mut entries = self.write();
        let entry = entries
            .get_mut(name)
            .ok_or_else(|| SecretError::NotFound(name.to_owned()))?;
        if entry.expired(now_millis()) {
            return Err(SecretError::Expired(name.to_owned()));
        }
        let saved_at = entry.saved_at.saturating_add(SESSION_SECRET_TTL_MS);
        self.save(name, &entry.value, saved_at)?;
        entry.saved_at = saved_at;
        Ok(())
    }

    fn save(&self, name: &str, value: &SecretValue, saved_at: u64) -> Result<(), SecretError> {
        let stored = StoredSecret {
            value: value.expose().to_owned(),
            saved_at,
        };
        Ok(save_session_secret(
            &self.0.state_dir,
            self.0.session_id,
            name,
            &stored,
        )?)
    }

    /// Whether `name` was there to remove.
    pub fn remove(&self, name: &str) -> Result<bool, SecretError> {
        let mut entries = self.write();
        let deleted = delete_session_secret(&self.0.state_dir, self.0.session_id, name)?;
        Ok(entries.remove(name).is_some() || deleted)
    }

    /// Whether `name` holds a live secret.
    pub fn contains(&self, name: &str) -> bool {
        let now = now_millis();
        self.read()
            .get(name)
            .is_some_and(|entry| !entry.expired(now))
    }

    /// What a local shell command receives while the session works in `space`, after
    /// `[agent.shell_env]` so a session secret wins. What the session remembered in General stays
    /// there when it moves.
    pub fn overlay(&self, space: SpaceId) -> Vec<(String, OsString)> {
        let now = now_millis();
        let mut overlay: Vec<_> = self
            .read()
            .iter()
            .filter(|(_, entry)| !entry.expired(now))
            .map(|(name, entry)| (name.clone(), OsString::from(entry.value.expose())))
            .collect();
        if space == GENERAL {
            overlay.extend(
                self.remembered_here()
                    .into_iter()
                    .map(|(name, value)| (name, OsString::from(value))),
            );
        }
        overlay
    }

    /// The session's secrets by name, expired ones included so an editor can show them.
    pub fn listing(&self) -> Vec<SecretListing> {
        self.read()
            .iter()
            .map(|(name, entry)| SecretListing {
                name: name.clone(),
                scope: SecretScope::Session,
                expires_at: Some(entry.expires_at()),
            })
            .collect()
    }

    /// Hides this session's secrets and the remembered ones in `shell_env`, each shown as
    /// `${NAME}`.
    pub fn redactor(&self, shell_env: &SpaceShellEnv) -> Redactor {
        let mut redactor = Redactor::default();
        for (name, entry) in self.read().iter() {
            redactor.hide_variable(name, entry.value.expose());
        }
        for (name, value) in &shell_env.config.set {
            if shell_env.secrets.contains(name) {
                redactor.hide_variable(name, value);
            }
        }
        for (name, value) in self.remembered_here() {
            redactor.hide_variable(&name, &value);
        }
        redactor
    }

    /// Whether this session's shell commands receive `name` from the vault: a live session
    /// secret, or one this session just moved to every session.
    pub fn provides(&self, name: &str) -> bool {
        self.contains(name)
            || self
                .0
                .remembered
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains(name)
                && is_remembered_secret(&self.0.state_dir, name)
    }

    /// Only General's secrets wait for the config: those of other spaces are always read from
    /// their files.
    pub(crate) fn note_remembered(&self, key: &str) {
        let (space, name) = split_scoped(key);
        if space == GENERAL {
            self.0
                .remembered
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(name.to_owned());
        }
    }

    /// The values of the secrets this session remembered, from their files. A name whose file
    /// is gone was moved back or deleted since.
    fn remembered_here(&self) -> Vec<(String, String)> {
        let names = self
            .0
            .remembered
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        names
            .iter()
            .filter_map(
                |name| match load_remembered_secret(&self.0.state_dir, name) {
                    Ok(value) => value.map(|value| (name.clone(), value)),
                    Err(error) => {
                        warn!(%name, %error, "a remembered secret did not load");
                        None
                    }
                },
            )
            .collect()
    }

    pub(crate) fn value(&self, name: &str) -> Option<SecretValue> {
        let now = now_millis();
        self.read()
            .get(name)
            .filter(|entry| !entry.expired(now))
            .map(|entry| entry.value.clone())
    }

    fn read(&self) -> RwLockReadGuard<'_, BTreeMap<String, Entry>> {
        self.0.refresh();
        self.0
            .entries
            .read()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> RwLockWriteGuard<'_, BTreeMap<String, Entry>> {
        self.0.refresh();
        self.0
            .entries
            .write()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use caudra_config::shell_env::ShellEnvConfig;
    use caudra_storage::secrets::session_secrets_dir;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    const NAME: &str = "CLOUDFLARE_API_TOKEN";
    const OTHER_NAME: &str = "HCLOUD_TOKEN";
    const VALUE: &str = "secret-canary-4711";
    const REPLACED: &str = "secret-canary-0815";
    const REMEMBERED_NAME: &str = "GH_TOKEN";
    const REMEMBERED_VALUE: &str = "remembered-canary-2342";
    const CONFIGURED_NAME: &str = "PLAIN_SETTING";
    const CONFIGURED_VALUE: &str = "configured-not-secret";
    const IN_FLIGHT_PARTIAL: &str = "CLOUDFLARE_API_TOKEN.4242-0.partial";

    fn state() -> (TempDir, StateDir) {
        let temp = TempDir::new().unwrap();
        let state = StateDir::from_path(temp.path().to_path_buf());
        (temp, state)
    }

    fn secret(value: &str) -> SecretValue {
        SecretValue::new(value.to_owned())
    }

    fn stored(value: &str) -> StoredSecret {
        StoredSecret {
            value: value.to_owned(),
            saved_at: now_millis(),
        }
    }

    /// Moves the start of `name`'s lifetime back by one lifetime, in its file as in the vault.
    fn expire(secrets: &SessionSecrets, name: &str) {
        let mut entries = secrets.write();
        let entry = entries.get_mut(name).unwrap();
        entry.saved_at -= SESSION_SECRET_TTL_MS;
        secrets.save(name, &entry.value, entry.saved_at).unwrap();
    }

    fn overlay_values(secrets: &SessionSecrets) -> Vec<(String, String)> {
        secrets
            .overlay(GENERAL)
            .into_iter()
            .map(|(name, value)| (name, value.into_string().unwrap()))
            .collect()
    }

    #[test]
    fn debug_masks_the_value() {
        assert_eq!(format!("{:?}", secret(VALUE)), MASKED_ANSWER);
    }

    #[test]
    fn a_value_loses_surrounding_whitespace() {
        assert_eq!(secret(&format!(" {VALUE}\n")).expose(), VALUE);
    }

    #[test]
    fn the_agent_and_the_ui_share_one_vault_which_outlives_neither() {
        let (_temp, state) = state();
        let session = SessionId::generate();
        let agent = SecretVaults::for_session(&state, session);
        let ui = SecretVaults::for_session(&state, session);

        agent.set(NAME, secret(VALUE)).unwrap();

        assert!(Arc::ptr_eq(&agent.0, &ui.0));
        assert_eq!(overlay_values(&ui), [(NAME.to_owned(), VALUE.to_owned())]);
        drop((agent, ui));
        let resumed = SecretVaults::for_session(&state, session);
        assert_eq!(
            overlay_values(&resumed),
            [(NAME.to_owned(), VALUE.to_owned())]
        );
    }

    #[test]
    fn set_replaces_and_remove_deletes_the_file() {
        let (_temp, state) = state();
        let secrets = SecretVaults::for_session(&state, SessionId::generate());
        secrets.set(NAME, secret(VALUE)).unwrap();
        secrets.set(NAME, secret(REPLACED)).unwrap();
        secrets.set(OTHER_NAME, secret(VALUE)).unwrap();

        assert_eq!(
            overlay_values(&secrets),
            [
                (NAME.to_owned(), REPLACED.to_owned()),
                (OTHER_NAME.to_owned(), VALUE.to_owned()),
            ]
        );
        assert!(secrets.remove(NAME).unwrap());
        assert!(!secrets.remove(NAME).unwrap());
        let directory = session_secrets_dir(&state, secrets.0.session_id);
        assert!(!directory.join(NAME).exists());
        assert!(directory.join(OTHER_NAME).exists());
    }

    #[test]
    fn an_expired_secret_is_listed_but_never_injected() {
        let (_temp, state) = state();
        let secrets = SecretVaults::for_session(&state, SessionId::generate());
        secrets.set(NAME, secret(VALUE)).unwrap();
        expire(&secrets, NAME);

        assert!(secrets.overlay(GENERAL).is_empty());
        assert!(!secrets.contains(NAME));
        let [listing] = secrets.listing().try_into().unwrap();
        assert_eq!(listing.name, NAME);
        assert_eq!(listing.scope, SecretScope::Session);
        assert!(listing.expired());
    }

    #[test]
    fn extending_adds_a_lifetime_to_what_is_left_and_survives_a_resume() {
        let (_temp, state) = state();
        let session = SessionId::generate();
        let secrets = SecretVaults::for_session(&state, session);
        secrets.set(NAME, secret(VALUE)).unwrap();
        let [before] = secrets.listing().try_into().unwrap();

        secrets.extend(NAME).unwrap();
        secrets.extend(NAME).unwrap();

        let [after] = secrets.listing().try_into().unwrap();
        let expected = before.expires_at.unwrap() + SESSION_SECRET_TTL * 2;
        assert_eq!(after.expires_at, Some(expected));
        drop(secrets);
        let resumed = SecretVaults::for_session(&state, session);
        let [reloaded] = resumed.listing().try_into().unwrap();
        assert_eq!(reloaded.expires_at, Some(expected));
        assert_eq!(
            overlay_values(&resumed),
            [(NAME.to_owned(), VALUE.to_owned())]
        );
    }

    #[test]
    fn an_expired_secret_is_not_extended() {
        let (_temp, state) = state();
        let secrets = SecretVaults::for_session(&state, SessionId::generate());
        secrets.set(NAME, secret(VALUE)).unwrap();
        expire(&secrets, NAME);
        let [before] = secrets.listing().try_into().unwrap();

        let refused = secrets.extend(NAME).unwrap_err();

        assert!(matches!(refused, SecretError::Expired(name) if name == NAME));
        assert_eq!(secrets.listing(), [before]);
        assert!(!secrets.contains(NAME));
    }

    #[test]
    fn extending_an_unknown_name_says_so() {
        let (_temp, state) = state();
        let secrets = SecretVaults::for_session(&state, SessionId::generate());

        let refused = secrets.extend(NAME).unwrap_err();

        assert!(matches!(refused, SecretError::NotFound(name) if name == NAME));
    }

    #[test_case("1TOKEN", SecretError::InvalidName("1TOKEN".into()); "not_a_variable")]
    #[test_case("BASH_ENV", SecretError::ReservedName("BASH_ENV".into()); "bash_startup")]
    #[test_case("PATH", SecretError::ReservedName("PATH".into()); "allowlisted")]
    #[test_case("NO_COLOR", SecretError::ReservedName("NO_COLOR".into()); "forced")]
    #[test_case("WORKCELL_TOKEN", SecretError::ReservedName("WORKCELL_TOKEN".into()); "server")]
    fn a_name_a_shell_cannot_receive_is_refused(name: &str, expected: SecretError) {
        let (_temp, state) = state();
        let secrets = SecretVaults::for_session(&state, SessionId::generate());

        let refused = secrets.set(name, secret(VALUE)).unwrap_err();

        assert_eq!(refused.to_string(), expected.to_string());
        assert!(secrets.listing().is_empty());
    }

    #[test]
    fn the_redactor_hides_session_and_remembered_secrets_only() {
        let (_temp, state) = state();
        let secrets = SecretVaults::for_session(&state, SessionId::generate());
        secrets.set(NAME, secret(VALUE)).unwrap();
        let shell_env = SpaceShellEnv {
            space: GENERAL,
            config: ShellEnvConfig {
                set: BTreeMap::from([
                    (REMEMBERED_NAME.to_owned(), REMEMBERED_VALUE.to_owned()),
                    (CONFIGURED_NAME.to_owned(), CONFIGURED_VALUE.to_owned()),
                ]),
                ..ShellEnvConfig::default()
            },
            secrets: BTreeSet::from([REMEMBERED_NAME.to_owned()]),
        };
        let text = format!("{VALUE} {REMEMBERED_VALUE} {CONFIGURED_VALUE}");

        let shown = secrets.redactor(&shell_env).text(&text).into_owned();

        assert_eq!(
            shown,
            format!(
                "{} {} {CONFIGURED_VALUE}",
                redact::shown_variable(NAME),
                redact::shown_variable(REMEMBERED_NAME)
            )
        );
    }

    #[test]
    fn a_secret_another_process_saves_reaches_the_open_vault() {
        let (_temp, state) = state();
        let session = SessionId::generate();
        let secrets = SecretVaults::for_session(&state, session);
        assert!(secrets.overlay(GENERAL).is_empty());

        save_session_secret(&state, session, NAME, &stored(VALUE)).unwrap();

        assert_eq!(
            overlay_values(&secrets),
            [(NAME.to_owned(), VALUE.to_owned())]
        );
    }

    #[test]
    fn a_secret_another_process_deletes_leaves_the_open_vault() {
        let (_temp, state) = state();
        let session = SessionId::generate();
        let secrets = SecretVaults::for_session(&state, session);
        secrets.set(NAME, secret(VALUE)).unwrap();

        delete_session_secret(&state, session, NAME).unwrap();

        assert!(!secrets.contains(NAME));
        assert!(secrets.listing().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_settled_directory_is_read_again_only_once_its_time_changes() {
        let (_temp, state) = state();
        let session = SessionId::generate();
        let secrets = SecretVaults::for_session(&state, session);
        secrets.set(NAME, secret(VALUE)).unwrap();
        let directory = session_secrets_dir(&state, session);
        let settled = UNIX_EPOCH + SESSION_SECRET_TTL;
        let touch = |modified| {
            fs::File::open(&directory)
                .unwrap()
                .set_modified(modified)
                .unwrap()
        };
        touch(settled);
        let before = [(NAME.to_owned(), VALUE.to_owned())];
        assert_eq!(overlay_values(&secrets), before);

        save_session_secret(&state, session, OTHER_NAME, &stored(REPLACED)).unwrap();
        touch(settled);
        assert_eq!(overlay_values(&secrets), before);

        touch(settled + TIMESTAMP_GRANULARITY);
        assert_eq!(
            overlay_values(&secrets),
            [
                (NAME.to_owned(), VALUE.to_owned()),
                (OTHER_NAME.to_owned(), REPLACED.to_owned()),
            ]
        );
    }

    #[test]
    fn an_expired_secret_stays_listed_after_the_directory_is_read_again() {
        let (_temp, state) = state();
        let session = SessionId::generate();
        let secrets = SecretVaults::for_session(&state, session);
        secrets.set(NAME, secret(VALUE)).unwrap();
        expire(&secrets, NAME);

        save_session_secret(&state, session, OTHER_NAME, &stored(REPLACED)).unwrap();

        let listed: Vec<_> = secrets
            .listing()
            .into_iter()
            .map(|listing| (listing.name.clone(), listing.expired()))
            .collect();
        assert_eq!(
            listed,
            [(NAME.to_owned(), true), (OTHER_NAME.to_owned(), false)]
        );
    }

    #[test]
    fn an_expired_secret_deleted_on_disk_leaves_the_listing() {
        let (_temp, state) = state();
        let session = SessionId::generate();
        let secrets = SecretVaults::for_session(&state, session);
        secrets.set(NAME, secret(VALUE)).unwrap();
        expire(&secrets, NAME);

        delete_session_secret(&state, session, NAME).unwrap();

        assert!(secrets.listing().is_empty());
    }

    #[test]
    fn reading_the_directory_again_leaves_another_writers_partial_write() {
        let (_temp, state) = state();
        let session = SessionId::generate();
        let secrets = SecretVaults::for_session(&state, session);
        secrets.set(NAME, secret(VALUE)).unwrap();
        let partial = session_secrets_dir(&state, session).join(IN_FLIGHT_PARTIAL);
        fs::write(&partial, VALUE).unwrap();

        save_session_secret(&state, session, OTHER_NAME, &stored(REPLACED)).unwrap();

        assert_eq!(secrets.listing().len(), 2);
        assert!(partial.exists());
    }
}
