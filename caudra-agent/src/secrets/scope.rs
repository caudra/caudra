//! Moves a secret between this session and every session of its space. The secret card and the
//! `/env` editor both call these, so each move runs in one place. A remembered secret goes by its
//! [`scoped`] key and is a file under the state directory. In General it is also
//! `[agent.shell_env] set NAME = "{file:<path>}"` in the global `caudra.toml`, and the two change
//! in an order that never leaves the reference pointing at a missing file, which would fail the
//! config load. The secrets of other spaces stay out of the config: [`SpaceShellEnv`] reads them.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::time::SystemTime;

use caudra_config::interpolation::{FILE_OPEN, FileProblem, read_referenced_file};
use caudra_config::shell_env::{GlobalShellEnvFile, ShellEnvConfig, ShellEnvEdit};
use caudra_config::spaces::SpaceContext;
use caudra_storage::StateDir;
use caudra_storage::id::{SessionId, SpaceId};
use caudra_storage::secrets::{
    delete_remembered_secret, delete_space_secrets, is_remembered_secret, list_remembered_secrets,
    load_remembered_secret, remembered_path, save_remembered_secret, spaces_with_secrets,
};
use caudra_storage::sessions::SessionDatabase;
use caudra_storage::spaces::{ALL_SPACES, GENERAL, ItemKind, SpaceError, scoped, split_scoped};
use tracing::warn;

use super::{SecretError, SecretScope, SecretValue, SessionSecrets, check_name};
use crate::lent_env::HubLayer;
use crate::spaces;

const SPACE_ACTOR: &str = "secrets";
const REFERENCE_CLOSE: char = '}';
const REFERENCE_FORBIDDEN: &[char] = &['{', '}'];

/// What [`remember`] does with a `set` entry under the same name that is not its own reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForeignEntry {
    Refuse,
    Replace,
}

/// `[agent.shell_env]` as the agents of one space receive it. No `Debug`, so its values cannot
/// reach a log.
#[derive(Clone)]
pub struct SpaceShellEnv {
    pub space: SpaceId,
    /// What the user wrote, with the remembered secrets the space may use in `set`.
    pub config: ShellEnvConfig,
    /// The names in `set` that are remembered secrets.
    pub secrets: BTreeSet<String>,
}

impl Default for SpaceShellEnv {
    fn default() -> Self {
        Self {
            space: GENERAL,
            config: ShellEnvConfig::default(),
            secrets: BTreeSet::new(),
        }
    }
}

impl SpaceShellEnv {
    /// What the user wrote in `config` reaches every space, but outside General no entry the hub
    /// chose another value for, or none. A remembered secret reaches the space that remembers it,
    /// where it wins over any other value, and those it is shared with, where it only fills a
    /// name that is free. `config` still holds the value it had when it was loaded, and it may be
    /// deleted, moved or another one since, so its file is read again.
    pub fn of(config: &ShellEnvConfig, space: &SpaceContext) -> Self {
        let view = space.shown();
        let mut env = Self {
            space: view.space(),
            config: config.clone(),
            secrets: BTreeSet::new(),
        };
        let Some(state) = space.state_dir() else {
            return env;
        };
        if view.space() != GENERAL {
            let chosen = HubLayer::current().choices;
            env.config.set.retain(|name, _| !chosen.contains_key(name));
        }
        env.config.set.retain(|name, _| {
            let remembered = is_remembered_secret(state, name);
            let visible = remembered && view.sees(ItemKind::Secret, name);
            if visible {
                env.secrets.insert(name.clone());
            }
            let loaded = is_remembered(state, &config.written, name);
            !loaded && (visible || !remembered)
        });
        for name in env.secrets.clone() {
            if is_remembered(state, &config.written, &name) {
                env.add(state, &name);
            }
        }
        for shared in view.tree().items() {
            if shared.kind == ItemKind::Secret
                && shared.space == view.space()
                && !env.config.set.contains_key(split_scoped(&shared.item).1)
            {
                env.add(state, &shared.item);
            }
        }
        if view.space() != GENERAL {
            let own = list_remembered_secrets(state, view.space()).unwrap_or_else(|error| {
                warn!(space = %view.space(), %error, "remembered secrets did not list");
                BTreeSet::new()
            });
            for name in own {
                env.add(state, &scoped(view.space(), &name));
            }
        }
        env
    }

    /// Reads the remembered secret `key` as the config reads a `{file:<path>}`.
    fn add(&mut self, state: &StateDir, key: &str) {
        let (_, name) = split_scoped(key);
        let Ok(path) = remembered_path(state, key) else {
            return;
        };
        match read_referenced_file(&path) {
            Ok(value) => {
                self.config.set.insert(name.to_owned(), value);
                self.secrets.insert(name.to_owned());
            }
            Err(FileProblem::Missing) => {}
            Err(error) => warn!(name, %error, "a remembered secret did not load"),
        }
    }
}

/// The space `session` remembers secrets for: the one it is stored under, else the one whoever
/// holds it opened it in, which is `held`. Without a second space that is General, known or not.
pub fn space_of(
    state: &StateDir,
    session: SessionId,
    held: Option<SpaceId>,
) -> Result<SpaceId, SecretError> {
    let database = spaces::open(state).map_err(SpaceError::from)?;
    let spaces = database.spaces();
    match spaces.session_space(session)?.or(held) {
        Some(space) => Ok(space),
        None if spaces.tree()?.is_divided() => Err(SecretError::Undecided),
        None => Ok(GENERAL),
    }
}

