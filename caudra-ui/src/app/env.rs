//! `/env` from the app's side: the reads and writes the modal hands to a background thread so the
//! interface never waits on a file.

use std::mem;
use std::path::{Path, PathBuf};

use caudra_agent::secrets::scope::{delete, forget_to_session, remember, replace, space_of};
use caudra_agent::secrets::{SecretError, SecretScope, SecretVaults, SessionSecrets};
use caudra_config::shell_env::{GlobalShellEnvFile, ShellEnvEdit};
use caudra_storage::id::SpaceId;
use caudra_storage::spaces::scoped;
use flume::{Receiver, TryRecvError};

use super::App;
use crate::components::env_modal::{EnvAction, EnvReply, EnvRequest, LocalEnvironment, SecretEdit};
use crate::components::{Action, Overlay};
use crate::repaint::Dirty;

const NO_CONFIG_DIRECTORY: &str =
    "Caudra cannot resolve its configuration directory, so there is no global caudra.toml to edit.";
const WORKER_STOPPED: &str = "The background read stopped before it answered; reopen /env.";
const MOVED: &str = "This session works in another space now. Nothing was changed, and the list shows the secrets of that space.";

/// What `/env` edits for this session, and the work it has in flight.
pub(crate) struct ShellEnvLink {
    /// The global `caudra.toml` the modal reads and writes.
    pub(crate) config_path: Option<PathBuf>,
    pub(super) reply: Option<Receiver<Completion>>,
    /// A remembered secret's file changed, which no config watcher sees, so the settings that
    /// resolve its `{file:…}` reference are read again.
    settings_stale: bool,
}

impl Default for ShellEnvLink {
    fn default() -> Self {
        Self {
            config_path: caudra_config::global_config_path(),
            reply: None,
            settings_stale: false,
        }
    }
}

pub(super) struct Completion {
    reply: EnvReply,
    settings_stale: bool,
}

enum Effect {
    LoadLocal {
        path: Option<PathBuf>,
    },
    EditLocal {
        file: Box<GlobalShellEnvFile>,
        edit: ShellEnvEdit,
    },
    EditSecret {
        path: Option<PathBuf>,
        edit: SecretEdit,
        /// The space whose secrets the user saw.
        listed: Option<SpaceId>,
    },
}

impl App {
    pub(super) fn open_env(&mut self) -> Vec<Action> {
        let action = self.env_modal.open();
        self.handle_env_action(action)
    }

    pub(super) fn open_secrets(&mut self) -> Vec<Action> {
        let action = self.env_modal.open_secrets();
        self.handle_env_action(action)
    }

    /// Whether a remembered secret changed since the settings were last read, which clears it.
    pub(crate) fn take_settings_stale(&mut self) -> bool {
        mem::take(&mut self.shell_env.settings_stale)
    }

    /// The vault the agent of the current session uses, keyed by its root session, so it
    /// follows every switch, resume and new session.
    fn session_secrets(&self) -> SessionSecrets {
        SecretVaults::for_session(&self.storage, self.state.session.id)
    }

    pub(super) fn handle_env_action(&mut self, action: EnvAction) -> Vec<Action> {
        match action {
            EnvAction::Consumed => {}
            EnvAction::Close => {
                self.env_modal.close();
                self.shell_env.reply = None;
            }
            EnvAction::Copy(text) => self.copy_to_clipboard(&text),
            EnvAction::Request(request) => self.start_env_request(request),
        }
        Vec::new()
    }

    /// Runs `request` in the space the session is stored under now, which another process may have
    /// changed since the tab opened.
    fn start_env_request(&mut self, request: EnvRequest) {
        let link = &self.shell_env;
        let effect = match request {
            EnvRequest::LoadLocal => Effect::LoadLocal {
                path: link.config_path.clone(),
            },
            EnvRequest::EditLocal { file, edit } => Effect::EditLocal { file, edit },
            EnvRequest::Secret(edit) => Effect::EditSecret {
                path: link.config_path.clone(),
                edit,
                listed: self.env_modal.listed_space(),
            },
        };
        let vault = self.session_secrets();
        let session = &self.state.session;
        let (session, held) = (session.id, session.space());
        let (sender, receiver) = flume::bounded(1);
        smol::unblock(move || {
            let completion = match space_of(vault.state_dir(), session, held) {
                Ok(space) => run(effect, &vault, space),
                Err(error) => unavailable(error.to_string()),
            };
            let _ = sender.send(completion);
        })
        .detach();
        self.shell_env.reply = Some(receiver);
    }

