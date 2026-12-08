use serde::{Deserialize, Serialize};

use crate::{ConfigField, ConfigValue};

pub const LINK_TABLE: &str = "link";
const SERVICES: &[&str] = &["workbench", "terminal", "browser", "mail", "memory"];

/// What a linked process serves its hubs besides ACP: files, changes, and
/// search; terminals; the browser; agent messaging; global memory sync.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "snake_case")]
pub enum LinkService {
    Workbench,
    Terminal,
    Browser,
    Mail,
    Memory,
}

impl LinkService {
    pub const ALL: [Self; 5] = [
        Self::Workbench,
        Self::Terminal,
        Self::Browser,
        Self::Mail,
        Self::Memory,
    ];

    /// The name the link limits list it by.
    pub fn name(self) -> &'static str {
        match self {
            Self::Workbench => SERVICES[0],
            Self::Terminal => SERVICES[1],
            Self::Browser => SERVICES[2],
            Self::Mail => SERVICES[3],
            Self::Memory => SERVICES[4],
        }
    }

    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|service| service.name() == name)
    }
}

/// The `[link]` table as written: which hubs this process links to. What
/// they may do here is the node's link limits ([`crate::link_limits`]).
/// Global-only, so a repository cannot point this machine at a hub.
#[derive(Deserialize, Default, Debug, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct LinkFileConfig {
    pub hubs: Option<Vec<String>>,
    pub auto_local: Option<bool>,
    pub mail_hub: Option<String>,
}

impl LinkFileConfig {
    pub(crate) fn merge(&mut self, overlay: Self) {
        let Self {
            hubs,
            auto_local,
            mail_hub,
        } = overlay;
        self.hubs = hubs.or(self.hubs.take());
        self.auto_local = auto_local.or(self.auto_local);
        self.mail_hub = mail_hub.or(self.mail_hub.take());
    }
}

/// Which hubs this process links to, and which holds its mail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkConfig {
    /// The paired hubs `caudra node` and mail-only processes link to, by id
    /// or label; empty links to all of them.
    pub hubs: Vec<String>,
    pub auto_local: bool,
    pub mail_hub: Option<String>,
}

impl Default for LinkConfig {
    fn default() -> Self {
        Self {
            hubs: Vec::new(),
            auto_local: true,
            mail_hub: None,
        }
    }
}

impl LinkConfig {
    pub const FIELDS: &[ConfigField] = &[
        ConfigField {
            name: "hubs",
            ty: "string[]",
            default: ConfigValue::Toml("[]"),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "The hubs paired with `caudra link` that `caudra node` links to, each by the id or label `caudra link list` shows. Empty links to every hub not revoked. A process that only sends mail, such as `caudra --print`, chooses among the same hubs, and a TUI reaches them through its node",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "auto_local",
            ty: "bool",
            default: ConfigValue::Bool(true),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "Links `caudra node` and the TUI to a `caudra serve` of the same state on this machine, through that server's socket",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "mail_hub",
            ty: "string",
            default: ConfigValue::Varies(
                "the local server while `auto_local` is on and it runs, otherwise the only selected paired hub",
            ),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "The paired hub that holds this machine's experimental agent messaging mail, by id or label. With several paired hubs selected and no local server running, set this to choose one",
            ..ConfigField::GLOBAL
        },
    ];

    pub(crate) fn from_file(file: LinkFileConfig) -> Self {
        let defaults = Self::default();
        Self {
            hubs: file.hubs.unwrap_or_default(),
            auto_local: file.auto_local.unwrap_or(defaults.auto_local),
            mail_hub: file.mail_hub,
        }
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{LinkConfig, LinkFileConfig, LinkService};

    const MAIL_HUB: &str = "home";
    const OTHER_HUB: &str = "office";
    const UNKNOWN_SERVICE: &str = "shell";

    #[test]
    fn link_defaults_to_every_hub_and_the_local_server() {
        let config = LinkConfig::from_file(LinkFileConfig::default());

        assert_eq!(config, LinkConfig::default());
        assert!(config.hubs.is_empty());
        assert!(config.auto_local);
        assert!(config.mail_hub.is_none());
    }

    #[test]
    fn link_reads_every_key() {
        let file: LinkFileConfig = toml::from_str(&format!(
            "hubs = [\"home\"]\nauto_local = false\nmail_hub = \"{MAIL_HUB}\"\n"
        ))
        .unwrap();

        assert_eq!(
            LinkConfig::from_file(file),
            LinkConfig {
                hubs: vec!["home".to_owned()],
                auto_local: false,
                mail_hub: Some(MAIL_HUB.into()),
            }
        );
    }

    #[test_case("roots = [\"/srv\"]" ; "roots")]
    #[test_case("allow_new_sessions = true" ; "allow_new_sessions")]
    #[test_case("max_permission_mode = \"ask\"" ; "max_permission_mode")]
    #[test_case("services = [\"terminal\"]" ; "services")]
    fn link_no_longer_holds_the_limits(key: &str) {
        assert!(toml::from_str::<LinkFileConfig>(key).is_err());
    }

    #[test_case(None, MAIL_HUB; "preserve")]
    #[test_case(Some(OTHER_HUB), OTHER_HUB; "override")]
    fn link_merges_mail_hub(overlay: Option<&str>, expected: &str) {
        let mut file = LinkFileConfig {
            mail_hub: Some(MAIL_HUB.into()),
            ..LinkFileConfig::default()
        };
        file.merge(LinkFileConfig {
            mail_hub: overlay.map(str::to_owned),
            ..LinkFileConfig::default()
        });

        assert_eq!(
            LinkConfig::from_file(file).mail_hub.as_deref(),
            Some(expected)
        );
    }

    #[test]
    fn a_service_is_named_as_listed() {
        for service in LinkService::ALL {
            assert_eq!(LinkService::named(service.name()), Some(service));
        }
        assert_eq!(LinkService::named(UNKNOWN_SERVICE), None);
    }
}
