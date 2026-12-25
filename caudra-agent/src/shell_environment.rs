//! What a command Caudra starts on this machine receives: Workcell's fixed allowlist, the temp
//! directory of the session's space, the terminal host's pane names, what the managing hub lends,
//! the user's `[agent.shell_env]`, then the session's secrets, so the `shell` tool and every other
//! local command see one environment.

use std::collections::HashSet;
use std::ffi::OsString;

use caudra_config::shell_env::{ShellEnvConfig, forwarded_variables};
use caudra_config::shell_visible_environment;
use caudra_config::spaces::SpaceContext;
use caudra_storage::id::SpaceId;
use caudra_storage::spaces::GENERAL;
use caudra_terminal_host::PANE_ENVIRONMENT;
use workcell_tool_contract::shell_env::command_environment;

use crate::lent_env::{HubLayer, LentRow, OwnValues};
use crate::scratch;
use crate::secrets::SessionSecrets;
use crate::secrets::redact::Redactor;
use crate::secrets::scope::SpaceShellEnv;
use crate::tools::ToolContext;

/// One local command's environment and what hides the values it receives, both from a single
/// read of the hub's layer and the session's secrets, so a change between starting the command
/// and reading its output never leaves a value it received unhidden.
pub struct LocalShell {
    /// The layers in the order they apply, so a later one wins: the temp directory of the space,
    /// the terminal host's pane names, what the hub lends, `pass`, `set` with the hub's own
    /// choices, then the session's secrets.
    pub overlay: Vec<(String, OsString)>,
    /// Hides the session's secrets, the remembered ones, and every secret the hub lends or
    /// chooses, each as `${NAME}`.
    pub redactor: Redactor,
}

impl LocalShell {
    /// What a local command of `ctx`'s agent receives.
    pub fn capture(ctx: &ToolContext) -> Self {
        let env = ctx.shell_env();
        Self::of(&env, ctx.secrets.as_ref(), &HubLayer::for_space(env.space))
    }

    fn of(env: &SpaceShellEnv, secrets: Option<&SessionSecrets>, hub: &HubLayer) -> Self {
        let session = secrets
            .map(|secrets| secrets.overlay(env.space))
            .unwrap_or_default();
        let mut redactor = secrets
            .map(|secrets| secrets.redactor(env))
            .unwrap_or_default();
        for (name, value) in &session {
            redactor.hide_variable(name, &value.to_string_lossy());
        }
        hub.hide(&mut redactor);
        let panes = PANE_ENVIRONMENT
            .iter()
            .filter_map(|&name| std::env::var_os(name).map(|value| (name.to_owned(), value)));
        let overlay = temp_dir(env.space)
            .chain(panes)
            .chain(hub.lent_overlay())
            .chain(forwarded_variables(&env.config))
            .chain(hub.set_overlay(&env.config.set))
            .chain(session)
            .collect();
        Self { overlay, redactor }
    }

    /// The whole environment, for a command started with a cleared environment.
    pub fn command_environment(&self) -> Vec<(String, OsString)> {
        command_environment(&self.overlay, |name| std::env::var_os(name))
    }
}

/// The temp directory of the commands of `space`, which General's take from the process. It comes
/// first, so one the user chose wins.
fn temp_dir(space: SpaceId) -> impl Iterator<Item = (String, OsString)> {
    let dir = scratch::local_dir(space).filter(|_| space != GENERAL);
    dir.into_iter()
        .flat_map(|dir| scratch::TEMP_DIR_VARS.map(|name| (name.to_owned(), dir.clone().into())))
}

/// The whole environment of a local command nothing limits, for one started with a cleared
/// environment.
pub fn local_command_environment(
    config: &ShellEnvConfig,
    secrets: Option<&SessionSecrets>,
) -> Vec<(String, OsString)> {
    let env = SpaceShellEnv::of(config, &SpaceContext::detached());
    LocalShell::of(&env, secrets, &HubLayer::current()).command_environment()
}

