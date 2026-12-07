//! Moves a secret between this session and every session. The secret card and the `/env` editor
//! both call these, so each move runs in one place. A remembered secret is a file under the
//! state directory plus `[agent.shell_env] set NAME = "{file:<path>}"` in the global
//! `caudra.toml`, and the two change in an order that never leaves the reference pointing at a
//! missing file, which would fail the config load.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::SystemTime;

use caudra_config::interpolation::FILE_OPEN;
use caudra_config::shell_env::{GlobalShellEnvFile, ShellEnvEdit};
use caudra_storage::StateDir;
use caudra_storage::secrets::{
    delete_remembered_secret, load_remembered_secret, remembered_path, save_remembered_secret,
};

use super::{SecretError, SecretScope, SecretValue, SessionSecrets, check_name};

const REFERENCE_CLOSE: char = '}';
const REFERENCE_FORBIDDEN: &[char] = &['{', '}'];

/// What [`remember`] does with a `set` entry under the same name that is not its own reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForeignEntry {
    Refuse,
    Replace,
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

/// Moves the session's `name` to every session: writes the remembered file, points `set` at it,
/// then drops the session copy, whose shell commands read the file until the config reloads.
/// Refuses with [`SecretError::ForeignEntry`] when `set` already holds another value for `name`,
/// unless `foreign` is [`ForeignEntry::Replace`].
pub fn remember(
    secrets: &SessionSecrets,
    config: &Path,
    name: &str,
    foreign: ForeignEntry,
) -> Result<(), SecretError> {
    remember_against(secrets, &GlobalShellEnvFile::load(config)?, name, foreign)
}

/// [`remember`] against `file` as it was read, so the config changes only while it still holds
/// what the caller checked.
pub fn remember_against(
    secrets: &SessionSecrets,
    file: &GlobalShellEnvFile,
    name: &str,
    foreign: ForeignEntry,
) -> Result<(), SecretError> {
    check_name(name)?;
    let value = secrets
        .value(name)
        .ok_or_else(|| SecretError::NotFound(name.to_owned()))?;
    save_remembered_against(secrets.state_dir(), file, name, &value, foreign)?;
    secrets.note_remembered(name);
    secrets.remove(name)?;
    Ok(())
}