/// `{file:<path>}` for the remembered file of `name`.
pub fn remembered_reference(state_dir: &StateDir, name: &str) -> Result<String, SecretError> {
    let path = remembered_path(state_dir, name)?;
    match path.to_str() {
        Some(text) if !text.contains(REFERENCE_FORBIDDEN) && text.trim() == text => {
            Ok(format!("{FILE_OPEN}{text}{REFERENCE_CLOSE}"))
        }
        _ => Err(SecretError::UnreferenceablePath(path)),
    }
}

/// The names `set` holds as remembered secrets: their value is exactly their own reference.
pub fn remembered_names(state_dir: &StateDir, set: &BTreeMap<String, String>) -> Vec<String> {
    set.keys()
        .filter(|name| is_remembered(state_dir, set, name))
        .cloned()
        .collect()
}

fn is_remembered(state_dir: &StateDir, set: &BTreeMap<String, String>, name: &str) -> bool {
    remembered_reference(state_dir, name)
        .is_ok_and(|reference| set.get(name).is_some_and(|value| *value == reference))
}

/// Moves the session's secret to every session of the space `key` names: writes the remembered
/// file, in General points `set` at it, then drops the session copy, whose shell commands read
/// the file until the config reloads. Refuses with [`SecretError::ForeignEntry`] when `set`
/// already holds another value for the name, unless `foreign` is [`ForeignEntry::Replace`].
pub fn remember(
    secrets: &SessionSecrets,
    config: &Path,
    key: &str,
    foreign: ForeignEntry,
) -> Result<(), SecretError> {
    remember_against(secrets, &GlobalShellEnvFile::load(config)?, key, foreign)
}

/// [`remember`] against `file` as it was read, so the config changes only while it still holds
/// what the caller checked.
pub fn remember_against(
    secrets: &SessionSecrets,
    file: &GlobalShellEnvFile,
    key: &str,
    foreign: ForeignEntry,
) -> Result<(), SecretError> {
    let (_, name) = split_scoped(key);
    check_name(name)?;
    let value = secrets
        .value(name)
        .ok_or_else(|| SecretError::NotFound(name.to_owned()))?;
    save_remembered_against(secrets.state_dir(), file, key, &value, foreign)?;
    secrets.note_remembered(key);
    secrets.remove(name)?;
    Ok(())
}

/// Saves `value` as the remembered secret `key`: the file, then in General the `set` reference to
/// it, with [`remember`]'s rule for a `set` entry it does not own. A caller outside any session,
/// such as the web, saves a new secret this way.
pub fn save_remembered(
    state_dir: &StateDir,
    config: &Path,
    key: &str,
    value: &SecretValue,
    foreign: ForeignEntry,
) -> Result<(), SecretError> {
    save_remembered_against(
        state_dir,
        &GlobalShellEnvFile::load(config)?,
        key,
        value,
        foreign,
    )
}

/// [`save_remembered`] against `file` as it was read: the `set` reference commits only while the
/// config still holds what the caller checked. When it does not, the file goes again, unless
/// another writer replaced it or the config now references it.
pub fn save_remembered_against(
    state_dir: &StateDir,
    file: &GlobalShellEnvFile,
    key: &str,
    value: &SecretValue,
    foreign: ForeignEntry,
) -> Result<(), SecretError> {
    let (space, name) = split_scoped(key);
    check_name(name)?;
    value.check()?;
    if space != GENERAL {
        return Ok(save_remembered_secret(state_dir, key, value.expose())?);
    }
    let reference = remembered_reference(state_dir, name)?;
    let current = file.set().get(name);
    let owned = current == Some(&reference);
    if current.is_some() && !owned && foreign == ForeignEntry::Refuse {
        return Err(SecretError::ForeignEntry(name.to_owned()));
    }
    save_remembered_secret(state_dir, name, value.expose())?;
    let written = modified(state_dir, name);
    if !owned
        && let Err(error) = file.apply(ShellEnvEdit::SetValue {
            name: name.to_owned(),
            value: reference.clone(),
        })
    {
        let referenced = GlobalShellEnvFile::load(file.path())
            .is_ok_and(|now| now.set().get(name) == Some(&reference));
        let still_ours = !referenced
            && written.is_some()
            && modified(state_dir, name) == written
            && load_remembered_secret(state_dir, name)?.as_deref() == Some(value.expose());
        if still_ours {
            delete_remembered_secret(state_dir, name)?;
        }
        return Err(error.into());
    }
    Ok(())
}

/// When the remembered file of `name` was last written, `None` without one.
fn modified(state_dir: &StateDir, name: &str) -> Option<SystemTime> {
    let path = remembered_path(state_dir, name).ok()?;
    fs::symlink_metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()
}

/// Moves the remembered secret `key` back to this session alone, with a fresh lifetime: the vault
/// gets the value, then the secret is deleted.
pub fn forget_to_session(
    secrets: &SessionSecrets,
    config: &Path,
    key: &str,
) -> Result<(), SecretError> {
    let state_dir = secrets.state_dir();
    let (_, name) = split_scoped(key);
    secrets.set(name, remembered_value(state_dir, key)?)?;
    delete_remembered(state_dir, config, key)
}

