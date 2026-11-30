use std::collections::BTreeSet;
use std::path::PathBuf;

use caudra_storage::sessions::PermissionMode;
use serde::Deserialize;
use thiserror::Error;

use crate::{ConfigField, ConfigValue};

pub const LINK_TABLE: &str = "link";
const ROOTS_FIELD: &str = "roots";
const NOT_ABSOLUTE: &str = "is not an absolute path";
const PERMISSION_MODES: &[&str] = &["ask", "auto", "yolo"];
const SERVICES: &[&str] = &["workbench", "terminal", "browser", "mail", "memory"];

/// What a linked process serves its hubs besides ACP: files, changes, and
/// search; terminals; the browser; agent messaging; global memory sync.
#[derive(Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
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

    /// The name `[link] services` lists it by.
    pub fn name(self) -> &'static str {
        match self {
            Self::Workbench => SERVICES[0],
            Self::Terminal => SERVICES[1],
            Self::Browser => SERVICES[2],
            Self::Mail => SERVICES[3],
            Self::Memory => SERVICES[4],
        }
    }
}

/// The `[link]` table as written. Global-only, so a repository cannot widen
/// what a hub may do on this machine.
#[derive(Deserialize, Default, Debug, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct LinkFileConfig {
    pub hubs: Option<Vec<String>>,
    pub allow_new_sessions: Option<bool>,
    pub roots: Option<Vec<PathBuf>>,
    pub max_permission_mode: Option<PermissionMode>,
    pub services: Option<BTreeSet<LinkService>>,
    pub auto_local: Option<bool>,
    pub mail_hub: Option<String>,
}

impl LinkFileConfig {
    pub(crate) fn merge(&mut self, overlay: Self) {
        let Self {
            hubs,
            allow_new_sessions,
            roots,
            max_permission_mode,
            services,
            auto_local,
            mail_hub,
        } = overlay;
        self.hubs = hubs.or(self.hubs.take());
        self.allow_new_sessions = allow_new_sessions.or(self.allow_new_sessions);
        self.roots = roots.or(self.roots.take());
        self.max_permission_mode = max_permission_mode.or(self.max_permission_mode.take());
        self.services = services.or(self.services.take());
        self.auto_local = auto_local.or(self.auto_local);
        self.mail_hub = mail_hub.or(self.mail_hub.take());
    }
}

/// What this process lets the hubs it links to do. `allow_new_sessions` is
/// `None` until set, since its default depends on the process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkConfig {
    /// The paired hubs to link to, by id or label; empty links to all of them.
    pub hubs: Vec<String>,
    pub allow_new_sessions: Option<bool>,
    pub roots: Vec<PathBuf>,
    pub max_permission_mode: PermissionMode,
    pub services: BTreeSet<LinkService>,
    pub auto_local: bool,
    pub mail_hub: Option<String>,
}