    pub(super) fn poll_env(&mut self) -> Dirty {
        let Some(receiver) = &self.shell_env.reply else {
            return Dirty::NO;
        };
        let completion = match receiver.try_recv() {
            Ok(completion) => completion,
            Err(TryRecvError::Empty) => return Dirty::NO,
            Err(TryRecvError::Disconnected) => unavailable(WORKER_STOPPED),
        };
        self.shell_env.reply = None;
        self.receive_env(completion);
        Dirty::YES
    }

    fn receive_env(&mut self, completion: Completion) {
        self.shell_env.settings_stale |= completion.settings_stale;
        self.env_modal.receive(completion.reply);
    }

    /// Waits for the work `/env` handed off, for tests that read what it wrote.
    #[cfg(test)]
    pub(crate) fn finish_env_work(&mut self) {
        if let Some(receiver) = self.shell_env.reply.take() {
            let completion = receiver
                .recv()
                .unwrap_or_else(|_| unavailable(WORKER_STOPPED));
            self.receive_env(completion);
        }
    }
}

/// Shows `reason` in place of the environment.
fn unavailable(reason: impl Into<String>) -> Completion {
    local(EnvReply::Local {
        environment: Err(reason.into()),
        error: None,
    })
}

fn run(effect: Effect, vault: &SessionSecrets, space: SpaceId) -> Completion {
    match effect {
        Effect::LoadLocal { path } => local(load_local(path, vault, space, None)),
        Effect::EditLocal { file, edit } => local(edit_local(&file, edit, vault, space)),
        Effect::EditSecret { path, listed, .. } if listed != Some(space) => {
            local(load_local(path, vault, space, Some(MOVED.to_owned())))
        }
        Effect::EditSecret { path, edit, .. } => edit_secret(path, vault, space, edit),
    }
}

fn local(reply: EnvReply) -> Completion {
    Completion {
        reply,
        settings_stale: false,
    }
}

fn load_local(
    path: Option<PathBuf>,
    vault: &SessionSecrets,
    space: SpaceId,
    error: Option<String>,
) -> EnvReply {
    EnvReply::Local {
        environment: path
            .ok_or_else(|| NO_CONFIG_DIRECTORY.to_owned())
            .and_then(|path| capture(&path, vault, space)),
        error,
    }
}

fn capture(
    path: &Path,
    vault: &SessionSecrets,
    space: SpaceId,
) -> Result<Box<LocalEnvironment>, String> {
    GlobalShellEnvFile::load(path)
        .map(|file| Box::new(LocalEnvironment::capture(file, vault, space)))
        .map_err(|error| error.to_string())
}

/// A refused write reloads the file, so a conflict shows what is there now.
fn edit_local(
    file: &GlobalShellEnvFile,
    edit: ShellEnvEdit,
    vault: &SessionSecrets,
    space: SpaceId,
) -> EnvReply {
    match file.apply(edit) {
        Ok(saved) => EnvReply::Local {
            environment: Ok(Box::new(LocalEnvironment::capture(saved, vault, space))),
            error: None,
        },
        Err(error) => EnvReply::Local {
            environment: capture(file.path(), vault, space),
            error: Some(error.to_string()),
        },
    }
}

