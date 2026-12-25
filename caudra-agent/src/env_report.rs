//! The local shell environment by name, never by value, for `/env` and the web's Env & secrets
//! page: what `[agent.shell_env]` sets and forwards, the host variables it could forward, the
//! secrets of every session, and what the hub lends. Edits go through
//! [`GlobalShellEnvFile::apply`] and [`crate::secrets::scope`], which keep their write order.

use std::collections::BTreeMap;

use caudra_config::interpolation::{holds_reference, is_whole_reference};
use caudra_config::shell_env::GlobalShellEnvFile;
use caudra_config::{EnvSource, env_source, shell_visible_environment};
use caudra_storage::StateDir;
use caudra_storage::auth::now_millis;
use caudra_storage::id::{SessionId, SpaceId};
use caudra_storage::secrets::{
    ListedSessionSecret, is_remembered_secret, list_remembered_secrets, list_session_secrets,
    spaces_with_secrets,
};
use caudra_storage::sessions::persistent_session_titles;
use caudra_storage::spaces::SpaceError;
use caudra_terminal_host::PANE_ENVIRONMENT;
use serde::Serialize;
use tracing::warn;
use workcell_tool_contract::shell_env::{
    BASE_ALLOWLIST, EnvPattern, is_shell_startup_variable, is_valid_variable_name,
};

use crate::lent_env::{HubChoice, HubLayer, LentEntry, LentRow, OwnValues};
use crate::secrets::scope::remembered_names;
use crate::secrets::{SESSION_SECRET_TTL_MS, SecretError, SessionSecrets};
use crate::spaces;

/// A variable this process sees, with its value, which no report carries.
pub struct HostVariable {
    pub value: String,
    pub source: EnvSource,
}

/// Every variable this process sees. [`EnvSource::ProjectEnvFile`] marks a name only the
/// project's `.env` set, which no shell command receives.
pub fn host_environment() -> BTreeMap<String, HostVariable> {
    let mut variables: BTreeMap<String, HostVariable> = std::env::vars_os()
        .filter_map(|(name, value)| {
            Some((
                name.into_string().ok()?,
                HostVariable {
                    value: value.to_string_lossy().into_owned(),
                    source: EnvSource::ProjectEnvFile,
                },
            ))
        })
        .collect();
    for (name, value) in shell_visible_environment() {
        let source = match env_source(&name) {
            EnvSource::GlobalEnvFile => EnvSource::GlobalEnvFile,
            EnvSource::Process | EnvSource::ProjectEnvFile => EnvSource::Process,
        };
        let value = value.to_string_lossy().into_owned();
        variables.insert(name, HostVariable { value, source });
    }
    variables
}

