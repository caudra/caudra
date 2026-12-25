//! The Local tab: what Caudra can see, what `[agent.shell_env]` forwards of it, and why the rest
//! stays behind.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use caudra_agent::env_report::{
    Forwarding, HostVariable, HubUse, PassMatches, Unforwardable, forwarding, host_environment,
    hub_rows, is_forwardable, pass_matches,
};
use caudra_agent::lent_env::{HubLayer, LentRow};
use caudra_agent::secrets::scope::remembered_names;
use caudra_agent::secrets::{SecretListing, SecretScope, SessionSecrets};
use caudra_agent::spaces;
use caudra_config::EnvSource;
use caudra_config::interpolation::holds_reference;
use caudra_config::shell_env::GlobalShellEnvFile;
use caudra_providers::catalog_providers;
use caudra_storage::id::SpaceId;
use caudra_storage::secrets::list_remembered_secrets;
use caudra_storage::spaces::GENERAL;
use tracing::warn;
use workcell_tool_contract::shell_env::{EnvPattern, looks_secret};

use crate::components::escape_terminal_controls;

use super::lent::{LEND_ONLY_BADGE, lend_only_note};
use super::rows::{
    BUILT_IN_NOTE, BUILT_IN_STATE, EnvRow, FORWARDED_SECTION, INVALID_STATE, PASS_STATE,
    PATTERN_SECTION, RowAction, names_state, via, via_note,
};

pub(super) const SET_SECTION: &str = "Set by config";
pub(super) const NOT_FORWARDED_SECTION: &str = "Not forwarded";
pub(super) const NOT_FORWARDABLE_SECTION: &str = "Not forwardable";
pub(super) const CONFIG_BADGE: &str = "config";
pub(super) const PROCESS_BADGE: &str = "process";
pub(super) const GLOBAL_ENV_BADGE: &str = "global .env";
pub(super) const PROJECT_ENV_BADGE: &str = "project .env";
pub(super) const HOST_PANE_STATE: &str = "host pane";
pub(super) const SET_STATE: &str = "set";
pub(super) const UNSET_STATE: &str = "unset";
pub(super) const PROJECT_STATE: &str = "repository";
pub(super) const STARTUP_STATE: &str = "Bash startup";
pub(super) const PROJECT_NOTE: &str =
    "Set by this project's .env; repositories cannot choose forwarded values.";
pub(super) const STARTUP_NOTE: &str =
    "Decides how Bash starts, so no shell command can receive it.";
const INVALID_NAME_NOTE: &str = "Not a name a shell variable can have.";
const HOST_PANE_NOTE: &str =
    "Herdr and Orca pane variables reach every command run in their panes.";

/// The global config as written, every variable this process sees, with the provider
/// credential names a forward should ask about first, and the session's secrets by name.
pub(crate) struct LocalEnvironment {
    pub(crate) file: GlobalShellEnvFile,
    /// The space the session works in.
    pub(crate) space: SpaceId,
    /// Its name, once there is another space.
    pub(crate) space_name: Option<String>,
    /// [`EnvSource::ProjectEnvFile`] marks a name only the project's `.env` set, which no
    /// shell command receives.
    pub(crate) variables: BTreeMap<String, HostVariable>,
    pub(crate) credentials: HashSet<String>,
    /// The session's own secrets, then the ones its space remembers.
    pub(crate) secrets: Vec<SecretListing>,
    /// The `set` entries that read the file of a secret General remembers. Only
    /// [`Self::secrets`] lists those, and only in General.
    pub(crate) references: Vec<String>,
    /// What the managing hub lends this machine, by name and never by value.
    pub(crate) lent: Vec<LentRow>,
    /// The `set` names the hub serving from here gave another entry, or none.
    pub(crate) hub_uses: BTreeMap<String, HubUse>,
}

impl LocalEnvironment {
    pub(crate) fn capture(
        file: GlobalShellEnvFile,
        vault: &SessionSecrets,
        space: SpaceId,
    ) -> Self {
        let state = vault.state_dir();
        let hub = HubLayer::for_space(space);
        let variables = host_environment();
        let lent = hub_rows(&file, state, Some(vault), &variables, &hub);
        let hub_uses = file
            .set()
            .keys()
            .filter_map(|name| Some((name.clone(), HubUse::of(&hub, name)?)))
            .collect();
        let references = remembered_names(state, file.set());
        let remembered = if space == GENERAL {
            references.iter().cloned().collect()
        } else {
            list_remembered_secrets(state, space).unwrap_or_else(|error| {
                warn!(%space, %error, "remembered secrets did not list");
                BTreeSet::new()
            })
        };
        let mut secrets = vault.listing();
        secrets.extend(remembered.into_iter().map(|name| SecretListing {
            name,
            scope: SecretScope::Remembered,
            expires_at: None,
        }));
        let space_name = spaces::open(state)
            .ok()
            .and_then(|database| database.spaces().tree().ok())
            .and_then(|tree| tree.distinct_name(space).map(str::to_owned));
        let credentials = catalog_providers()
            .into_iter()
            .flat_map(|provider| provider.env_keys)
            .collect();
        Self {
            file,
            space,
            space_name,
            variables,
            credentials,
            secrets,
            references,
            lent,
            hub_uses,
        }
    }