fn remembered_value(state_dir: &StateDir, key: &str) -> Result<SecretValue, SecretError> {
    load_remembered_secret(state_dir, key)?
        .map(SecretValue::new)
        .ok_or_else(|| SecretError::NotFound(split_scoped(key).1.to_owned()))
}

/// Gives the secret `key` names a new value in `scope`. A remembered secret keeps its reference;
/// only its file changes, which the shell commands of every session read from now on.
pub fn replace(
    secrets: &SessionSecrets,
    config: &Path,
    key: &str,
    scope: SecretScope,
    value: SecretValue,
) -> Result<(), SecretError> {
    match scope {
        SecretScope::Session => secrets.set(split_scoped(key).1, value),
        SecretScope::Remembered => {
            replace_remembered(secrets.state_dir(), config, key, &value)?;
            secrets.note_remembered(key);
            Ok(())
        }
    }
}

/// Gives the remembered secret `key` a new value in its file, from outside any session.
pub fn replace_remembered(
    state_dir: &StateDir,
    config: &Path,
    key: &str,
    value: &SecretValue,
) -> Result<(), SecretError> {
    let (space, name) = split_scoped(key);
    check_name(name)?;
    value.check()?;
    let known = if space == GENERAL {
        is_remembered(state_dir, GlobalShellEnvFile::load(config)?.set(), name)
    } else {
        is_remembered_secret(state_dir, key)
    };
    if !known {
        return Err(SecretError::NotFound(name.to_owned()));
    }
    Ok(save_remembered_secret(state_dir, key, value.expose())?)
}

/// Deletes the secret `key` names from `scope`.
pub fn delete(
    secrets: &SessionSecrets,
    config: &Path,
    key: &str,
    scope: SecretScope,
) -> Result<(), SecretError> {
    let (_, name) = split_scoped(key);
    match scope {
        SecretScope::Session if secrets.remove(name)? => Ok(()),
        SecretScope::Session => Err(SecretError::NotFound(name.to_owned())),
        SecretScope::Remembered => delete_remembered(secrets.state_dir(), config, key),
    }
}

/// Deletes the remembered secret `key` from outside any session: whom it is shared with, so that
/// a later secret of its name starts unshared, its `set` entry, then its file.
pub fn delete_remembered(
    state_dir: &StateDir,
    config: &Path,
    key: &str,
) -> Result<(), SecretError> {
    delete_remembered_against(state_dir, &GlobalShellEnvFile::load(config)?, key)
}

/// [`delete_remembered`] against `file` as it was read, so the config changes only while it
/// still holds what the caller checked.
pub fn delete_remembered_against(
    state_dir: &StateDir,
    file: &GlobalShellEnvFile,
    key: &str,
) -> Result<(), SecretError> {
    spaces::open(state_dir)
        .map_err(SpaceError::from)?
        .spaces()
        .forget_item(ItemKind::Secret, key, SPACE_ACTOR)?;
    let referenced = is_remembered(state_dir, file.set(), key);
    if referenced {
        file.apply(ShellEnvEdit::RemoveValue(key.to_owned()))?;
    }
    match delete_remembered_secret(state_dir, key)? || referenced {
        true => Ok(()),
        false => Err(SecretError::NotFound(split_scoped(key).1.to_owned())),
    }
}

/// Moves the remembered secret `key` to the space `into`, which shares it with nobody. Another
/// value `into` already has under that name wins, so the secret then stays where it is.
pub fn move_remembered(
    state_dir: &StateDir,
    config: &Path,
    key: &str,
    into: SpaceId,
) -> Result<(), SecretError> {
    if into == ALL_SPACES {
        return Err(SpaceError::Baseline.into());
    }
    if split_scoped(key).0 == into {
        return remembered_value(state_dir, key).map(drop);
    }
    copy_remembered(state_dir, config, key, into)?;
    delete_remembered(state_dir, config, key)
}

/// A secret of a deleted space that is gone, because the space that has its other things now had
/// its own under that name.
#[derive(Debug, PartialEq, Eq)]
pub struct DroppedSecret {
    pub name: String,
    pub space: SpaceId,
    pub heir: SpaceId,
}

/// Moves what the deleted `space` still remembers to its `heir`, the space that has its other
/// things now. One secret that cannot move holds up no other, and what moved is gone at once, so
/// that a later try brings back nothing the user deleted since.
pub(crate) fn hand_over_remembered(
    state_dir: &StateDir,
    config: &Path,
    space: SpaceId,
    heir: SpaceId,
) -> Result<Vec<DroppedSecret>, SecretError> {
    let mut dropped = Vec::new();
    let mut failed = None;
    for name in list_remembered_secrets(state_dir, space)? {
        let key = scoped(space, &name);
        let moved = copy_remembered(state_dir, config, &key, heir)
            .and_then(|()| Ok(delete_remembered_secret(state_dir, &key)?));
        match moved {
            Ok(_) => {}
            Err(SecretError::Taken(_) | SecretError::ForeignEntry(_)) => {
                dropped.push(DroppedSecret { name, space, heir });
            }
            Err(error) => failed = failed.or(Some(error)),
        }
    }
    if let Some(error) = failed {
        return Err(error);
    }
    delete_space_secrets(state_dir, space)?;
    Ok(dropped)
}