/// Whether the host variable `name`, from `source` or absent, would reach a shell command if a
/// pattern matched it.
pub fn is_forwardable(name: &str, source: Option<EnvSource>) -> bool {
    !is_shell_startup_variable(name)
        && source.is_some_and(|source| source != EnvSource::ProjectEnvFile)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Unforwardable {
    InvalidName,
    /// Only the project's `.env` sets it, and a repository cannot choose forwarded values.
    ProjectEnvFile,
    /// It decides how Bash starts.
    BashStartup,
}

/// Whether a host variable reaches shell commands, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", content = "detail", rename_all = "snake_case")]
pub enum Forwarding {
    /// Workcell's fixed allowlist forwards it.
    BuiltIn,
    /// The terminal host's pane names reach every command run in its panes.
    HostPane,
    /// A `NAME_*` entry of `pass` forwards it.
    Prefix(EnvPattern),
    /// `pass` lists it by name, so forwarding can be turned off.
    Listed,
    NotForwarded,
    Unforwardable(Unforwardable),
}

/// How `patterns` treat the host variable `name` from `source`.
pub fn forwarding(name: &str, source: EnvSource, patterns: &[EnvPattern]) -> Forwarding {
    if !is_valid_variable_name(name) {
        return Forwarding::Unforwardable(Unforwardable::InvalidName);
    }
    if source == EnvSource::ProjectEnvFile {
        return Forwarding::Unforwardable(Unforwardable::ProjectEnvFile);
    }
    if is_shell_startup_variable(name) {
        return Forwarding::Unforwardable(Unforwardable::BashStartup);
    }
    if BASE_ALLOWLIST.contains(&name) {
        return Forwarding::BuiltIn;
    }
    if PANE_ENVIRONMENT.contains(&name) {
        return Forwarding::HostPane;
    }
    let prefix = patterns
        .iter()
        .find(|pattern| pattern.exact().is_none() && pattern.matches(name));
    if let Some(prefix) = prefix {
        return Forwarding::Prefix(prefix.clone());
    }
    match patterns.iter().any(|pattern| pattern.exact() == Some(name)) {
        true => Forwarding::Listed,
        false => Forwarding::NotForwarded,
    }
}

/// What a `pass` entry forwards now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "state", content = "names", rename_all = "snake_case")]
pub enum PassMatches {
    /// An exact name Caudra sees and may forward.
    Present,
    /// An exact name it does not.
    Absent,
    /// A prefix, with how many forwardable names it matches.
    Names(usize),
    Invalid,
}

pub fn pass_matches(raw: &str, host: &BTreeMap<String, HostVariable>) -> PassMatches {
    let forwardable =
        |name: &str| is_forwardable(name, host.get(name).map(|variable| variable.source));
    match EnvPattern::parse(raw) {
        Ok(EnvPattern::Exact(name)) => match forwardable(&name) {
            true => PassMatches::Present,
            false => PassMatches::Absent,
        },
        Ok(pattern) => PassMatches::Names(
            host.keys()
                .filter(|name| pattern.matches(name) && forwardable(name))
                .count(),
        ),
        Err(_) => PassMatches::Invalid,
    }
}

/// A `set` value as written: a literal stays hidden, a reference names where it reads from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "reference", rename_all = "snake_case")]
pub enum SetValue {
    Literal,
    Reference(String),
    /// Literal text with a reference in it, hidden whole and never revealed, as its text shows
    /// part of the value.
    Masked,
}

impl SetValue {
    pub fn of(written: &str) -> Self {
        if is_whole_reference(written) {
            Self::Reference(written.to_owned())
        } else if holds_reference(written) {
            Self::Masked
        } else {
            Self::Literal
        }
    }
}

/// What the hub's own choice does to a name of its config `set`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", content = "entry", rename_all = "snake_case")]
pub enum HubUse {
    /// Another entry's value replaces it.
    Replaced(LentEntry),
    /// No entry is used, so the hub's shell commands go without it.
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SetRow {
    pub name: String,
    pub value: SetValue,
    pub hub: Option<HubUse>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PassRow {
    pub pattern: String,
    pub matches: PassMatches,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HostRow {
    pub name: String,
    pub source: EnvSource,
    pub forwarding: Forwarding,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RememberedRow {
    pub name: String,
    pub hub: Option<HubUse>,
}

/// A secret that the sessions of a space other than General get.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpaceSecretRow {
    pub name: String,
    pub space: SpaceId,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionSecretRow {
    pub name: String,
    pub session_id: SessionId,
    pub title: Option<String>,
    pub expires_at_ms: u64,
    pub expired: bool,
}

/// The local shell environment by name. No value appears in it, only reference text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EnvReport {
    /// `set` entries other than remembered secrets.
    pub set: Vec<SetRow>,
    pub pass: Vec<PassRow>,
    /// Host variables, but none `set` holds.
    pub host: Vec<HostRow>,
    pub remembered: Vec<RememberedRow>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub space_secrets: Vec<SpaceSecretRow>,
    /// Every session's secrets in this state directory, expired ones included.
    pub session_secrets: Vec<SessionSecretRow>,
    pub lent: Vec<LentRow>,
}

impl EnvReport {
    /// `file` as written, this process's variables, and what the hub lends now. `secrets` is the
    /// session whose own secrets may override a lent variable, if any.
    pub fn capture(
        file: &GlobalShellEnvFile,
        state_dir: &StateDir,
        secrets: Option<&SessionSecrets>,
    ) -> Self {
        let listed = list_session_secrets(state_dir).unwrap_or_else(|error| {
            warn!(%error, "session secrets did not list");
            Vec::new()
        });
        Self::build(
            file,
            state_dir,
            secrets,
            &host_environment(),
            &HubLayer::current(),
            listed,
        )
    }

    fn build(
        file: &GlobalShellEnvFile,
        state_dir: &StateDir,
        secrets: Option<&SessionSecrets>,
        host: &BTreeMap<String, HostVariable>,
        hub: &HubLayer,
        listed: Vec<ListedSessionSecret>,
    ) -> Self {
        let remembered = remembered_names(state_dir, file.set());
        let hub_use = |name: &str| HubUse::of(hub, name);
        let set = file
            .set()
            .iter()
            .filter(|(name, _)| !remembered.contains(name))
            .map(|(name, value)| SetRow {
                name: name.clone(),
                value: SetValue::of(value),
                hub: hub_use(name),
            })
            .collect();
        let pass = file
            .pass()
            .iter()
            .map(|raw| PassRow {
                pattern: raw.clone(),
                matches: pass_matches(raw, host),
            })
            .collect();
        let patterns: Vec<EnvPattern> = file
            .pass()
            .iter()
            .filter_map(|raw| EnvPattern::parse(raw).ok())
            .collect();
        let host_rows = host
            .iter()
            .filter(|(name, _)| !file.set().contains_key(*name))
            .map(|(name, variable)| HostRow {
                name: name.clone(),
                source: variable.source,
                forwarding: forwarding(name, variable.source, &patterns),
            })
            .collect();
        let lent = hub_rows(file, state_dir, secrets, host, hub);
        Self {
            set,
            pass,
            host: host_rows,
            remembered: remembered
                .into_iter()
                .map(|name| RememberedRow {
                    hub: hub_use(&name),
                    name,
                })
                .collect(),
            space_secrets: space_secret_rows(state_dir).unwrap_or_else(|error| {
                warn!(%error, "the secrets of the spaces did not list");
                Vec::new()
            }),
            session_secrets: session_secret_rows(state_dir, listed),
            lent,
        }
    }
}

impl HubUse {
    /// What the hub's own choice does to `name` of its config `set`, if anything.
    pub fn of(hub: &HubLayer, name: &str) -> Option<Self> {
        match hub.choices.get(name)? {
            HubChoice::Use { entry, .. } => Some(Self::Replaced(entry.clone())),
            HubChoice::Skip => Some(Self::Skipped),
        }
    }
}

/// Every entry `hub` lends, and whether shell commands receive it past what `file`, the `host`
/// variables it forwards, and `secrets` set themselves.
pub fn hub_rows(
    file: &GlobalShellEnvFile,
    state_dir: &StateDir,
    secrets: Option<&SessionSecrets>,
    host: &BTreeMap<String, HostVariable>,
    hub: &HubLayer,
) -> Vec<LentRow> {
    let patterns: Vec<EnvPattern> = file
        .pass()
        .iter()
        .filter_map(|raw| EnvPattern::parse(raw).ok())
        .collect();
    let visible = |name: &str| is_forwardable(name, host.get(name).map(|variable| variable.source));
    hub.rows(&OwnValues {
        patterns: &patterns,
        set: file.set(),
        visible: &visible,
        remembered: &|name| is_remembered_secret(state_dir, name),
        secrets,
    })
}

fn space_secret_rows(state_dir: &StateDir) -> Result<Vec<SpaceSecretRow>, SecretError> {
    let holding = spaces_with_secrets(state_dir)?;
    if holding.is_empty() {
        return Ok(Vec::new());
    }
    let tree = spaces::open(state_dir)
        .map_err(SpaceError::from)?
        .spaces()
        .tree()?;
    let mut rows = Vec::new();
    for space in holding
        .into_iter()
        .filter(|space| tree.get(*space).is_some())
    {
        let names = list_remembered_secrets(state_dir, space)?;
        rows.extend(names.into_iter().map(|name| SpaceSecretRow {
            name,
            space,
            path: tree.path(space),
        }));
    }
    rows.sort_by(|left, right| (&left.name, &left.path).cmp(&(&right.name, &right.path)));
    Ok(rows)
}

fn session_secret_rows(
    state_dir: &StateDir,
    listed: Vec<ListedSessionSecret>,
) -> Vec<SessionSecretRow> {
    if listed.is_empty() {
        return Vec::new();
    }
    let mut titles = persistent_session_titles(state_dir);
    let now = now_millis();
    let mut rows: Vec<SessionSecretRow> = listed
        .into_iter()
        .map(|secret| {
            let expires_at_ms = secret.saved_at.saturating_add(SESSION_SECRET_TTL_MS);
            SessionSecretRow {
                title: titles.remove(&secret.session_id),
                name: secret.name,
                session_id: secret.session_id,
                expires_at_ms,
                expired: expires_at_ms <= now,
            }
        })
        .collect();
    rows.sort_by(|left, right| (&left.name, left.session_id).cmp(&(&right.name, right.session_id)));
    rows
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use caudra_config::config_file::{CONFIG_FILE, CONFIG_VERSION};
    use caudra_storage::secrets::save_remembered_secret;
    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::lent_env::tests::{PROD_ID, PROD_LABEL, entry, held};
    use crate::lent_env::{LentStatus, LentVariables, OwnSource};
    use crate::secrets::scope::remembered_reference;
    use crate::secrets::{SecretValue, SecretVaults};

    const LITERAL_NAME: &str = "AWS_PROFILE";
    const LITERAL: &str = "literal-canary";
    const REFERENCE_NAME: &str = "DOCKER_HOST";
    const REFERENCE: &str = "{env:CAUDRA_TEST_REPORT_DOCKER}";
    const MIXED_REFERENCE: &str = "literal-canary{env:CAUDRA_TEST_REPORT_DOCKER}";
    const REFERENCE_VARIABLE: &str = "CAUDRA_TEST_REPORT_DOCKER";
    const REMEMBERED_NAME: &str = "GH_TOKEN";
    const REMEMBERED: &str = "remembered-canary";
    const SESSION_NAME: &str = "CLOUDFLARE_API_TOKEN";
    const SESSION: &str = "session-canary";
    const HOST_NAME: &str = "MY_TOOL_FLAG";
    const HOST_VALUE: &str = "host-canary";
    const PROJECT_NAME: &str = "PROJECT_ONLY";
    const PREFIXED_NAME: &str = "KUBE_CONTEXT";
    const PREFIX: &str = "KUBE_*";
    const LENT_NAME: &str = "LENT_ONLY";
    const LENT: &str = "lent-canary";
    const ENTRY_ID: &str = "env_entry";
    const ENTRY_LABEL: &str = "entry";
    const HUB: &str = "hub";

    struct Fixture {
        _temp: TempDir,
        config: PathBuf,
        state: StateDir,
    }

    impl Fixture {
        fn new() -> Self {
            let temp = TempDir::new().unwrap();
            let state = StateDir::from_path(temp.path().join("state"));
            save_remembered_secret(&state, REMEMBERED_NAME, REMEMBERED).unwrap();
            let config = temp.path().join(CONFIG_FILE);
            let remembered = remembered_reference(&state, REMEMBERED_NAME).unwrap();
            unsafe { std::env::set_var(REFERENCE_VARIABLE, LITERAL) };
            fs::write(
                &config,
                format!(
                    "version = {CONFIG_VERSION}\n\n[agent.shell_env]\npass = [\"{HOST_NAME}\", \"{PREFIX}\"]\nset = {{ {LITERAL_NAME} = \"{LITERAL}\", {REFERENCE_NAME} = \"{REFERENCE}\", {REMEMBERED_NAME} = \"{remembered}\" }}\n"
                ),
            )
            .unwrap();
            Self {
                _temp: temp,
                config,
                state,
            }
        }

        fn file(&self) -> GlobalShellEnvFile {
            GlobalShellEnvFile::load(&self.config).unwrap()
        }

        fn report(&self, hub: &HubLayer, secrets: Option<&SessionSecrets>) -> EnvReport {
            let host = BTreeMap::from([
                host(HOST_NAME, EnvSource::Process),
                host(PREFIXED_NAME, EnvSource::GlobalEnvFile),
                host(PROJECT_NAME, EnvSource::ProjectEnvFile),
                host(LITERAL_NAME, EnvSource::Process),
            ]);
            let listed = list_session_secrets(&self.state).unwrap();
            EnvReport::build(&self.file(), &self.state, secrets, &host, hub, listed)
        }
    }

    fn host(name: &str, source: EnvSource) -> (String, HostVariable) {
        let variable = HostVariable {
            value: HOST_VALUE.to_owned(),
            source,
        };
        (name.to_owned(), variable)
    }

    #[test_case(LITERAL, SetValue::Literal ; "literal")]
    #[test_case(REFERENCE, SetValue::Reference(REFERENCE.to_owned()) ; "whole_reference")]
    #[test_case(MIXED_REFERENCE, SetValue::Masked ; "mixed_reference")]
    fn only_a_whole_reference_shows_its_text(written: &str, shown: SetValue) {
        assert_eq!(SetValue::of(written), shown);
    }

    #[test]
    fn the_report_names_everything_and_shows_no_value() {
        let fixture = Fixture::new();
        let secrets = SecretVaults::for_session(&fixture.state, SessionId::generate());
        secrets
            .set(SESSION_NAME, SecretValue::new(SESSION.to_owned()))
            .unwrap();
        let hub = HubLayer::new(
            LentVariables {
                hub: HUB.to_owned(),
                held: vec![held(LENT_NAME, LENT)],
                withheld: Vec::new(),
            },
            BTreeMap::new(),
        );

        let report = fixture.report(&hub, Some(&secrets));

        let text = serde_json::to_string(&report).unwrap();
        for value in [LITERAL, REMEMBERED, SESSION, HOST_VALUE, LENT] {
            assert!(!text.contains(value), "{value} leaked: {text}");
        }
        assert_eq!(
            report.set,
            [
                SetRow {
                    name: LITERAL_NAME.to_owned(),
                    value: SetValue::Literal,
                    hub: None,
                },
                SetRow {
                    name: REFERENCE_NAME.to_owned(),
                    value: SetValue::Reference(REFERENCE.to_owned()),
                    hub: None,
                },
            ]
        );
        assert_eq!(
            report.remembered,
            [RememberedRow {
                name: REMEMBERED_NAME.to_owned(),
                hub: None,
            }]
        );
        let [session] = report.session_secrets.try_into().unwrap();
        assert_eq!(session.name, SESSION_NAME);
        assert!(!session.expired);
        assert_eq!(
            report.pass,
            [
                PassRow {
                    pattern: HOST_NAME.to_owned(),
                    matches: PassMatches::Present,
                },
                PassRow {
                    pattern: PREFIX.to_owned(),
                    matches: PassMatches::Names(1),
                },
            ]
        );
        let host: Vec<_> = report
            .host
            .iter()
            .map(|row| (row.name.as_str(), row.forwarding.clone()))
            .collect();
        assert_eq!(
            host,
            [
                (
                    PREFIXED_NAME,
                    Forwarding::Prefix(EnvPattern::parse(PREFIX).unwrap())
                ),
                (HOST_NAME, Forwarding::Listed),
                (
                    PROJECT_NAME,
                    Forwarding::Unforwardable(Unforwardable::ProjectEnvFile)
                ),
            ]
        );
        assert_eq!(
            json!(report.lent),
            json!([{
                "name": LENT_NAME,
                "id": PROD_ID,
                "label": PROD_LABEL,
                "kind": "variable",
                "status": { "state": "active" },
            }])
        );
    }

    #[test_case(LITERAL_NAME, LentStatus::Overridden(OwnSource::Set); "set")]
    #[test_case(REMEMBERED_NAME, LentStatus::Overridden(OwnSource::Secret); "remembered")]
    #[test_case(HOST_NAME, LentStatus::Overridden(OwnSource::Forwarded); "forwarded")]
    #[test_case(PROJECT_NAME, LentStatus::Active; "project_env_is_not_forwarded")]
    fn a_lent_name_the_node_sets_itself_is_overridden(name: &str, expected: LentStatus) {
        let fixture = Fixture::new();
        let hub = HubLayer::new(
            LentVariables {
                hub: HUB.to_owned(),
                held: vec![held(name, LENT)],
                withheld: Vec::new(),
            },
            BTreeMap::new(),
        );

        let [row] = fixture.report(&hub, None).lent.try_into().unwrap();

        assert_eq!(row.status, expected);
    }

    #[test]
    fn the_hubs_choices_mark_its_set_and_remembered_rows() {
        let fixture = Fixture::new();
        let chosen = entry(LITERAL_NAME, ENTRY_ID, ENTRY_LABEL);
        let hub = HubLayer::new(
            LentVariables::default(),
            BTreeMap::from([
                (
                    LITERAL_NAME.to_owned(),
                    HubChoice::Use {
                        entry: chosen.clone(),
                        value: SecretValue::new(LENT.to_owned()),
                    },
                ),
                (REMEMBERED_NAME.to_owned(), HubChoice::Skip),
            ]),
        );

        let report = fixture.report(&hub, None);

        assert_eq!(report.set[0].hub, Some(HubUse::Replaced(chosen)));
        assert_eq!(report.set[1].hub, None);
        assert_eq!(report.remembered[0].hub, Some(HubUse::Skipped));
    }

    #[test_case("PATH", EnvSource::Process, Forwarding::BuiltIn; "built_in")]
    #[test_case(PANE_ENVIRONMENT[0], EnvSource::Process, Forwarding::HostPane; "host_pane")]
    #[test_case("BASH_ENV", EnvSource::Process, Forwarding::Unforwardable(Unforwardable::BashStartup); "bash_startup")]
    #[test_case("A-B", EnvSource::Process, Forwarding::Unforwardable(Unforwardable::InvalidName); "invalid_name")]
    #[test_case(HOST_NAME, EnvSource::Process, Forwarding::NotForwarded; "not_forwarded")]
    fn forwarding_says_why(name: &str, source: EnvSource, expected: Forwarding) {
        assert_eq!(forwarding(name, source, &[]), expected);
    }
}
