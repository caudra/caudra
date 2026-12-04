//! What a local shell command receives beyond Workcell's fixed allowlist, and how the
//! environment tool describes it to the model by name only.

use std::collections::HashSet;

use caudra_agent::origin_capture::OriginCapture;
use caudra_agent::secrets::SessionSecrets;
use caudra_agent::shell_environment::local_shell_overlay;
use caudra_config::shell_env::ShellEnvConfig;
use caudra_config::shell_visible_environment;
use workcell::shell::ShellEnvironment;

const UNSET_SUFFIX: &str = " (unset)";
const SET_SUFFIX: &str = " (set)";
const SESSION_SECRET_SUFFIX: &str = " (session secret)";
const LIST_SEPARATOR: &str = ", ";
pub(crate) const BUILT_IN_ONLY: &str =
    "built-in only; the user can forward more with /env or [agent.shell_env]";

pub(crate) fn local_shell_environment(
    config: &ShellEnvConfig,
    secrets: Option<&SessionSecrets>,
    capture: Option<&OriginCapture>,
) -> ShellEnvironment {
    let mut overlay = local_shell_overlay(config, secrets);
    if let Some(capture) = capture {
        capture.extend_overlay(&mut overlay);
    }
    overlay.into()
}

/// Names and counts, never values: `DOCKER_HOST, AWS_* (3 names), SSH_AUTH_SOCK (unset),
/// GH_TOKEN (session secret)`.
pub(crate) fn forwarded_summary(
    config: &ShellEnvConfig,
    secrets: Option<&SessionSecrets>,
) -> String {
    let live_secrets: Vec<String> = secrets
        .map(SessionSecrets::listing)
        .unwrap_or_default()
        .into_iter()
        .filter(|listing| !listing.expired())
        .map(|listing| format!("{}{SESSION_SECRET_SUFFIX}", listing.name))
        .collect();
    if config.pass.is_empty() && config.set.is_empty() && live_secrets.is_empty() {
        return BUILT_IN_ONLY.to_owned();
    }
    let visible: HashSet<String> = shell_visible_environment()
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    config
        .pass
        .iter()
        .map(|pattern| match pattern.exact() {
            Some(name) if visible.contains(name) => name.to_owned(),
            Some(name) => format!("{name}{UNSET_SUFFIX}"),
            None => {
                let matched = visible.iter().filter(|name| pattern.matches(name)).count();
                format!("{pattern} ({matched} names)")
            }
        })
        .chain(config.set.keys().map(|name| format!("{name}{SET_SUFFIX}")))
        .chain(live_secrets)
        .collect::<Vec<_>>()
        .join(LIST_SEPARATOR)
}

/// Where a session's shell commands run, which decides whose variables `/env` edits.
#[derive(Clone)]
pub enum ShellEnvironmentTarget {
    Local,
    /// A Workcell its operator configures. Caudra forwards nothing to it.
    Remote {
        label: String,
    },
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use caudra_agent::secrets::{SecretValue, SecretVaults};
    use caudra_storage::StateDir;
    use caudra_storage::id::SessionId;
    use tempfile::TempDir;
    use workcell_tool_contract::shell_env::EnvPattern;

    use super::*;

    const MISSING: &str = "CAUDRA_SHELL_ENV_SUMMARY_MISSING_CANARY";
    const SET_NAME: &str = "CAUDRA_SHELL_ENV_SUMMARY_SET";
    const SECRET_NAME: &str = "CAUDRA_SHELL_ENV_SUMMARY_SECRET";
    const SECRET_VALUE: &str = "secret-canary";

    #[test]
    fn an_empty_configuration_points_at_the_settings() {
        assert_eq!(
            forwarded_summary(&ShellEnvConfig::default(), None),
            BUILT_IN_ONLY
        );
    }

    #[test]
    fn the_summary_names_unset_and_set_entries_without_values() {
        let config = ShellEnvConfig {
            pass: vec![EnvPattern::Exact(MISSING.into())],
            set: BTreeMap::from([(SET_NAME.into(), SECRET_VALUE.into())]),
        };
        assert_eq!(
            forwarded_summary(&config, None),
            format!("{MISSING}{UNSET_SUFFIX}{LIST_SEPARATOR}{SET_NAME}{SET_SUFFIX}")
        );
    }

    #[test]
    fn the_summary_names_session_secrets_without_values() {
        let temp = TempDir::new().unwrap();
        let state = StateDir::from_path(temp.path().to_path_buf());
        let secrets = SecretVaults::for_session(&state, SessionId::generate());
        secrets
            .set(SECRET_NAME, SecretValue::new(SECRET_VALUE.to_owned()))
            .unwrap();

        let summary = forwarded_summary(&ShellEnvConfig::default(), Some(&secrets));

        assert_eq!(summary, format!("{SECRET_NAME}{SESSION_SECRET_SUFFIX}"));
    }
}