    /// The listing a secret row stands for.
    pub(super) fn secret(&self, name: &str, scope: SecretScope) -> Option<&SecretListing> {
        self.secrets
            .iter()
            .find(|secret| secret.name == name && secret.scope == scope)
    }

    pub(super) fn is_sensitive(&self, name: &str) -> bool {
        looks_secret(name) || self.credentials.contains(name)
    }

    /// Whether `name` would reach a shell command if a pattern matched it.
    pub(super) fn is_forwardable(&self, name: &str) -> bool {
        is_forwardable(
            name,
            self.variables.get(name).map(|variable| variable.source),
        )
    }

    /// The first sensitive name `pattern` would forward, the name itself for an exact entry.
    pub(super) fn sensitive_match(&self, pattern: &EnvPattern) -> Option<String> {
        if let Some(name) = pattern.exact() {
            return self.is_sensitive(name).then(|| name.to_owned());
        }
        self.variables
            .keys()
            .find(|name| {
                pattern.matches(name) && self.is_forwardable(name) && self.is_sensitive(name)
            })
            .cloned()
    }
}

pub(super) fn local_rows(environment: &LocalEnvironment) -> Vec<EnvRow> {
    let file = &environment.file;
    let patterns: Vec<EnvPattern> = file
        .pass()
        .iter()
        .filter_map(|raw| EnvPattern::parse(raw).ok())
        .collect();
    let mut rows: Vec<EnvRow> = file
        .set()
        .iter()
        .filter(|(name, _)| !environment.references.contains(name))
        .map(|(name, value)| {
            let row = set_row(name, value);
            match environment.hub_uses.get(name) {
                Some(hub_use) => row
                    .badge(LEND_ONLY_BADGE)
                    .note(lend_only_note(name, hub_use)),
                None => row,
            }
        })
        .collect();
    rows.extend(file.pass().iter().map(|raw| pattern_row(environment, raw)));
    let mut forwarded = Vec::new();
    let mut not_forwarded = Vec::new();
    let mut withheld = Vec::new();
    for (name, variable) in &environment.variables {
        if file.set().contains_key(name) {
            continue;
        }
        let badge = match variable.source {
            EnvSource::Process => PROCESS_BADGE,
            EnvSource::GlobalEnvFile => GLOBAL_ENV_BADGE,
            EnvSource::ProjectEnvFile => PROJECT_ENV_BADGE,
        };
        let row = |section| EnvRow::variable(section, name, &variable.value).badge(badge);
        match forwarding(name, variable.source, &patterns) {
            Forwarding::Unforwardable(reason) => {
                let (state, note) = match reason {
                    Unforwardable::InvalidName => (INVALID_STATE, INVALID_NAME_NOTE),
                    Unforwardable::ProjectEnvFile => (PROJECT_STATE, PROJECT_NOTE),
                    Unforwardable::BashStartup => (STARTUP_STATE, STARTUP_NOTE),
                };
                withheld.push(row(NOT_FORWARDABLE_SECTION).state(state).note(note).inert());
            }
            Forwarding::BuiltIn => forwarded.push(
                row(FORWARDED_SECTION)
                    .state(BUILT_IN_STATE)
                    .note(BUILT_IN_NOTE)
                    .checked(),
            ),
            Forwarding::HostPane => forwarded.push(
                row(FORWARDED_SECTION)
                    .state(HOST_PANE_STATE)
                    .note(HOST_PANE_NOTE)
                    .checked(),
            ),
            Forwarding::Prefix(prefix) => forwarded.push(
                row(FORWARDED_SECTION)
                    .state(via(&prefix))
                    .note(via_note(&prefix))
                    .checked(),
            ),
            Forwarding::Listed => forwarded.push(
                row(FORWARDED_SECTION)
                    .state(PASS_STATE)
                    .action(RowAction::Unforward)
                    .checked(),
            ),
            Forwarding::NotForwarded => {
                not_forwarded.push(row(NOT_FORWARDED_SECTION).action(RowAction::Forward));
            }
        }
    }
    rows.extend(forwarded);
    rows.extend(not_forwarded);
    rows.extend(withheld);
    rows
}

/// A `{env:NAME}` or `{file:PATH}` reference names where the value comes from, so it is shown
/// as written.
fn set_row(name: &str, value: &str) -> EnvRow {
    let row = match holds_reference(value) {
        true => EnvRow::entry(SET_SECTION, name, escape_terminal_controls(value)),
        false => EnvRow::variable(SET_SECTION, name, value),
    };
    row.badge(CONFIG_BADGE)
        .action(RowAction::SetEntry)
        .checked()
}

fn pattern_row(environment: &LocalEnvironment, raw: &str) -> EnvRow {
    let state = match pass_matches(raw, &environment.variables) {
        PassMatches::Present => SET_STATE.to_owned(),
        PassMatches::Absent => UNSET_STATE.to_owned(),
        PassMatches::Names(count) => names_state(count),
        PassMatches::Invalid => INVALID_STATE.to_owned(),
    };
    EnvRow::entry(PATTERN_SECTION, raw, String::new())
        .badge(CONFIG_BADGE)
        .state(state)
        .action(RowAction::Pattern(raw.to_owned()))
        .checked()
}