impl Default for LinkConfig {
    fn default() -> Self {
        Self {
            hubs: Vec::new(),
            allow_new_sessions: None,
            roots: Vec::new(),
            max_permission_mode: PermissionMode::Auto,
            services: LinkService::ALL.into(),
            auto_local: true,
            mail_hub: None,
        }
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
#[error("invalid config: link.{ROOTS_FIELD}: \"{}\" {NOT_ABSOLUTE}", .0.display())]
pub struct LinkConfigError(PathBuf);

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
            description: "The hubs paired with `caudra link` that this process links to, each by the id or label `caudra link list` shows. Empty links to every hub not revoked",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "allow_new_sessions",
            ty: "bool",
            default: ConfigValue::Varies("`true` for `caudra node`, `false` for the TUI"),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "Lets a hub start sessions here, each in one of `roots`. When off, a hub reaches only the sessions this process already runs",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: ROOTS_FIELD,
            ty: "string[]",
            default: ConfigValue::Varies("the directory the process starts in"),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "Absolute paths of the directories a hub may start sessions in and reach files, searches, terminals, and browser file URLs under. A symlink that leads out of them is refused. `caudra node --root` replaces them",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "max_permission_mode",
            ty: "string",
            default: ConfigValue::Str("auto"),
            min: None,
            max: None,
            env: None,
            choices: PERMISSION_MODES,
            description: "The highest permission mode a session a hub starts or changes runs in. A hub asking for more is refused, and `caudra serve --yolo` or `--auto` never raises it",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "services",
            ty: "string[]",
            default: ConfigValue::Toml(r#"["workbench", "terminal", "browser", "mail", "memory"]"#),
            min: None,
            max: None,
            env: None,
            choices: SERVICES,
            description: "What a hub reaches besides sessions: `workbench` for files, changes, and search, `terminal`, `browser`, `mail` for experimental agent messaging, and `memory` for experimental sync of the global memory collections this machine accepts from the hub. Services left out are refused",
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
                "the local server when `auto_local` is on, otherwise the only selected paired hub",
            ),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "The paired hub that holds this machine's experimental agent messaging mail, by id or label. With `auto_local` off and several hubs selected, set this to choose one",
            ..ConfigField::GLOBAL
        },
    ];

    pub(crate) fn from_file(file: LinkFileConfig) -> Result<Self, LinkConfigError> {
        let defaults = Self::default();
        let roots = file.roots.unwrap_or_default();
        if let Some(relative) = roots.iter().find(|root| !root.is_absolute()) {
            return Err(LinkConfigError(relative.clone()));
        }
        Ok(Self {
            hubs: file.hubs.unwrap_or_default(),
            allow_new_sessions: file.allow_new_sessions,
            roots,
            max_permission_mode: file
                .max_permission_mode
                .unwrap_or(defaults.max_permission_mode),
            services: file.services.unwrap_or(defaults.services),
            auto_local: file.auto_local.unwrap_or(defaults.auto_local),
            mail_hub: file.mail_hub,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use caudra_storage::sessions::PermissionMode;
    use test_case::test_case;

    use super::{LinkConfig, LinkConfigError, LinkFileConfig, LinkService};

    const RELATIVE_ROOT: &str = "projects";
    const ABSOLUTE_ROOT: &str = "/srv/projects";
    const MAIL_HUB: &str = "home";
    const OTHER_HUB: &str = "office";

    #[test]
    fn link_defaults_to_auto_with_every_service() {
        let config = LinkConfig::from_file(LinkFileConfig::default()).unwrap();

        assert_eq!(config, LinkConfig::default());
        assert_eq!(config.max_permission_mode, PermissionMode::Auto);
        assert_eq!(config.services, LinkService::ALL.into());
        assert!(config.auto_local);
        assert!(config.mail_hub.is_none());
    }

    #[test]
    fn link_reads_every_key() {
        let file: LinkFileConfig = toml::from_str(&format!(
            "hubs = [\"home\"]\nallow_new_sessions = false\nroots = [\"{ABSOLUTE_ROOT}\"]\n\
             max_permission_mode = \"ask\"\nservices = [\"terminal\", \"mail\"]\nauto_local = false\n\
             mail_hub = \"{MAIL_HUB}\"\n"
        ))
        .unwrap();

        let config = LinkConfig::from_file(file).unwrap();

        assert_eq!(
            config,
            LinkConfig {
                hubs: vec!["home".to_owned()],
                allow_new_sessions: Some(false),
                roots: vec![PathBuf::from(ABSOLUTE_ROOT)],
                max_permission_mode: PermissionMode::Ask,
                services: [LinkService::Terminal, LinkService::Mail].into(),
                auto_local: false,
                mail_hub: Some(MAIL_HUB.into()),
            }
        );
    }

    #[test]
    fn link_refuses_a_relative_root() {
        let file = LinkFileConfig {
            roots: Some(vec![PathBuf::from(RELATIVE_ROOT)]),
            ..LinkFileConfig::default()
        };

        assert_eq!(
            LinkConfig::from_file(file),
            Err(LinkConfigError(PathBuf::from(RELATIVE_ROOT)))
        );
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
            LinkConfig::from_file(file).unwrap().mail_hub.as_deref(),
            Some(expected)
        );
    }

    #[test]
    fn link_refuses_an_unknown_service() {
        let parsed = toml::from_str::<LinkFileConfig>("services = [\"shell\"]\n");

        assert!(parsed.is_err());
    }
}