/// [`hand_over_remembered`] for every deleted space that remembers something yet, because a hub
/// deleted it or because an earlier try failed. Only the log can tell of these.
pub fn hand_over_leftovers(database: &SessionDatabase, config: &Path) {
    let left = match spaces_with_secrets(database.state_dir()) {
        Ok(left) => left,
        Err(error) => {
            warn!(%error, "could not look for secrets of deleted spaces");
            return;
        }
    };
    for space in left {
        let handed = match database.spaces().resolve(space) {
            Ok(Some(heir)) if heir != space => {
                hand_over_remembered(database.state_dir(), config, space, heir)
            }
            Ok(_) => continue,
            Err(error) => Err(error.into()),
        };
        match handed {
            Ok(dropped) => {
                for DroppedSecret { name, space, heir } in dropped {
                    warn!(name, %space, %heir, "deleted a secret of a deleted space, whose heir has its own under that name");
                }
            }
            Err(error) => {
                warn!(%error, %space, "could not move the secrets of a deleted space to its heir")
            }
        }
    }
}

/// Whether the space `into` has a secret of its own under the name of the remembered secret
/// `key`, which therefore cannot move there.
pub(crate) fn stays_behind(
    state_dir: &StateDir,
    config: &Path,
    key: &str,
    into: SpaceId,
) -> Result<bool, SecretError> {
    let (_, name) = split_scoped(key);
    match movable(state_dir, key, into) {
        Err(SecretError::Taken(_)) => Ok(true),
        Ok(_) if into == GENERAL => {
            let file = GlobalShellEnvFile::load(config)?;
            let entry = file.set().get(name);
            Ok(entry.is_some() && entry != Some(&remembered_reference(state_dir, name)?))
        }
        moved => moved.map(|_| false),
    }
}

/// The value of the remembered secret `key`, unless `into` remembers another one under its name.
fn movable(state_dir: &StateDir, key: &str, into: SpaceId) -> Result<SecretValue, SecretError> {
    let (_, name) = split_scoped(key);
    let value = remembered_value(state_dir, key)?;
    let own = load_remembered_secret(state_dir, &scoped(into, name))?;
    match own.is_some_and(|own| own != value.expose()) {
        true => Err(SecretError::Taken(name.to_owned())),
        false => Ok(value),
    }
}

fn copy_remembered(
    state_dir: &StateDir,
    config: &Path,
    key: &str,
    into: SpaceId,
) -> Result<(), SecretError> {
    let value = movable(state_dir, key, into)?;
    let target = scoped(into, split_scoped(key).1);
    save_remembered(state_dir, config, &target, &value, ForeignEntry::Refuse)
}

#[cfg(test)]
mod tests {
    use std::fs;
    #[cfg(unix)]
    use std::fs::Permissions;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    use caudra_config::config_file::{CONFIG_FILE, CONFIG_VERSION, load_global_config};
    use caudra_storage::spaces::Access;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::secrets::SecretVaults;
    use crate::spaces::tests::space;

    const NAME: &str = "CLOUDFLARE_API_TOKEN";
    const OTHER_NAME: &str = "HCLOUD_TOKEN";
    const UNSHARED_NAME: &str = "GH_TOKEN";
    const VALUE: &str = "secret-canary-4711";
    const REPLACED: &str = "secret-canary-0815";
    const LENDERS: &str = "secret-canary-2342";
    const FOREIGN: &str = "configured-elsewhere";
    const BORROWER: &str = "Client";
    const LENDER: &str = "Company";
    #[cfg(unix)]
    const READABLE_BY_ALL: u32 = 0o644;

    struct Fixture {
        _temp: TempDir,
        config: PathBuf,
        secrets: SessionSecrets,
    }

    impl Fixture {
        fn new(set: Option<&str>) -> Self {
            let temp = TempDir::new().unwrap();
            let config = temp.path().join(CONFIG_FILE);
            let mut text = format!("version = {CONFIG_VERSION}\n");
            if let Some(value) = set {
                text.push_str(&format!(
                    "\n[agent.shell_env]\nset = {{ {NAME} = \"{value}\" }}\n"
                ));
            }
            fs::write(&config, text).unwrap();
            let state = StateDir::from_path(temp.path().join("state"));
            let secrets = SecretVaults::for_session(&state, SessionId::generate());
            Self {
                _temp: temp,
                config,
                secrets,
            }
        }

        fn saved(set: Option<&str>) -> Self {
            let fixture = Self::new(set);
            fixture
                .secrets
                .set(NAME, SecretValue::new(VALUE.to_owned()))
                .unwrap();
            fixture
        }

        fn state_dir(&self) -> &StateDir {
            self.secrets.state_dir()
        }

        fn set_entry(&self) -> Option<String> {
            GlobalShellEnvFile::load(&self.config)
                .unwrap()
                .set()
                .get(NAME)
                .cloned()
        }

        /// `[agent.shell_env]` as a fresh config load reads it.
        fn shell_env(&self) -> ShellEnvConfig {
            load_global_config(&self.config)
                .unwrap()
                .settings
                .into_config(false)
                .unwrap()
                .agent
                .shell_env
        }

        /// What a fresh config load hands shell commands under `NAME`.
        fn loaded(&self) -> Option<String> {
            self.shell_env().set.get(NAME).cloned()
        }

        fn space(&self, name: &str) -> SpaceId {
            space(self.state_dir(), name)
        }

