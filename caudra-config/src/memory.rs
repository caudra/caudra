use serde::{Deserialize, Serialize};

use crate::{ConfigField, ConfigValue};

pub const MEMORY_TABLE: &str = "memory";
/// Whether a project keeps a topic index when `[memory] index` is unset.
pub const INDEX_DEFAULT: bool = false;

/// The `[memory]` table as written. Global-only, so a repository cannot change
/// how other projects keep their notes.
#[derive(Deserialize, Default, Debug, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct MemoryFileConfig {
    pub index: Option<bool>,
}

impl MemoryFileConfig {
    pub(crate) fn merge(&mut self, overlay: Self) {
        self.index = overlay.index.or(self.index);
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct MemoryConfig {
    /// Keeps a topic index at the head of a project's memory view, which
    /// dreams write and recall reads.
    pub index: bool,
}

impl MemoryConfig {
    pub const FIELDS: &[ConfigField] = &[ConfigField {
        name: "index",
        ty: "bool",
        default: ConfigValue::Bool(INDEX_DEFAULT),
        min: None,
        max: None,
        env: None,
        choices: &[],
        description: "Keeps a topic index at the head of the memory view once a project's notes no longer fit a line each. Dreams write its rows, each naming a kind of task and up to 4 notes it needs, at most 40 rows and 4 KiB, and recall reads them for candidates. A row whose note changed stays out until the next dream rewrites the index",
        ..ConfigField::GLOBAL
    }];

    pub(crate) fn from_file(file: MemoryFileConfig) -> Self {
        Self {
            index: file.index.unwrap_or(INDEX_DEFAULT),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unknown_key_is_refused() {
        assert!(toml::from_str::<MemoryFileConfig>("collection = \"work\"\n").is_err());
    }
}
