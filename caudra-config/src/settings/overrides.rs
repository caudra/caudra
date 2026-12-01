//! What a process's environment and command line set a key to for its run, read the way the
//! process reads them, so a settings page reports the value in force.

use std::sync::OnceLock;

use super::{FieldKind, SettingKey, SettingValue, Stored, checked_list};
use crate::websearch::{BACKENDS_KEY, WEBSEARCH_KEY, environment_backend_list};

/// How a variable spells a switch turned on. Any other text turns it off.
const ENV_ON: [&str; 4] = ["1", "true", "yes", "on"];
const ENV_LIST_SEPARATOR: char = ',';
const SHELL_OUTPUT_FILTER: &str = "agent.shell_output_filter";
const SNAPSHOTS_ENABLED: &str = "storage.snapshots.enabled";

static COMMAND_LINE: OnceLock<CommandLine> = OnceLock::new();

/// What a key's environment variable does to it.
#[derive(Debug, Clone, PartialEq)]
pub enum FromEnv {
    /// The value in force, a secret's only as hidden.
    Value(Stored),
    /// Text the process takes for no value of the key, so it ignores the variable.
    Invalid,
}

/// Whether a switch variable holding `text` turns its switch on.
pub fn env_switch(text: &str) -> bool {
    ENV_ON.contains(&text.trim().to_ascii_lowercase().as_str())
}

/// The whole number `text` spells, `None` when it spells none from `min` to `max`.
pub fn env_whole_number(text: &str, min: Option<u64>, max: Option<u64>) -> Option<u64> {
    text.trim().parse::<u64>().ok().filter(|number| {
        min.is_none_or(|min| *number >= min) && max.is_none_or(|max| *number <= max)
    })
}

impl SettingKey {
    /// What the key's environment variable, holding `text`, does to it. `None` while it is
    /// blank, which sets nothing.
    pub fn from_env(self, text: &str) -> Option<FromEnv> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        if self.field.secret {
            return Some(FromEnv::Value(Stored::Hidden));
        }
        let field = self.field;
        let value = match self.kind()? {
            FieldKind::Bool => Some(SettingValue::Bool(env_switch(text))),
            FieldKind::Integer => env_whole_number(text, field.min, field.max)
                .and_then(|number| i64::try_from(number).ok())
                .map(SettingValue::Integer),
            FieldKind::Float => text
                .parse()
                .ok()
                .filter(|number| {
                    FieldKind::Float
                        .check(field, SettingValue::Float(*number))
                        .is_ok()
                })
                .map(SettingValue::Float),
            FieldKind::Text => Some(SettingValue::Text(text.to_owned())),
            FieldKind::Choice => {
                let choice = text.to_ascii_lowercase();
                field
                    .choices
                    .contains(&choice.as_str())
                    .then_some(SettingValue::Text(choice))
            }
            FieldKind::List if self.table == [WEBSEARCH_KEY] && field.name == BACKENDS_KEY => {
                environment_backend_list(text).map(|backends| {
                    SettingValue::List(
                        backends
                            .into_iter()
                            .map(|backend| backend.as_str().to_owned())
                            .collect(),
                    )
                })
            }
            FieldKind::List => {
                let items: Vec<String> = text
                    .split(ENV_LIST_SEPARATOR)
                    .map(str::trim)
                    .filter(|item| !item.is_empty())
                    .map(str::to_owned)
                    .collect();
                checked_list(field, &items)
                    .is_ok()
                    .then_some(SettingValue::List(items))
            }
        };
        Some(value.map_or(FromEnv::Invalid, |value| {
            FromEnv::Value(Stored::Value { value })
        }))
    }

    /// Whether the key's variable wins over every file, or only stands in for a key the global
    /// file leaves unset, as `[websearch]` falls back to Workcell's variables.
    pub fn env_overrides(self) -> bool {
        self.table.first() != Some(&WEBSEARCH_KEY)
    }
}

/// The settings a process's command line overrides for its whole run.
#[derive(Debug, Clone, Default)]
pub struct CommandLine {
    /// `--no-rtk`, which turns `agent.shell_output_filter` off.
    pub no_rtk: bool,
    /// `--no-snapshots`, which turns `storage.snapshots.enabled` off.
    pub no_snapshots: bool,
}

