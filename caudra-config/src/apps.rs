use serde::Deserialize;

use crate::{ConfigError, ConfigField, ConfigValue, check_range};

pub const APPS_TABLE: &str = "apps";
const WALL_TIME_SECS_FIELD: &str = "wall_time_secs";
const MEMORY_MB_FIELD: &str = "memory_mb";
const HOST_CALLS_FIELD: &str = "host_calls";
const STATE_MB_FIELD: &str = "state_mb";
const ALLOW_PRIVATE_NETWORK_FIELD: &str = "allow_private_network";
const TRIGGER_CATCH_UP_FIELD: &str = "trigger_catch_up";
const TRIGGER_RUNS_PER_HOUR_FIELD: &str = "trigger_runs_per_hour";
pub const DEFAULT_APP_WALL_TIME_SECS: u32 = 30;
pub const MIN_APP_WALL_TIME_SECS: u32 = 1;
pub const MAX_APP_WALL_TIME_SECS: u32 = 600;
pub const DEFAULT_APP_MEMORY_MB: u32 = 64;
pub const MIN_APP_MEMORY_MB: u32 = 16;
pub const MAX_APP_MEMORY_MB: u32 = 1024;
pub const DEFAULT_APP_HOST_CALLS: u32 = 1_000;
pub const MIN_APP_HOST_CALLS: u32 = 1;
pub const MAX_APP_HOST_CALLS: u32 = 100_000;
pub const DEFAULT_APP_STATE_MB: u32 = 16;
pub const MIN_APP_STATE_MB: u32 = 1;
pub const MAX_APP_STATE_MB: u32 = 1024;
pub const DEFAULT_TRIGGER_CATCH_UP: u32 = 1;
pub const MIN_TRIGGER_CATCH_UP: u32 = 1;
pub const MAX_TRIGGER_CATCH_UP: u32 = 24;
pub const DEFAULT_TRIGGER_RUNS_PER_HOUR: u32 = 60;
pub const MIN_TRIGGER_RUNS_PER_HOUR: u32 = 1;
pub const MAX_TRIGGER_RUNS_PER_HOUR: u32 = 3_600;
const BYTES_PER_MB: u64 = 1024 * 1024;

/// The `[apps]` table as written. Global-only, so a repository cannot raise the limits or open
/// private networks to the apps every project shares.
#[derive(Deserialize, Default, Debug, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct AppsFileConfig {
    pub wall_time_secs: Option<u32>,
    pub memory_mb: Option<u32>,
    pub host_calls: Option<u32>,
    pub state_mb: Option<u32>,
    pub allow_private_network: Option<bool>,
    pub trigger_catch_up: Option<u32>,
    pub trigger_runs_per_hour: Option<u32>,
}

impl AppsFileConfig {
    pub(crate) fn merge(&mut self, overlay: Self) {
        self.wall_time_secs = overlay.wall_time_secs.or(self.wall_time_secs);
        self.memory_mb = overlay.memory_mb.or(self.memory_mb);
        self.host_calls = overlay.host_calls.or(self.host_calls);
        self.state_mb = overlay.state_mb.or(self.state_mb);
        self.allow_private_network = overlay.allow_private_network.or(self.allow_private_network);
        self.trigger_catch_up = overlay.trigger_catch_up.or(self.trigger_catch_up);
        self.trigger_runs_per_hour = overlay.trigger_runs_per_hour.or(self.trigger_runs_per_hour);
    }
}

/// Limits on one call of an app's tool, what its requests may reach, and how often triggers run
/// it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppsConfig {
    pub wall_time_secs: u32,
    pub memory_mb: u32,
    pub host_calls: u32,
    pub state_mb: u32,
    pub allow_private_network: bool,
    pub trigger_catch_up: u32,
    pub trigger_runs_per_hour: u32,
}