        fn remember(&self, key: &str, value: &str) {
            let value = SecretValue::new(value.to_owned());
            let state_dir = self.state_dir();
            save_remembered(state_dir, &self.config, key, &value, ForeignEntry::Refuse).unwrap();
        }

        fn remembered(&self, key: &str) -> Option<String> {
            load_remembered_secret(self.state_dir(), key).unwrap()
        }

        fn share(&self, key: &str, with: SpaceId) {
            SessionDatabase::open_state(self.state_dir())
                .unwrap()
                .spaces()
                .share(ItemKind::Secret, key, with, Some(Access::Use), SPACE_ACTOR)
                .unwrap();
        }

        /// What the agents of `space` receive once the config loaded.
        fn received(&self, space: SpaceId) -> SpaceShellEnv {
            let space = SpaceContext::enter(self.state_dir(), None, space).unwrap();
            SpaceShellEnv::of(&self.shell_env(), &space)
        }

        /// As [`Self::received`], as names and values.
        fn values(&self, space: SpaceId) -> Vec<(String, String)> {
            self.received(space).config.set.into_iter().collect()
        }

        fn session_value(&self) -> Option<String> {
            self.secrets
                .value(NAME)
                .map(|value| value.expose().to_owned())
        }

        /// What this session's shell commands receive under `NAME` in `space`, besides the config.
        fn injected(&self, space: SpaceId) -> Option<String> {
            self.secrets
                .overlay(space)
                .into_iter()
                .find(|(name, _)| name == NAME)
                .map(|(_, value)| value.into_string().unwrap())
        }
    }

    /// The state of an ephemeral run holds its sessions, and the spaces are beside it.
    #[test]
    fn a_session_nobody_knows_remembers_nothing_once_there_are_two_spaces() {
        let temp = TempDir::new().unwrap();
        let persistent = StateDir::from_path(temp.path().join("state"));
        let state = StateDir::split(temp.path().join("volatile"), temp.path().join("state"));
        let session = SessionId::generate();
        assert_eq!(space_of(&state, session, None).unwrap(), GENERAL);

        let client = space(&persistent, BORROWER);

        let unknown = space_of(&state, session, None);
        assert!(matches!(unknown, Err(SecretError::Undecided)));
        assert_eq!(space_of(&state, session, Some(client)).unwrap(), client);
    }

    #[test]
    fn a_remembered_secret_reaches_this_sessions_shells_before_the_config_reloads() {
        let fixture = Fixture::saved(None);
        remember(
            &fixture.secrets,
            &fixture.config,
            NAME,
            ForeignEntry::Refuse,
        )
        .unwrap();
        assert_eq!(fixture.injected(GENERAL).as_deref(), Some(VALUE));

        replace(
            &fixture.secrets,
            &fixture.config,
            NAME,
            SecretScope::Remembered,
            SecretValue::new(REPLACED.to_owned()),
        )
        .unwrap();
        assert_eq!(fixture.injected(GENERAL).as_deref(), Some(REPLACED));

        delete(
            &fixture.secrets,
            &fixture.config,
            NAME,
            SecretScope::Remembered,
        )
        .unwrap();
        assert_eq!(fixture.injected(GENERAL), None);
    }

    #[test]
    fn replacing_a_secret_another_session_remembered_reaches_this_sessions_shells_at_once() {
        let fixture = Fixture::saved(None);
        remember(
            &fixture.secrets,
            &fixture.config,
            NAME,
            ForeignEntry::Refuse,
        )
        .unwrap();
        let other = SecretVaults::for_session(fixture.state_dir(), SessionId::generate());

        replace(
            &other,
            &fixture.config,
            NAME,
            SecretScope::Remembered,
            SecretValue::new(REPLACED.to_owned()),
        )
        .unwrap();

        let injected: Vec<_> = other
            .overlay(GENERAL)
            .into_iter()
            .map(|(name, value)| (name, value.into_string().unwrap()))
            .collect();
        assert_eq!(injected, [(NAME.to_owned(), REPLACED.to_owned())]);
    }

    #[test]
    fn remember_then_forget_round_trips_the_value() {
        let fixture = Fixture::saved(None);

        remember(
            &fixture.secrets,
            &fixture.config,
            NAME,
            ForeignEntry::Refuse,
        )
        .unwrap();

        assert_eq!(fixture.session_value(), None);
        assert_eq!(
            fixture.set_entry(),
            Some(remembered_reference(fixture.state_dir(), NAME).unwrap())
        );
        assert_eq!(fixture.loaded().as_deref(), Some(VALUE));
        assert_eq!(
            remembered_names(
                fixture.state_dir(),
                GlobalShellEnvFile::load(&fixture.config).unwrap().set()
            ),
            [NAME]
        );

        forget_to_session(&fixture.secrets, &fixture.config, NAME).unwrap();

        assert_eq!(fixture.session_value().as_deref(), Some(VALUE));
        assert_eq!(fixture.set_entry(), None);
        assert!(!is_remembered_secret(fixture.state_dir(), NAME));
        assert_eq!(fixture.loaded(), None);
    }