/// Saves `value` as the remembered secret `name` of every session: the file, then the `set`
/// reference to it, with [`remember`]'s rule for a `set` entry it does not own. A caller outside
/// any session, such as the web, saves a new secret this way.
pub fn save_remembered(
    state_dir: &StateDir,
    config: &Path,
    name: &str,
    value: &SecretValue,
    foreign: ForeignEntry,
) -> Result<(), SecretError> {
    save_remembered_against(
        state_dir,
        &GlobalShellEnvFile::load(config)?,
        name,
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
    name: &str,
    value: &SecretValue,
    foreign: ForeignEntry,
) -> Result<(), SecretError> {
    check_name(name)?;
    value.check()?;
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

/// Moves the remembered `name` back to this session alone, with a fresh lifetime: the vault gets
/// the value, then the `set` entry goes, then the file.
pub fn forget_to_session(
    secrets: &SessionSecrets,
    config: &Path,
    name: &str,
) -> Result<(), SecretError> {
    let state_dir = secrets.state_dir();
    let value = load_remembered_secret(state_dir, name)?
        .ok_or_else(|| SecretError::NotFound(name.to_owned()))?;
    secrets.set(name, SecretValue::new(value))?;
    let file = GlobalShellEnvFile::load(config)?;
    if is_remembered(state_dir, file.set(), name) {
        file.apply(ShellEnvEdit::RemoveValue(name.to_owned()))?;
    }
    delete_remembered_secret(state_dir, name)?;
    Ok(())
}

/// Gives `name` a new value in `scope`. A remembered secret keeps its reference; only its file
/// changes, which this session's shell commands read from now on and other sessions at their
/// next config load.
pub fn replace(
    secrets: &SessionSecrets,
    config: &Path,
    name: &str,
    scope: SecretScope,
    value: SecretValue,
) -> Result<(), SecretError> {
    match scope {
        SecretScope::Session => secrets.set(name, value),
        SecretScope::Remembered => {
            replace_remembered(secrets.state_dir(), config, name, &value)?;
            secrets.note_remembered(name);
            Ok(())
        }
    }
}

/// Gives the remembered secret `name` a new value in its file, from outside any session.
pub fn replace_remembered(
    state_dir: &StateDir,
    config: &Path,
    name: &str,
    value: &SecretValue,
) -> Result<(), SecretError> {
    check_name(name)?;
    value.check()?;
    if !is_remembered(state_dir, GlobalShellEnvFile::load(config)?.set(), name) {
        return Err(SecretError::NotFound(name.to_owned()));
    }
    Ok(save_remembered_secret(state_dir, name, value.expose())?)
}

/// Deletes `name` from `scope`. A remembered secret loses its `set` entry before its file.
pub fn delete(
    secrets: &SessionSecrets,
    config: &Path,
    name: &str,
    scope: SecretScope,
) -> Result<(), SecretError> {
    match scope {
        SecretScope::Session if secrets.remove(name)? => Ok(()),
        SecretScope::Session => Err(SecretError::NotFound(name.to_owned())),
        SecretScope::Remembered => delete_remembered(secrets.state_dir(), config, name),
    }
}

/// Deletes the remembered secret `name` from outside any session: its `set` entry, then its
/// file.
pub fn delete_remembered(
    state_dir: &StateDir,
    config: &Path,
    name: &str,
) -> Result<(), SecretError> {
    delete_remembered_against(state_dir, &GlobalShellEnvFile::load(config)?, name)
}

/// [`delete_remembered`] against `file` as it was read, so the config changes only while it
/// still holds what the caller checked.
pub fn delete_remembered_against(
    state_dir: &StateDir,
    file: &GlobalShellEnvFile,
    name: &str,
) -> Result<(), SecretError> {
    let referenced = is_remembered(state_dir, file.set(), name);
    if referenced {
        file.apply(ShellEnvEdit::RemoveValue(name.to_owned()))?;
    }
    match delete_remembered_secret(state_dir, name)? || referenced {
        true => Ok(()),
        false => Err(SecretError::NotFound(name.to_owned())),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use caudra_config::config_file::{CONFIG_FILE, CONFIG_VERSION, load_global_config};
    use caudra_storage::id::SessionId;
    use caudra_storage::secrets::is_remembered_secret;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::secrets::SecretVaults;

    const NAME: &str = "CLOUDFLARE_API_TOKEN";
    const OTHER_NAME: &str = "HCLOUD_TOKEN";
    const VALUE: &str = "secret-canary-4711";
    const REPLACED: &str = "secret-canary-0815";
    const FOREIGN: &str = "configured-elsewhere";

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

        /// What a fresh config load hands shell commands under `NAME`.
        fn loaded(&self) -> Option<String> {
            load_global_config(&self.config)
                .unwrap()
                .settings
                .into_config(false)
                .unwrap()
                .agent
                .shell_env
                .set
                .get(NAME)
                .cloned()
        }

        fn session_value(&self) -> Option<String> {
            self.secrets
                .value(NAME)
                .map(|value| value.expose().to_owned())
        }

        /// What this session's shell commands receive under `NAME`, besides the config.
        fn injected(&self) -> Option<String> {
            self.secrets
                .overlay()
                .into_iter()
                .find(|(name, _)| name == NAME)
                .map(|(_, value)| value.into_string().unwrap())
        }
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
        assert_eq!(fixture.injected().as_deref(), Some(VALUE));

        replace(
            &fixture.secrets,
            &fixture.config,
            NAME,
            SecretScope::Remembered,
            SecretValue::new(REPLACED.to_owned()),
        )
        .unwrap();
        assert_eq!(fixture.injected().as_deref(), Some(REPLACED));

        delete(
            &fixture.secrets,
            &fixture.config,
            NAME,
            SecretScope::Remembered,
        )
        .unwrap();
        assert_eq!(fixture.injected(), None);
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
            .overlay()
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
}