impl AppsConfig {
    pub const FIELDS: &[ConfigField] = &[
        ConfigField {
            name: WALL_TIME_SECS_FIELD,
            ty: "u32",
            default: ConfigValue::U64(DEFAULT_APP_WALL_TIME_SECS as u64),
            min: Some(MIN_APP_WALL_TIME_SECS as u64),
            max: Some(MAX_APP_WALL_TIME_SECS as u64),
            env: None,
            choices: &[],
            description: "Longest one tool call may run, in seconds, its HTTP requests included",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: MEMORY_MB_FIELD,
            ty: "u32",
            default: ConfigValue::U64(DEFAULT_APP_MEMORY_MB as u64),
            min: Some(MIN_APP_MEMORY_MB as u64),
            max: Some(MAX_APP_MEMORY_MB as u64),
            env: None,
            choices: &[],
            description: "Memory one tool call may use, in MiB",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: HOST_CALLS_FIELD,
            ty: "u32",
            default: ConfigValue::U64(DEFAULT_APP_HOST_CALLS as u64),
            min: Some(MIN_APP_HOST_CALLS as u64),
            max: Some(MAX_APP_HOST_CALLS as u64),
            env: None,
            choices: &[],
            description: "Most `ctx` calls, such as state reads and HTTP requests, in one tool call",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: STATE_MB_FIELD,
            ty: "u32",
            default: ConfigValue::U64(DEFAULT_APP_STATE_MB as u64),
            min: Some(MIN_APP_STATE_MB as u64),
            max: Some(MAX_APP_STATE_MB as u64),
            env: None,
            choices: &[],
            description: "State one app may keep, keys and values together, in MiB. A call that would grow it past this fails and writes nothing",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: ALLOW_PRIVATE_NETWORK_FIELD,
            ty: "bool",
            default: ConfigValue::Bool(false),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "Let `ctx.http` in apps reach loopback and private network hosts. Without it, apps reach public hosts only",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: TRIGGER_CATCH_UP_FIELD,
            ty: "u32",
            default: ConfigValue::U64(DEFAULT_TRIGGER_CATCH_UP as u64),
            min: Some(MIN_TRIGGER_CATCH_UP as u64),
            max: Some(MAX_TRIGGER_CATCH_UP as u64),
            env: None,
            choices: &[],
            description: "How many of a schedule's occurrences missed while `caudra serve` was stopped run when it starts, the latest ones. The older ones are logged as skipped",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: TRIGGER_RUNS_PER_HOUR_FIELD,
            ty: "u32",
            default: ConfigValue::U64(DEFAULT_TRIGGER_RUNS_PER_HOUR as u64),
            min: Some(MIN_TRIGGER_RUNS_PER_HOUR as u64),
            max: Some(MAX_TRIGGER_RUNS_PER_HOUR as u64),
            env: None,
            choices: &[],
            description: "Most runs of one app trigger in a rolling hour. Further schedule occurrences are logged as limited, and further webhook deliveries get HTTP 429",
            ..ConfigField::GLOBAL
        },
    ];

    pub fn validate(&self) -> Result<(), ConfigError> {
        [
            (
                WALL_TIME_SECS_FIELD,
                self.wall_time_secs,
                MIN_APP_WALL_TIME_SECS,
                MAX_APP_WALL_TIME_SECS,
            ),
            (
                MEMORY_MB_FIELD,
                self.memory_mb,
                MIN_APP_MEMORY_MB,
                MAX_APP_MEMORY_MB,
            ),
            (
                HOST_CALLS_FIELD,
                self.host_calls,
                MIN_APP_HOST_CALLS,
                MAX_APP_HOST_CALLS,
            ),
            (
                STATE_MB_FIELD,
                self.state_mb,
                MIN_APP_STATE_MB,
                MAX_APP_STATE_MB,
            ),
            (
                TRIGGER_CATCH_UP_FIELD,
                self.trigger_catch_up,
                MIN_TRIGGER_CATCH_UP,
                MAX_TRIGGER_CATCH_UP,
            ),
            (
                TRIGGER_RUNS_PER_HOUR_FIELD,
                self.trigger_runs_per_hour,
                MIN_TRIGGER_RUNS_PER_HOUR,
                MAX_TRIGGER_RUNS_PER_HOUR,
            ),
        ]
        .into_iter()
        .try_for_each(|(field, value, min, max)| check_range(APPS_TABLE, field, value, min, max))
    }

    pub fn memory_bytes(&self) -> u64 {
        u64::from(self.memory_mb) * BYTES_PER_MB
    }

    pub fn state_bytes(&self) -> u64 {
        u64::from(self.state_mb) * BYTES_PER_MB
    }

