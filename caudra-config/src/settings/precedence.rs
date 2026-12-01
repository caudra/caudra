//! Which layer sets a key's value in force, the one order every reader of
//! the settings shares. Highest first:
//!
//! 1. the process's command line,
//! 2. the key's environment variable, when it wins over every file
//!    ([`SettingKey::env_overrides`]),
//! 3. the project's `.caudra/caudra.toml`,
//! 4. the global `caudra.toml`,
//! 5. the key's environment variable, when it only stands in for a key the
//!    files leave unset, as `[websearch]` falls back to Workcell's variables,
//! 6. the key's default.
//!
//! A variable the process takes for no value of the key counts for none. A
//! new layer, such as a policy, goes in here once.

use serde::Serialize;

use super::{CommandLine, FromEnv, SettingKey, Stored};

/// Reads one environment variable of the answering process.
pub type EnvReader<'a> = Box<dyn Fn(&str) -> Option<String> + 'a>;

/// The layer a key's value in force comes from, as far as the answering
/// process can tell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Default,
    Global,
    Project,
    Env,
    Cli,
}

/// What the answering process sets keys to for its run.
pub struct Overrides<'a> {
    pub env: EnvReader<'a>,
    pub command_line: &'a CommandLine,
}

/// A key's value in force and where it comes from.
#[derive(Debug, PartialEq)]
pub struct InForce {
    pub effective: Option<Stored>,
    pub source: Source,
    /// The key's variable holds text the process ignores.
    pub env_invalid: bool,
}

impl SettingKey {
    /// The key's value in force while the global file holds `global` and
    /// the project `project`, under the process's `overrides`.
    pub fn in_force(
        self,
        global: Option<&Stored>,
        project: Option<&Stored>,
        overrides: &Overrides<'_>,
    ) -> InForce {
        let from_env = self
            .field
            .env
            .and_then(|name| (overrides.env)(name))
            .and_then(|text| self.from_env(&text));
        let env_invalid = from_env == Some(FromEnv::Invalid);
        let from_env = match from_env {
            Some(FromEnv::Value(value)) => Some(value),
            Some(FromEnv::Invalid) | None => None,
        };
        let (source, effective) = overrides
            .command_line
            .value(self)
            .map(|value| (Source::Cli, value))
            .or_else(|| {
                from_env
                    .clone()
                    .filter(|_| self.env_overrides())
                    .map(|value| (Source::Env, value))
            })
            .or_else(|| project.cloned().map(|value| (Source::Project, value)))
            .or_else(|| global.cloned().map(|value| (Source::Global, value)))
            .or_else(|| from_env.map(|value| (Source::Env, value)))
            .map_or_else(
                || (Source::Default, self.default_value()),
                |(source, value)| (source, Some(value)),
            );
        InForce {
            effective,
            source,
            env_invalid,
        }
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{CommandLine, Overrides, Source, Stored};
    use crate::settings::SettingKey;

    const UPDATE_CHECK: &str = "ui.update_check";
    const WEBSEARCH_MODE: &str = "websearch.mode";
    const SNAPSHOTS_ENABLED: &str = "storage.snapshots.enabled";
    const ON: &str = "1";
    const ALL: &str = "all";

    #[test_case(SNAPSHOTS_ENABLED, None, true, true, true, Source::Cli ; "the_command_line")]
    #[test_case(UPDATE_CHECK, Some(ON), false, true, true, Source::Env ; "a_variable_over_the_files")]
    #[test_case(UPDATE_CHECK, None, false, true, true, Source::Project ; "the_project")]
    #[test_case(UPDATE_CHECK, None, false, false, true, Source::Global ; "the_global_file")]
    #[test_case(WEBSEARCH_MODE, Some(ALL), false, false, true, Source::Global ; "the_global_file_over_a_stand_in")]
    #[test_case(WEBSEARCH_MODE, Some(ALL), false, false, false, Source::Env ; "a_stand_in_for_an_unset_key")]
    #[test_case(UPDATE_CHECK, None, false, false, false, Source::Default ; "the_default")]
    fn the_highest_layer_that_sets_a_key_wins(
        path: &str,
        variable: Option<&str>,
        no_snapshots: bool,
        in_project: bool,
        in_global: bool,
        expected: Source,
    ) {
        let command_line = CommandLine {
            no_snapshots,
            ..CommandLine::default()
        };
        let overrides = Overrides {
            env: Box::new(|_| variable.map(str::to_owned)),
            command_line: &command_line,
        };
        let set = |set: bool| set.then_some(Stored::Hidden);

        let in_force = SettingKey::find(path).unwrap().in_force(
            set(in_global).as_ref(),
            set(in_project).as_ref(),
            &overrides,
        );

        assert_eq!(in_force.source, expected);
    }
}