/// Runs one secret write, then lists the environment as it reads now, whatever happened.
fn edit_secret(
    path: Option<PathBuf>,
    vault: &SessionSecrets,
    space: SpaceId,
    edit: SecretEdit,
) -> Completion {
    let Some(path) = path else {
        return unavailable(NO_CONFIG_DIRECTORY);
    };
    let remembered_file = matches!(
        edit,
        SecretEdit::Save {
            scope: SecretScope::Remembered,
            ..
        }
    );
    let key = |name: &str| scoped(space, name);
    let written = match edit {
        SecretEdit::Save { name, scope, value } => replace(vault, &path, &key(&name), scope, value),
        SecretEdit::Delete { name, scope } => delete(vault, &path, &key(&name), scope),
        SecretEdit::Move {
            name,
            from: SecretScope::Session,
            foreign,
        } => remember(vault, &path, &key(&name), foreign),
        SecretEdit::Move {
            name,
            from: SecretScope::Remembered,
            ..
        } => forget_to_session(vault, &path, &key(&name)),
        SecretEdit::Extend { name } => vault.extend(&name),
    };
    let settings_stale = remembered_file && written.is_ok();
    let environment = capture(&path, vault, space);
    let reply = match written {
        Ok(()) => EnvReply::Local {
            environment,
            error: None,
        },
        Err(SecretError::ForeignEntry(name)) => EnvReply::ForeignEntry { environment, name },
        Err(error) => EnvReply::Local {
            environment,
            error: Some(error.to_string()),
        },
    };
    Completion {
        reply,
        settings_stale,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use caudra_agent::secrets::scope::ForeignEntry;
    use caudra_agent::secrets::{SESSION_SECRET_TTL, SecretValue};
    use caudra_config::config_file::{CONFIG_FILE, CONFIG_VERSION};
    use caudra_storage::StateDir;
    use caudra_storage::id::SessionId;
    use caudra_storage::spaces::GENERAL;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    const NAME: &str = "CLOUDFLARE_API_TOKEN";
    const GENERALS: &str = "GH_TOKEN";
    const VALUE: &str = "secret-canary-4711";
    const FOREIGN: &str = "configured-elsewhere";

    #[test_case(ForeignEntry::Refuse ; "asked_first")]
    #[test_case(ForeignEntry::Replace ; "replaced_once_confirmed")]
    fn remembering_over_a_set_entry_the_user_wrote_needs_a_confirm(foreign: ForeignEntry) {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join(CONFIG_FILE);
        fs::write(
            &path,
            format!("version = {CONFIG_VERSION}\n\n[agent.shell_env]\nset = {{ {NAME} = \"{FOREIGN}\" }}\n"),
        )
        .unwrap();
        let state = StateDir::from_path(temp.path().join("state"));
        let vault = SecretVaults::for_session(&state, SessionId::generate());
        vault.set(NAME, SecretValue::new(VALUE.to_owned())).unwrap();

        let completion = edit_secret(
            Some(path),
            &vault,
            GENERAL,
            SecretEdit::Move {
                name: NAME.to_owned(),
                from: SecretScope::Session,
                foreign,
            },
        );

        let secrets = match (foreign, completion.reply) {
            (ForeignEntry::Refuse, EnvReply::ForeignEntry { environment, name }) => {
                assert_eq!(name, NAME);
                assert!(vault.contains(NAME));
                environment.unwrap().secrets
            }
            (
                ForeignEntry::Replace,
                EnvReply::Local {
                    environment,
                    error: None,
                },
            ) => {
                assert!(!vault.contains(NAME));
                environment.unwrap().secrets
            }
            _ => panic!("unexpected reply"),
        };
        let [listed] = secrets.try_into().unwrap();
        let scope = match foreign {
            ForeignEntry::Refuse => SecretScope::Session,
            ForeignEntry::Replace => SecretScope::Remembered,
        };
        assert_eq!((listed.name.as_str(), listed.scope), (NAME, scope));
        assert!(!completion.settings_stale);
    }

    /// General remembers `GENERALS` and the session, in another space, moves `NAME` there.
    #[test]
    fn a_space_lists_its_own_remembered_secrets_and_not_generals() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join(CONFIG_FILE);
        fs::write(&path, format!("version = {CONFIG_VERSION}\n")).unwrap();
        let state = StateDir::from_path(temp.path().join("state"));
        let vault = SecretVaults::for_session(&state, SessionId::generate());
        for name in [GENERALS, NAME] {
            vault.set(name, SecretValue::new(VALUE.to_owned())).unwrap();
        }
        remember(&vault, &path, GENERALS, ForeignEntry::Refuse).unwrap();

        let completion = edit_secret(
            Some(path),
            &vault,
            SpaceId::generate(),
            SecretEdit::Move {
                name: NAME.to_owned(),
                from: SecretScope::Session,
                foreign: ForeignEntry::Refuse,
            },
        );

        let EnvReply::Local {
            environment,
            error: None,
        } = completion.reply
        else {
            panic!("unexpected reply");
        };
        let environment = environment.unwrap();
        let [listed] = environment.secrets.try_into().unwrap();
        assert_eq!(
            (listed.name.as_str(), listed.scope),
            (NAME, SecretScope::Remembered)
        );
        assert_eq!(environment.references, [GENERALS]);
    }

    #[test]
    fn extending_lists_the_later_expiry() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join(CONFIG_FILE);
        fs::write(&path, format!("version = {CONFIG_VERSION}\n")).unwrap();
        let state = StateDir::from_path(temp.path().join("state"));
        let vault = SecretVaults::for_session(&state, SessionId::generate());
        vault.set(NAME, SecretValue::new(VALUE.to_owned())).unwrap();
        let [before] = vault.listing().try_into().unwrap();

        let completion = edit_secret(
            Some(path),
            &vault,
            GENERAL,
            SecretEdit::Extend {
                name: NAME.to_owned(),
            },
        );

        let EnvReply::Local {
            environment,
            error: None,
        } = completion.reply
        else {
            panic!("unexpected reply");
        };
        let [listed] = environment.unwrap().secrets.try_into().unwrap();
        assert_eq!(
            listed.expires_at,
            before
                .expires_at
                .map(|expires_at| expires_at + SESSION_SECRET_TTL)
        );
    }
}