/// Every entry `hub` lends, and whether the shell commands that get `env` receive it.
pub fn lent_rows(
    env: &SpaceShellEnv,
    secrets: Option<&SessionSecrets>,
    hub: &HubLayer,
) -> Vec<LentRow> {
    if hub.lent.held.is_empty() && hub.lent.withheld.is_empty() {
        return Vec::new();
    }
    let visible: HashSet<String> = shell_visible_environment()
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    hub.rows(&OwnValues {
        patterns: &env.config.pass,
        set: &env.config.set,
        visible: &|name| visible.contains(name),
        remembered: &|name| env.secrets.contains(name),
        secrets,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::env;
    use std::sync::Arc;

    use caudra_storage::StateDir;
    use caudra_storage::id::SessionId;
    use caudra_storage::secrets::{is_remembered_secret, save_remembered_secret};
    use tempfile::TempDir;
    use test_case::test_case;
    use workcell_tool_contract::shell_env::EnvPattern;

    use super::*;
    use crate::AgentMode;
    use crate::lent_env::tests::{entry, held};
    use crate::lent_env::{
        HubChoice, LentEnvSource, LentKind, LentStatus, LentVariables, OwnSource, install_lent_env,
    };
    use crate::secrets::redact::shown_variable;
    use crate::secrets::{SecretValue, SecretVaults};
    use crate::spaces::tests::space;
    use crate::tools::test_support::stub_ctx;

    const NAME: &str = "CLOUDFLARE_API_TOKEN";
    const PANE_VALUE: &str = "pane-canary";
    const LENT: &str = "lent-canary";
    const FORWARDED: &str = "forwarded-canary";
    const CONFIGURED: &str = "configured-canary";
    const SESSION: &str = "session-canary";
    const REMEMBERED: &str = "remembered-canary";
    const CHOSEN: &str = "chosen-canary";
    const CHOSEN_ID: &str = "env_chosen";
    const CHOSEN_LABEL: &str = "chosen";
    const HUB: &str = "hub";
    const CHOSEN_NAME: &str = "CAUDRA_TEST_CHOSEN";
    const SPACE: &str = "Client";

    #[derive(Debug, Clone, Copy)]
    enum Layer {
        Pane,
        Lent,
        Forwarded,
        Set,
        Session,
        JustRemembered,
    }

    struct Fixture {
        _temp: TempDir,
        name: &'static str,
        config: ShellEnvConfig,
        secrets: SessionSecrets,
        hub: HubLayer,
    }

    impl Fixture {
        fn new(name: &'static str) -> Self {
            let temp = TempDir::new().unwrap();
            let state = StateDir::from_path(temp.path().to_path_buf());
            unsafe { env::remove_var(name) };
            Self {
                secrets: SecretVaults::for_session(&state, SessionId::generate()),
                _temp: temp,
                name,
                config: ShellEnvConfig::default(),
                hub: HubLayer::default(),
            }
        }

        fn with(mut self, layer: Layer) -> Self {
            let name = self.name;
            match layer {
                Layer::Pane => unsafe { env::set_var(name, PANE_VALUE) },
                Layer::Lent => {
                    self.hub = HubLayer::new(lent(name, LENT), BTreeMap::new());
                }
                Layer::Forwarded => {
                    unsafe { env::set_var(name, FORWARDED) };
                    self.config.pass.push(EnvPattern::Exact(name.to_owned()));
                }
                Layer::Set => {
                    self.config
                        .set
                        .insert(name.to_owned(), CONFIGURED.to_owned());
                }
                Layer::Session => self
                    .secrets
                    .set(name, SecretValue::new(SESSION.to_owned()))
                    .unwrap(),
                Layer::JustRemembered => {
                    save_remembered_secret(self.secrets.state_dir(), name, REMEMBERED).unwrap();
                    self.secrets.note_remembered(name);
                }
            }
            self
        }

        /// What a command receives under the fixture's name, the last value winning.
        fn received(&self) -> Option<String> {
            self.received_in(GENERAL)
        }

        fn received_in(&self, space: SpaceId) -> Option<String> {
            let shell_env = SpaceShellEnv {
                space,
                ..SpaceShellEnv::of(&self.config, &SpaceContext::detached())
            };
            LocalShell::of(&shell_env, Some(&self.secrets), &self.hub)
                .command_environment()
                .into_iter()
                .rev()
                .find(|(name, _)| name == self.name)
                .map(|(_, value)| value.into_string().unwrap())
        }

        fn status(&self) -> LentStatus {
            let visible = |name: &str| env::var_os(name).is_some();
            let state = self.secrets.state_dir();
            let [row] = self
                .hub
                .rows(&OwnValues {
                    patterns: &self.config.pass,
                    set: &self.config.set,
                    visible: &visible,
                    remembered: &|name| is_remembered_secret(state, name),
                    secrets: Some(&self.secrets),
                })
                .try_into()
                .unwrap();
            row.status
        }
    }

    fn lent(name: &str, value: &str) -> LentVariables {
        LentVariables {
            hub: HUB.to_owned(),
            held: vec![held(name, value)],
            withheld: Vec::new(),
        }
    }

    fn chosen(name: &str) -> BTreeMap<String, HubChoice> {
        BTreeMap::from([(
            name.to_owned(),
            HubChoice::Use {
                entry: entry(name, CHOSEN_ID, CHOSEN_LABEL),
                value: SecretValue::new(CHOSEN.to_owned()),
            },
        )])
    }

    #[test_case(PANE_ENVIRONMENT[0], Layer::Pane, Layer::Lent, LENT; "lent_over_pane")]
    #[test_case("CAUDRA_TEST_PRECEDENCE_A", Layer::Lent, Layer::Forwarded, FORWARDED; "pass_over_lent")]
    #[test_case("CAUDRA_TEST_PRECEDENCE_B", Layer::Lent, Layer::Set, CONFIGURED; "set_over_lent")]
    #[test_case("CAUDRA_TEST_PRECEDENCE_C", Layer::Lent, Layer::Session, SESSION; "session_over_lent")]
    #[test_case("CAUDRA_TEST_PRECEDENCE_D", Layer::Lent, Layer::JustRemembered, REMEMBERED; "remembered_over_lent")]
    #[test_case("CAUDRA_TEST_PRECEDENCE_E", Layer::Forwarded, Layer::Set, CONFIGURED; "set_over_pass")]
    #[test_case("CAUDRA_TEST_PRECEDENCE_F", Layer::Set, Layer::Session, SESSION; "session_over_set")]
    #[test_case("CAUDRA_TEST_PRECEDENCE_G", Layer::Session, Layer::JustRemembered, REMEMBERED; "remembered_over_session")]
    fn the_later_layer_wins(name: &'static str, lower: Layer, higher: Layer, expected: &str) {
        let fixture = Fixture::new(name).with(lower).with(higher);

        assert_eq!(fixture.received().as_deref(), Some(expected));
    }

    /// A session that moved to another space leaves what it remembered in General there.
    #[test]
    fn what_general_remembers_reaches_no_command_elsewhere() {
        let fixture = Fixture::new("CAUDRA_TEST_ELSEWHERE").with(Layer::JustRemembered);

        assert_eq!(fixture.received().as_deref(), Some(REMEMBERED));
        assert_eq!(fixture.received_in(SpaceId::generate()), None);
    }

    #[test_case(true, false; "of_its_own")]
    #[test_case(true, true; "the_user_chose")]
    #[test_case(false, false; "of_the_process")]
    fn a_command_gets_the_temp_directory(own_space: bool, configured: bool) {
        let [temp_dir, ..] = scratch::TEMP_DIR_VARS;
        let space = if own_space {
            SpaceId::generate()
        } else {
            GENERAL
        };
        let mut shell_env = SpaceShellEnv {
            space,
            ..SpaceShellEnv::default()
        };
        if configured {
            shell_env
                .config
                .set
                .insert(temp_dir.to_owned(), CONFIGURED.to_owned());
        }

        let environment =
            LocalShell::of(&shell_env, None, &HubLayer::default()).command_environment();

        let received = environment
            .into_iter()
            .rev()
            .find(|(name, _)| name == temp_dir)
            .map(|(_, value)| value);
        let expected = match (configured, own_space) {
            (true, _) => Some(CONFIGURED.into()),
            (false, true) => scratch::local_dir(space).map(Into::into),
            (false, false) => env::var_os(temp_dir),
        };
        assert_eq!(received, expected);
    }

    #[test]
    fn a_lent_variable_alone_reaches_the_command() {
        let fixture = Fixture::new(NAME).with(Layer::Lent);

        assert_eq!(fixture.received().as_deref(), Some(LENT));
        assert_eq!(fixture.status(), LentStatus::Active);
    }

    #[test_case("CAUDRA_TEST_OVERRIDE_A", Layer::Forwarded, OwnSource::Forwarded; "forwarded")]
    #[test_case("CAUDRA_TEST_OVERRIDE_B", Layer::Set, OwnSource::Set; "set")]
    #[test_case("CAUDRA_TEST_OVERRIDE_C", Layer::Session, OwnSource::Secret; "session_secret")]
    #[test_case("CAUDRA_TEST_OVERRIDE_D", Layer::JustRemembered, OwnSource::Secret; "just_remembered")]
    fn a_lent_row_names_what_overrides_it(name: &'static str, own: Layer, source: OwnSource) {
        let fixture = Fixture::new(name).with(Layer::Lent).with(own);

        assert_eq!(fixture.status(), LentStatus::Overridden(source));
    }

    #[test]
    fn a_remembered_secret_in_set_overrides_as_a_secret() {
        let fixture = Fixture::new(NAME).with(Layer::Lent).with(Layer::Set);

        save_remembered_secret(fixture.secrets.state_dir(), NAME, REMEMBERED).unwrap();

        assert_eq!(fixture.status(), LentStatus::Overridden(OwnSource::Secret));
    }

    #[test]
    fn the_hubs_choice_replaces_its_set_value() {
        let mut fixture = Fixture::new(NAME).with(Layer::Set);
        fixture.hub = HubLayer::new(LentVariables::default(), chosen(NAME));

        assert_eq!(fixture.received().as_deref(), Some(CHOSEN));
    }

    #[test]
    fn the_hubs_choice_sets_a_name_its_config_lacks() {
        let mut fixture = Fixture::new(NAME);
        fixture.hub = HubLayer::new(LentVariables::default(), chosen(NAME));

        assert_eq!(fixture.received().as_deref(), Some(CHOSEN));
    }

    #[test_case("CAUDRA_TEST_SKIP_A", None; "nothing_below")]
    #[test_case("CAUDRA_TEST_SKIP_B", Some(Layer::Forwarded); "forwarded_below")]
    fn a_skipped_name_drops_only_the_set_value(name: &'static str, below: Option<Layer>) {
        let mut fixture = Fixture::new(name);
        if let Some(layer) = below {
            fixture = fixture.with(layer);
        }
        fixture = fixture.with(Layer::Set);
        fixture.hub = HubLayer::new(
            LentVariables::default(),
            BTreeMap::from([(name.to_owned(), HubChoice::Skip)]),
        );

        let expected = below.map(|_| FORWARDED);
        assert_eq!(fixture.received().as_deref(), expected);
    }

    /// Lends `NAME` and chooses the value of `CHOSEN_NAME`.
    struct Hub;

    impl LentEnvSource for Hub {
        fn lent(&self) -> LentVariables {
            lent(NAME, LENT)
        }

        fn hub_choices(&self) -> BTreeMap<String, HubChoice> {
            chosen(CHOSEN_NAME)
        }
    }

    #[test]
    fn loans_reach_only_general() {
        install_lent_env(Arc::new(Hub));
        let temp = TempDir::new().unwrap();
        let state = StateDir::from_path(temp.path().to_path_buf());
        let received = |space| {
            let mut ctx = stub_ctx(&AgentMode::Build);
            ctx.space = SpaceContext::enter(&state, None, space).unwrap();
            let set = &mut ctx.config.shell_env.set;
            set.insert(CHOSEN_NAME.to_owned(), CONFIGURED.to_owned());
            let environment = LocalShell::capture(&ctx).command_environment();
            [NAME, CHOSEN_NAME].map(|wanted| {
                let entry = environment.iter().rfind(|(name, _)| name == wanted);
                entry.map(|(_, value)| value.to_str().unwrap().to_owned())
            })
        };

        let general = received(GENERAL);
        assert_eq!(general, [LENT, CHOSEN].map(|value| Some(value.to_owned())));
        assert_eq!(received(space(&state, SPACE)), [None, None]);
    }

    #[test]
    fn lent_and_chosen_secrets_are_redacted_as_their_names() {
        let hub = HubLayer::new(
            as_secrets(lent(NAME, LENT)),
            as_secret_choices(chosen(CHOSEN_NAME)),
        );
        let mut redactor = Redactor::default();

        hub.hide(&mut redactor);

        assert_eq!(
            redactor.text(&format!("{LENT} {CHOSEN} {CONFIGURED}")),
            format!(
                "{} {} {CONFIGURED}",
                shown_variable(NAME),
                shown_variable(CHOSEN_NAME)
            )
        );
    }

    #[test]
    fn lent_and_chosen_variables_stay_readable() {
        let hub = HubLayer::new(lent(NAME, LENT), chosen(CHOSEN_NAME));
        let mut redactor = Redactor::default();

        hub.hide(&mut redactor);

        let text = format!("{LENT} {CHOSEN}");
        assert_eq!(redactor.text(&text), text);
    }

    fn as_secrets(mut variables: LentVariables) -> LentVariables {
        for variable in &mut variables.held {
            variable.entry.kind = LentKind::Secret;
        }
        variables
    }

    fn as_secret_choices(mut choices: BTreeMap<String, HubChoice>) -> BTreeMap<String, HubChoice> {
        for choice in choices.values_mut() {
            if let HubChoice::Use { entry, .. } = choice {
                entry.kind = LentKind::Secret;
            }
        }
        choices
    }

    #[test]
    fn a_session_secret_wins_over_a_configured_value() {
        let fixture = Fixture::new(NAME).with(Layer::Set).with(Layer::Session);

        let environment = local_command_environment(&fixture.config, Some(&fixture.secrets));

        let values: Vec<_> = environment
            .iter()
            .filter(|(name, _)| name == NAME)
            .map(|(_, value)| value.to_str().unwrap())
            .collect();
        assert_eq!(values, [SESSION]);
    }
}