    pub(crate) fn from_file(file: AppsFileConfig) -> Self {
        Self {
            wall_time_secs: file.wall_time_secs.unwrap_or(DEFAULT_APP_WALL_TIME_SECS),
            memory_mb: file.memory_mb.unwrap_or(DEFAULT_APP_MEMORY_MB),
            host_calls: file.host_calls.unwrap_or(DEFAULT_APP_HOST_CALLS),
            state_mb: file.state_mb.unwrap_or(DEFAULT_APP_STATE_MB),
            allow_private_network: file.allow_private_network.unwrap_or_default(),
            trigger_catch_up: file.trigger_catch_up.unwrap_or(DEFAULT_TRIGGER_CATCH_UP),
            trigger_runs_per_hour: file
                .trigger_runs_per_hour
                .unwrap_or(DEFAULT_TRIGGER_RUNS_PER_HOUR),
        }
    }
}

impl Default for AppsConfig {
    fn default() -> Self {
        Self::from_file(AppsFileConfig::default())
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const UNKNOWN_FIELD_ERROR: &str = "unknown field";

    fn parsed(text: &str) -> AppsConfig {
        AppsConfig::from_file(toml::from_str(text).unwrap())
    }

    #[test]
    fn an_empty_table_takes_every_default() {
        let apps = parsed("");
        assert_eq!(apps, AppsConfig::default());
        assert_eq!(apps.wall_time_secs, DEFAULT_APP_WALL_TIME_SECS);
        assert!(!apps.allow_private_network);
        apps.validate().unwrap();
    }

    #[test_case(WALL_TIME_SECS_FIELD, MIN_APP_WALL_TIME_SECS ; "wall_time_minimum")]
    #[test_case(WALL_TIME_SECS_FIELD, MAX_APP_WALL_TIME_SECS ; "wall_time_maximum")]
    #[test_case(MEMORY_MB_FIELD, MIN_APP_MEMORY_MB ; "memory_minimum")]
    #[test_case(HOST_CALLS_FIELD, MAX_APP_HOST_CALLS ; "host_calls_maximum")]
    #[test_case(STATE_MB_FIELD, MAX_APP_STATE_MB ; "state_maximum")]
    #[test_case(TRIGGER_CATCH_UP_FIELD, MAX_TRIGGER_CATCH_UP ; "catch_up_maximum")]
    #[test_case(TRIGGER_RUNS_PER_HOUR_FIELD, MIN_TRIGGER_RUNS_PER_HOUR ; "runs_per_hour_minimum")]
    fn a_limit_on_its_bound_is_accepted(field: &str, value: u32) {
        parsed(&format!("{field} = {value}")).validate().unwrap();
    }

    #[test_case(WALL_TIME_SECS_FIELD, MAX_APP_WALL_TIME_SECS + 1 ; "wall_time_above")]
    #[test_case(MEMORY_MB_FIELD, MIN_APP_MEMORY_MB - 1 ; "memory_below")]
    #[test_case(HOST_CALLS_FIELD, MIN_APP_HOST_CALLS - 1 ; "host_calls_below")]
    #[test_case(STATE_MB_FIELD, MAX_APP_STATE_MB + 1 ; "state_above")]
    #[test_case(TRIGGER_CATCH_UP_FIELD, MIN_TRIGGER_CATCH_UP - 1 ; "catch_up_below")]
    #[test_case(TRIGGER_RUNS_PER_HOUR_FIELD, MAX_TRIGGER_RUNS_PER_HOUR + 1 ; "runs_per_hour_above")]
    fn a_limit_out_of_range_is_refused(field: &str, value: u32) {
        let error = parsed(&format!("{field} = {value}"))
            .validate()
            .unwrap_err();
        assert!(
            matches!(
                error,
                ConfigError::OutOfRange { section: APPS_TABLE, field: refused, value: rejected, .. }
                    if refused == field && rejected == value
            ),
            "{error}"
        );
    }

    #[test]
    fn an_unknown_key_is_refused() {
        let error = toml::from_str::<AppsFileConfig>("timeout = 5").unwrap_err();
        assert!(error.to_string().contains(UNKNOWN_FIELD_ERROR), "{error}");
    }

    #[test]
    fn megabytes_convert_to_bytes() {
        let apps = parsed(&format!("{STATE_MB_FIELD} = 2\n{MEMORY_MB_FIELD} = 32"));
        assert_eq!(apps.state_bytes(), 2 * BYTES_PER_MB);
        assert_eq!(apps.memory_bytes(), 32 * BYTES_PER_MB);
    }
}
