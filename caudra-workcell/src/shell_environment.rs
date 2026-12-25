//! What a local shell command receives beyond Workcell's fixed allowlist, and how the
//! environment tool describes it to the model by name only.

use std::collections::{BTreeSet, HashSet};
use std::ffi::OsString;

use caudra_agent::lent_env::{HubLayer, LentRow, LentStatus};
use caudra_agent::origin_capture::{OriginCapture, SESSION_VARIABLE};
use caudra_agent::secrets::SessionSecrets;
use caudra_agent::shell_environment::lent_rows;
use caudra_agent::tools::ToolContext;
use caudra_config::shell_env::ShellEnvConfig;
use caudra_config::shell_visible_environment;
use caudra_storage::id::SessionId;
use workcell::shell::ShellEnvironment;

const UNSET_SUFFIX: &str = " (unset)";
const SET_SUFFIX: &str = " (set)";
const SESSION_SECRET_SUFFIX: &str = " (session secret)";
const LENT_OPEN: &str = " (lent by hub: ";
const LENT_CLOSE: &str = ")";
const LENT_UNAVAILABLE_SUFFIX: &str = " (lent by hub, unavailable)";
const LIST_SEPARATOR: &str = ", ";
pub(crate) const BUILT_IN_ONLY: &str =
    "built-in only; the user can forward more with /env or [agent.shell_env]";

pub(crate) fn local_shell_environment(
    mut overlay: Vec<(String, OsString)>,
    session: Option<SessionId>,
    capture: Option<&OriginCapture>,
) -> ShellEnvironment {
    if let Some(session) = session {
        overlay.push((SESSION_VARIABLE.to_owned(), session.to_string().into()));
    }
    if let Some(capture) = capture {
        capture.extend_overlay(&mut overlay);
    }
    overlay.into()
}

/// Names and counts, never values: `DOCKER_HOST, AWS_* (3 names), SSH_AUTH_SOCK (unset),
/// GH_TOKEN (session secret), AWS_PROFILE (lent by hub: prod)`.
pub(crate) fn forwarded_summary(ctx: &ToolContext) -> String {
    let env = ctx.shell_env();
    let secrets = ctx.secrets.as_ref();
    let hub = HubLayer::for_space(ctx.space.shown().space());
    summary(&env.config, secrets, &hub, lent_rows(&env, secrets, &hub))
}