    #[test_case(ForeignEntry::Refuse; "refused")]
    #[test_case(ForeignEntry::Replace; "replaced_when_confirmed")]
    fn remember_over_a_foreign_set_entry_asks_first(foreign: ForeignEntry) {
        let fixture = Fixture::saved(Some(FOREIGN));

        let remembered = remember(&fixture.secrets, &fixture.config, NAME, foreign);

        match foreign {
            ForeignEntry::Refuse => {
                assert!(matches!(remembered, Err(SecretError::ForeignEntry(name)) if name == NAME));
                assert_eq!(fixture.set_entry().as_deref(), Some(FOREIGN));
                assert_eq!(fixture.session_value().as_deref(), Some(VALUE));
                assert!(!is_remembered_secret(fixture.state_dir(), NAME));
            }
            ForeignEntry::Replace => {
                remembered.unwrap();
                assert_eq!(fixture.loaded().as_deref(), Some(VALUE));
            }
        }
    }

    #[test]
    fn replace_on_a_remembered_secret_changes_the_file_and_keeps_the_reference() {
        let fixture = Fixture::saved(None);
        remember(
            &fixture.secrets,
            &fixture.config,
            NAME,
            ForeignEntry::Refuse,
        )
        .unwrap();
        let reference = fixture.set_entry();

        replace(
            &fixture.secrets,
            &fixture.config,
            NAME,
            SecretScope::Remembered,
            SecretValue::new(REPLACED.to_owned()),
        )
        .unwrap();

        assert_eq!(fixture.set_entry(), reference);
        assert_eq!(fixture.loaded().as_deref(), Some(REPLACED));
        assert_eq!(fixture.session_value(), None);
    }

    #[test]
    fn delete_on_a_remembered_secret_leaves_a_config_that_loads() {
        let fixture = Fixture::saved(None);
        remember(
            &fixture.secrets,
            &fixture.config,
            NAME,
            ForeignEntry::Refuse,
        )
        .unwrap();

        delete(
            &fixture.secrets,
            &fixture.config,
            NAME,
            SecretScope::Remembered,
        )
        .unwrap();

        assert_eq!(fixture.set_entry(), None);
        assert!(!is_remembered_secret(fixture.state_dir(), NAME));
        assert_eq!(fixture.loaded(), None);
    }

    #[test]
    fn delete_on_a_session_secret_removes_it_and_a_second_delete_finds_nothing() {
        let fixture = Fixture::saved(None);

        delete(
            &fixture.secrets,
            &fixture.config,
            NAME,
            SecretScope::Session,
        )
        .unwrap();

        assert_eq!(fixture.session_value(), None);
        assert!(matches!(
            delete(&fixture.secrets, &fixture.config, NAME, SecretScope::Session),
            Err(SecretError::NotFound(name)) if name == NAME
        ));
    }

    #[test]
    fn replace_on_a_name_that_is_not_remembered_writes_nothing() {
        let fixture = Fixture::new(Some(FOREIGN));

        let replaced = replace(
            &fixture.secrets,
            &fixture.config,
            NAME,
            SecretScope::Remembered,
            SecretValue::new(REPLACED.to_owned()),
        );

        assert!(matches!(replaced, Err(SecretError::NotFound(name)) if name == NAME));
        assert!(!is_remembered_secret(fixture.state_dir(), NAME));
    }

    #[test]
    fn a_secret_saved_outside_any_session_is_remembered_replaced_and_deleted() {
        let fixture = Fixture::new(None);
        let state_dir = fixture.state_dir();

        save_remembered(
            state_dir,
            &fixture.config,
            NAME,
            &SecretValue::new(VALUE.to_owned()),
            ForeignEntry::Refuse,
        )
        .unwrap();
        assert_eq!(fixture.loaded().as_deref(), Some(VALUE));

        replace_remembered(
            state_dir,
            &fixture.config,
            NAME,
            &SecretValue::new(REPLACED.to_owned()),
        )
        .unwrap();
        assert_eq!(fixture.loaded().as_deref(), Some(REPLACED));

        delete_remembered(state_dir, &fixture.config, NAME).unwrap();
        assert_eq!(fixture.set_entry(), None);
        assert!(!is_remembered_secret(state_dir, NAME));
        assert!(matches!(
            delete_remembered(state_dir, &fixture.config, NAME),
            Err(SecretError::NotFound(name)) if name == NAME
        ));
    }

    #[test]
    fn saving_a_remembered_secret_over_a_foreign_set_entry_is_refused() {
        let fixture = Fixture::new(Some(FOREIGN));

        let saved = save_remembered(
            fixture.state_dir(),
            &fixture.config,
            NAME,
            &SecretValue::new(VALUE.to_owned()),
            ForeignEntry::Refuse,
        );

        assert!(matches!(saved, Err(SecretError::ForeignEntry(name)) if name == NAME));
        assert_eq!(fixture.set_entry().as_deref(), Some(FOREIGN));
        assert!(!is_remembered_secret(fixture.state_dir(), NAME));
    }

    #[test]
    fn a_save_against_a_config_changed_since_it_was_read_saves_nothing() {
        let fixture = Fixture::new(None);
        let read = GlobalShellEnvFile::load(&fixture.config).unwrap();
        read.apply(ShellEnvEdit::SetValue {
            name: OTHER_NAME.to_owned(),
            value: FOREIGN.to_owned(),
        })
        .unwrap();

        let saved = save_remembered_against(
            fixture.state_dir(),
            &read,
            NAME,
            &SecretValue::new(VALUE.to_owned()),
            ForeignEntry::Refuse,
        );

        assert!(saved.is_err());
        assert_eq!(fixture.set_entry(), None);
        assert!(!is_remembered_secret(fixture.state_dir(), NAME));
    }

