use serde::{Deserialize, Serialize};

use crate::{ConfigField, ConfigValue};

pub const PROJECTS_TABLE: &str = "projects";
const AUTO_BIND_FIELD: &str = "auto_bind";
/// Whether a folder binds to its one matching project when `[projects] auto_bind` is unset.
pub const AUTO_BIND_DEFAULT: bool = true;

/// The `[projects]` table as written. Global-only, so a repository cannot
/// change how this machine binds folders to projects.
#[derive(Deserialize, Default, Debug, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct ProjectsFileConfig {
    pub auto_bind: Option<bool>,
}

impl ProjectsFileConfig {
    pub(crate) fn merge(&mut self, overlay: Self) {
        self.auto_bind = overlay.auto_bind.or(self.auto_bind);
    }
}

/// How this machine binds its folders to projects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ProjectsConfig {
    /// Binds a folder whose evidence matches exactly one project on its own,
    /// rather than only suggesting the match.
    pub auto_bind: bool,
}

impl Default for ProjectsConfig {
    fn default() -> Self {
        Self {
            auto_bind: AUTO_BIND_DEFAULT,
        }
    }
}

impl ProjectsConfig {
    pub const FIELDS: &[ConfigField] = &[ConfigField {
        name: AUTO_BIND_FIELD,
        ty: "bool",
        default: ConfigValue::Bool(AUTO_BIND_DEFAULT),
        min: None,
        max: None,
        env: None,
        choices: &[],
        description: "Binds a folder to a project on its own when its remotes and root commits match exactly one project you know. When off, such a match is only suggested, and you bind the folder yourself",
        ..ConfigField::GLOBAL
    }];

    pub(crate) fn from_file(file: ProjectsFileConfig) -> Self {
        Self {
            auto_bind: file.auto_bind.unwrap_or(AUTO_BIND_DEFAULT),
        }
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{AUTO_BIND_DEFAULT, ProjectsConfig, ProjectsFileConfig};

    #[test_case("", AUTO_BIND_DEFAULT ; "default")]
    #[test_case("auto_bind = false", false ; "off")]
    fn projects_reads_auto_bind(text: &str, expected: bool) {
        let file: ProjectsFileConfig = toml::from_str(text).unwrap();

        assert_eq!(ProjectsConfig::from_file(file).auto_bind, expected);
    }

    #[test]
    fn projects_refuses_an_unknown_key() {
        assert!(toml::from_str::<ProjectsFileConfig>("autobind = false").is_err());
    }
}