impl CommandLine {
    /// Keeps this process's command line for [`Self::of_process`]. Only the first call counts.
    pub fn record(self) {
        let _ = COMMAND_LINE.set(self);
    }

    /// The command line [`Self::record`] kept, none while nothing was kept.
    pub fn of_process() -> &'static Self {
        COMMAND_LINE.get_or_init(Self::default)
    }

    /// What the command line sets `key` to, `None` when it leaves the key alone.
    pub fn value(&self, key: SettingKey) -> Option<Stored> {
        let off = match key.path().as_str() {
            SHELL_OUTPUT_FILTER => self.no_rtk,
            SNAPSHOTS_ENABLED => self.no_snapshots,
            _ => false,
        };
        off.then_some(Stored::Value {
            value: SettingValue::Bool(false),
        })
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const UPDATE_CHECK: &str = "ui.update_check";
    const MAX_EAGER_LOAD: &str = "storage.max_eager_load_mb";
    const MODE: &str = "websearch.mode";
    const BACKENDS: &str = "websearch.backends";
    const THEME: &str = "ui.theme";

    fn value(value: SettingValue) -> Option<FromEnv> {
        Some(FromEnv::Value(Stored::Value { value }))
    }

    fn list(items: &[&str]) -> SettingValue {
        SettingValue::List(items.iter().map(|item| (*item).to_owned()).collect())
    }

    #[test_case(UPDATE_CHECK, " yes ", value(SettingValue::Bool(true)); "a_switch_turned_on")]
    #[test_case(UPDATE_CHECK, "0", value(SettingValue::Bool(false)); "a_switch_turned_off")]
    #[test_case(UPDATE_CHECK, "maybe", value(SettingValue::Bool(false)); "text_that_turns_a_switch_off")]
    #[test_case(UPDATE_CHECK, "  ", None; "a_blank_variable")]
    #[test_case(MAX_EAGER_LOAD, "64", value(SettingValue::Integer(64)); "a_number")]
    #[test_case(MAX_EAGER_LOAD, "large", Some(FromEnv::Invalid); "text_for_a_number")]
    #[test_case(MAX_EAGER_LOAD, "0", Some(FromEnv::Invalid); "a_number_below_the_minimum")]
    #[test_case(MODE, "ALL", value(SettingValue::Text("all".into())); "a_choice")]
    #[test_case(MODE, "random", Some(FromEnv::Invalid); "no_choice")]
    #[test_case(BACKENDS, "searxng,exa-mcp", value(list(&["searxng", "exa-mcp"])); "a_backend_list")]
    #[test_case(BACKENDS, "disabled", value(list(&[])); "no_backend")]
    #[test_case(BACKENDS, "brave,brave", Some(FromEnv::Invalid); "a_backend_twice")]
    fn a_variable_reads_as_the_process_reads_it(path: &str, text: &str, expected: Option<FromEnv>) {
        assert_eq!(SettingKey::find(path).unwrap().from_env(text), expected);
    }

    #[test_case(MAX_EAGER_LOAD, true; "a_storage_key")]
    #[test_case(MODE, false; "a_websearch_key")]
    fn only_websearch_variables_stand_in_for_an_unset_key(path: &str, overrides: bool) {
        assert_eq!(SettingKey::find(path).unwrap().env_overrides(), overrides);
    }

    #[test_case(SHELL_OUTPUT_FILTER, true; "no_rtk")]
    #[test_case(SNAPSHOTS_ENABLED, true; "no_snapshots")]
    #[test_case(THEME, false; "a_key_no_flag_sets")]
    fn a_flag_turns_its_key_off(path: &str, set: bool) {
        let command_line = CommandLine {
            no_rtk: true,
            no_snapshots: true,
        };
        let expected = set.then_some(Stored::Value {
            value: SettingValue::Bool(false),
        });
        assert_eq!(
            command_line.value(SettingKey::find(path).unwrap()),
            expected
        );
    }

    #[test]
    fn no_flag_sets_nothing() {
        let key = SettingKey::find(SNAPSHOTS_ENABLED).unwrap();
        assert_eq!(CommandLine::default().value(key), None);
    }
}