    #[test]
    fn a_losing_save_keeps_the_file_the_winners_reference_reads() {
        let fixture = Fixture::new(None);
        let read = GlobalShellEnvFile::load(&fixture.config).unwrap();
        let value = |text: &str| SecretValue::new(text.to_owned());
        save_remembered(
            fixture.state_dir(),
            &fixture.config,
            NAME,
            &value(VALUE),
            ForeignEntry::Refuse,
        )
        .unwrap();

        let lost = save_remembered_against(
            fixture.state_dir(),
            &read,
            NAME,
            &value(REPLACED),
            ForeignEntry::Refuse,
        );

        assert!(lost.is_err());
        assert_eq!(
            fixture.set_entry(),
            Some(remembered_reference(fixture.state_dir(), NAME).unwrap())
        );
        assert!(fixture.loaded().is_some());
    }

    fn entry(name: &str, value: &str) -> (String, String) {
        (name.to_owned(), value.to_owned())
    }

    #[test]
    fn a_space_gets_own_and_shared_secrets_not_generals() {
        let fixture = Fixture::new(None);
        let [borrower, lender] = [BORROWER, LENDER].map(|name| fixture.space(name));
        fixture.remember(NAME, VALUE);
        fixture.remember(&scoped(borrower, OTHER_NAME), REPLACED);
        for name in [NAME, OTHER_NAME, UNSHARED_NAME] {
            fixture.remember(&scoped(lender, name), LENDERS);
        }
        for name in [NAME, OTHER_NAME] {
            fixture.share(&scoped(lender, name), borrower);
        }

        assert_eq!(
            fixture.values(borrower),
            [entry(NAME, LENDERS), entry(OTHER_NAME, REPLACED)]
        );
        let secrets = fixture.received(borrower).secrets;
        assert_eq!(secrets, [NAME, OTHER_NAME].map(str::to_owned).into());
    }

    #[test]
    fn general_without_shares_keeps_its_environment() {
        let fixture = Fixture::new(Some(FOREIGN));
        let lender = fixture.space(LENDER);
        fixture.remember(OTHER_NAME, VALUE);
        fixture.remember(&scoped(lender, UNSHARED_NAME), LENDERS);

        assert_eq!(
            fixture.values(GENERAL),
            [entry(NAME, FOREIGN), entry(OTHER_NAME, VALUE)]
        );
        let secrets = fixture.received(GENERAL).secrets;
        assert_eq!(secrets, [OTHER_NAME.to_owned()].into());
    }

    #[test]
    fn a_user_written_entry_reaches_every_space() {
        let fixture = Fixture::new(Some(FOREIGN));
        let [borrower, lender] = [BORROWER, LENDER].map(|name| fixture.space(name));
        fixture.remember(&scoped(lender, NAME), LENDERS);
        fixture.share(&scoped(lender, NAME), borrower);
        assert_eq!(fixture.values(borrower), [entry(NAME, FOREIGN)]);

        fixture.remember(&scoped(borrower, NAME), VALUE);
        assert_eq!(fixture.values(borrower), [entry(NAME, VALUE)]);
    }

    #[test]
    fn saving_outside_general_leaves_the_config_alone() {
        let fixture = Fixture::saved(Some(FOREIGN));
        let key = scoped(SpaceId::generate(), NAME);

        remember(
            &fixture.secrets,
            &fixture.config,
            &key,
            ForeignEntry::Refuse,
        )
        .unwrap();

        assert_eq!(fixture.set_entry().as_deref(), Some(FOREIGN));
        assert_eq!(fixture.remembered(&key).as_deref(), Some(VALUE));
        assert_eq!(fixture.session_value(), None);
    }

    #[test]
    fn a_secret_moves_to_another_space_and_back() {
        let fixture = Fixture::new(None);
        let lender = fixture.space(LENDER);
        fixture.remember(NAME, VALUE);

        move_remembered(fixture.state_dir(), &fixture.config, NAME, lender).unwrap();
        assert_eq!(fixture.set_entry(), None);
        assert_eq!(fixture.values(GENERAL), []);
        assert_eq!(fixture.values(lender), [entry(NAME, VALUE)]);

        let key = scoped(lender, NAME);
        move_remembered(fixture.state_dir(), &fixture.config, &key, GENERAL).unwrap();
        assert_eq!(fixture.values(GENERAL), [entry(NAME, VALUE)]);
        assert_eq!(fixture.values(lender), []);
    }

    #[test_case(|_| GENERAL; "general")]
    #[test_case(|lender| lender; "another_space")]
    fn a_secret_moved_to_its_own_space_stays(of: fn(SpaceId) -> SpaceId) {
        let fixture = Fixture::new(None);
        let space = of(fixture.space(LENDER));
        let key = scoped(space, NAME);
        fixture.remember(&key, VALUE);
        let set = fixture.set_entry();

        move_remembered(fixture.state_dir(), &fixture.config, &key, space).unwrap();

        assert_eq!(fixture.values(space), [entry(NAME, VALUE)]);
        assert_eq!(fixture.set_entry(), set);
    }

    #[test]
    fn a_secret_does_not_move_to_all_spaces() {
        let fixture = Fixture::new(None);
        fixture.remember(NAME, VALUE);

        let moved = move_remembered(fixture.state_dir(), &fixture.config, NAME, ALL_SPACES);

        assert!(matches!(
            moved,
            Err(SecretError::Space(SpaceError::Baseline))
        ));
        assert_eq!(fixture.values(GENERAL), [entry(NAME, VALUE)]);
    }