fn summary(
    config: &ShellEnvConfig,
    secrets: Option<&SessionSecrets>,
    hub: &HubLayer,
    lent: Vec<LentRow>,
) -> String {
    let live_secrets: Vec<String> = secrets
        .map(SessionSecrets::listing)
        .unwrap_or_default()
        .into_iter()
        .filter(|listing| !listing.expired())
        .map(|listing| format!("{}{SESSION_SECRET_SUFFIX}", listing.name))
        .collect();
    let set: Vec<&str> = config
        .set
        .keys()
        .chain(hub.choices.keys())
        .filter(|name| hub.sets(&config.set, name))
        .map(String::as_str)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let lent: Vec<String> = lent
        .into_iter()
        .filter_map(|row| match row.status {
            LentStatus::Active => Some(format!(
                "{}{LENT_OPEN}{}{LENT_CLOSE}",
                row.entry.name, row.entry.label
            )),
            LentStatus::Unavailable => Some(format!("{}{LENT_UNAVAILABLE_SUFFIX}", row.entry.name)),
            LentStatus::Overridden(_) | LentStatus::Refused(_) => None,
        })
        .collect();
    if config.pass.is_empty() && set.is_empty() && live_secrets.is_empty() && lent.is_empty() {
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
        .chain(set.into_iter().map(|name| format!("{name}{SET_SUFFIX}")))
        .chain(live_secrets)
        .chain(lent)
        .collect::<Vec<_>>()
        .join(LIST_SEPARATOR)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use caudra_agent::lent_env::{HubChoice, LentEntry, LentKind, LentVariables, OwnSource};
    use caudra_agent::secrets::{SecretValue, SecretVaults};
    use caudra_storage::StateDir;
    use tempfile::TempDir;
    use test_case::test_case;
    use workcell_tool_contract::shell_env::EnvPattern;

    use super::*;

    const MISSING: &str = "CAUDRA_SHELL_ENV_SUMMARY_MISSING_CANARY";
    const SET_NAME: &str = "CAUDRA_SHELL_ENV_SUMMARY_SET";
    const SECRET_NAME: &str = "CAUDRA_SHELL_ENV_SUMMARY_SECRET";
    const SECRET_VALUE: &str = "secret-canary";
    const LENT_NAME: &str = "AWS_PROFILE";
    const UNAVAILABLE_NAME: &str = "KUBECONFIG_TOKEN";
    const OVERRIDDEN_NAME: &str = "HCLOUD_TOKEN";
    const LABEL: &str = "prod";

    fn row(name: &str, status: LentStatus) -> LentRow {
        LentRow {
            entry: LentEntry {
                name: name.to_owned(),
                id: format!("env_{name}"),
                label: LABEL.to_owned(),
                kind: LentKind::Variable,
            },
            status,
        }
    }

    #[test_case(true; "in_a_session")]
    #[test_case(false; "outside_a_session")]
    fn a_local_command_names_its_session(in_session: bool) {
        let session = in_session.then(SessionId::generate);

        let environment = local_shell_environment(Vec::new(), session, None);

        assert_eq!(
            environment
                .iter()
                .find(|(name, _)| name == SESSION_VARIABLE)
                .map(|(_, value)| value.clone()),
            session.map(|session| session.to_string().into())
        );
    }

    #[test]
    fn an_empty_configuration_points_at_the_settings() {
        assert_eq!(
            summary(
                &ShellEnvConfig::default(),
                None,
                &HubLayer::default(),
                Vec::new()
            ),
            BUILT_IN_ONLY
        );
    }

    #[test]
    fn the_summary_names_unset_and_set_entries_without_values() {
        let config = ShellEnvConfig {
            pass: vec![EnvPattern::Exact(MISSING.into())],
            set: BTreeMap::from([(SET_NAME.into(), SECRET_VALUE.into())]),
            ..ShellEnvConfig::default()
        };
        assert_eq!(
            summary(&config, None, &HubLayer::default(), Vec::new()),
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

        let summary = summary(
            &ShellEnvConfig::default(),
            Some(&secrets),
            &HubLayer::default(),
            Vec::new(),
        );

        assert_eq!(summary, format!("{SECRET_NAME}{SESSION_SECRET_SUFFIX}"));
    }

    #[test]
    fn the_summary_names_what_the_hub_lends_and_whose_lease_is_missing() {
        let lent = vec![
            row(LENT_NAME, LentStatus::Active),
            row(UNAVAILABLE_NAME, LentStatus::Unavailable),
            row(OVERRIDDEN_NAME, LentStatus::Overridden(OwnSource::Set)),
        ];

        let summary = summary(&ShellEnvConfig::default(), None, &HubLayer::default(), lent);

        assert_eq!(
            summary,
            format!(
                "{LENT_NAME}{LENT_OPEN}{LABEL}{LENT_CLOSE}{LIST_SEPARATOR}{UNAVAILABLE_NAME}{LENT_UNAVAILABLE_SUFFIX}"
            )
        );
    }

    #[test]
    fn a_name_the_hub_skips_is_not_listed_as_set() {
        let config = ShellEnvConfig {
            set: BTreeMap::from([(SET_NAME.into(), SECRET_VALUE.into())]),
            ..ShellEnvConfig::default()
        };
        let hub = HubLayer::new(
            LentVariables::default(),
            BTreeMap::from([(SET_NAME.to_owned(), HubChoice::Skip)]),
        );

        assert_eq!(summary(&config, None, &hub, Vec::new()), BUILT_IN_ONLY);
    }
}
