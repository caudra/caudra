use serde::Deserialize;

use crate::{ConfigField, ConfigValue};

pub const PUSH_TABLE: &str = "push";
const ALLOW_PRIVATE_ENDPOINTS_FIELD: &str = "allow_private_endpoints";

/// The `[push]` table as written. Global-only, so a repository cannot point
/// the server's pushes at its own network.
#[derive(Deserialize, Default, Debug, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct PushFileConfig {
    pub allow_private_endpoints: Option<bool>,
}

impl PushFileConfig {
    pub(crate) fn merge(&mut self, overlay: Self) {
        self.allow_private_endpoints = overlay
            .allow_private_endpoints
            .or(self.allow_private_endpoints);
    }
}

/// Where `caudra serve` may send push notifications to the mobile apps.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PushConfig {
    pub allow_private_endpoints: bool,
}

impl PushConfig {
    pub const FIELDS: &[ConfigField] = &[ConfigField {
        name: ALLOW_PRIVATE_ENDPOINTS_FIELD,
        ty: "bool",
        default: ConfigValue::Bool(false),
        min: None,
        max: None,
        env: None,
        choices: &[],
        description: "Lets the server push to endpoints on LAN and tailnet addresses, such as a self-hosted ntfy. Loopback and link-local addresses stay refused",
        ..ConfigField::GLOBAL
    }];

    pub(crate) fn from_file(file: PushFileConfig) -> Self {
        Self {
            allow_private_endpoints: file.allow_private_endpoints.unwrap_or_default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{PushConfig, PushFileConfig};

    #[test_case("", false ; "default")]
    #[test_case("allow_private_endpoints = true", true ; "allowed")]
    fn push_reads_allow_private_endpoints(text: &str, allowed: bool) {
        let file: PushFileConfig = toml::from_str(text).unwrap();

        assert_eq!(PushConfig::from_file(file).allow_private_endpoints, allowed);
    }

    #[test]
    fn push_refuses_an_unknown_key() {
        assert!(toml::from_str::<PushFileConfig>("endpoint = \"https://ntfy.sh\"").is_err());
    }
}