    #[test]
    fn a_moved_secret_leaves_the_sessions_that_loaded_it_before() {
        let fixture = Fixture::new(None);
        let [borrower, lender] = [BORROWER, LENDER].map(|name| fixture.space(name));
        fixture.remember(NAME, VALUE);
        let loaded = fixture.shell_env();

        move_remembered(fixture.state_dir(), &fixture.config, NAME, lender).unwrap();

        let received = [GENERAL, borrower, lender].map(|space| {
            let space = SpaceContext::enter(fixture.state_dir(), None, space).unwrap();
            SpaceShellEnv::of(&loaded, &space)
                .config
                .set
                .contains_key(NAME)
        });
        assert_eq!(received, [false, false, true]);
    }

    #[test]
    fn a_name_used_anew_brings_no_session_the_value_it_loaded_before() {
        const PASTED: &str = "\n";
        let fixture = Fixture::new(None);
        let [borrower, lender] = [BORROWER, LENDER].map(|name| fixture.space(name));
        fixture.remember(NAME, VALUE);
        let loaded = fixture.shell_env();

        move_remembered(fixture.state_dir(), &fixture.config, NAME, lender).unwrap();
        save_remembered_secret(fixture.state_dir(), NAME, &format!("{REPLACED}{PASTED}")).unwrap();
        fixture.share(NAME, borrower);

        let received = [GENERAL, borrower, lender].map(|space| {
            let space = SpaceContext::enter(fixture.state_dir(), None, space).unwrap();
            SpaceShellEnv::of(&loaded, &space).config.set.remove(NAME)
        });
        let expected = [REPLACED, REPLACED, VALUE].map(|value| Some(value.to_owned()));
        assert_eq!(received, expected);
    }

    /// A state directory copied by hand may lose the modes of its files.
    #[cfg(unix)]
    #[test]
    fn a_secret_that_others_may_read_still_arrives() {
        let fixture = Fixture::new(None);
        fixture.remember(NAME, VALUE);
        let path = remembered_path(fixture.state_dir(), NAME).unwrap();
        fs::set_permissions(path, Permissions::from_mode(READABLE_BY_ALL)).unwrap();
        assert_eq!(fixture.values(GENERAL), [entry(NAME, VALUE)]);
    }

    #[test]
    fn a_session_moved_out_of_general_leaves_its_secret_there() {
        let fixture = Fixture::saved(None);
        remember(
            &fixture.secrets,
            &fixture.config,
            NAME,
            ForeignEntry::Refuse,
        )
        .unwrap();

        let received = [GENERAL, fixture.space(BORROWER)].map(|space| fixture.injected(space));

        assert_eq!(received, [Some(VALUE.to_owned()), None]);
    }

    #[test]
    fn moving_a_secret_keeps_the_targets_value() {
        let fixture = Fixture::new(Some(FOREIGN));
        let lender = fixture.space(LENDER);
        fixture.remember(OTHER_NAME, VALUE);
        for name in [NAME, OTHER_NAME, UNSHARED_NAME] {
            fixture.remember(&scoped(lender, name), LENDERS);
        }
        let own = |name| scoped(lender, name);

        let foreign = move_remembered(fixture.state_dir(), &fixture.config, &own(NAME), GENERAL);
        assert!(matches!(foreign, Err(SecretError::ForeignEntry(name)) if name == NAME));
        let taken = move_remembered(
            fixture.state_dir(),
            &fixture.config,
            &own(OTHER_NAME),
            GENERAL,
        );
        assert!(matches!(taken, Err(SecretError::Taken(name)) if name == OTHER_NAME));
        assert_eq!(
            fixture.remembered(&own(OTHER_NAME)).as_deref(),
            Some(LENDERS)
        );

        // As a move that stopped after its copy leaves it.
        fixture.remember(UNSHARED_NAME, LENDERS);
        let database = SessionDatabase::open_state(fixture.state_dir()).unwrap();
        let spaces = database.spaces();
        spaces.delete(lender, GENERAL, SPACE_ACTOR).unwrap();
        let dropped =
            hand_over_remembered(fixture.state_dir(), &fixture.config, lender, GENERAL).unwrap();
        let dropped: BTreeSet<&str> = dropped.iter().map(|secret| secret.name.as_str()).collect();
        assert_eq!(dropped, [NAME, OTHER_NAME].into());
        assert_eq!(
            fixture.values(GENERAL),
            [
                entry(NAME, FOREIGN),
                entry(UNSHARED_NAME, LENDERS),
                entry(OTHER_NAME, VALUE)
            ]
        );
        assert_eq!(fixture.remembered(&own(NAME)), None);
    }

    #[test]
    fn a_deleted_secrets_name_starts_unshared() {
        let fixture = Fixture::new(None);
        let [borrower, lender] = [BORROWER, LENDER].map(|name| fixture.space(name));
        let key = scoped(lender, NAME);
        fixture.remember(&key, LENDERS);
        fixture.share(&key, borrower);
        assert_eq!(fixture.values(borrower), [entry(NAME, LENDERS)]);

        delete_remembered(fixture.state_dir(), &fixture.config, &key).unwrap();
        fixture.remember(&key, REPLACED);

        assert_eq!(fixture.values(borrower), []);
    }
}
