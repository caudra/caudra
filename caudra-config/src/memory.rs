use std::path::{Path, PathBuf};

use caudra_storage::memory_collections::{Collection, CollectionError};
use caudra_storage::paths;
use globset::{Glob, GlobBuilder};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{ConfigField, ConfigValue};

pub const MEMORY_TABLE: &str = "memory";
pub const COLLECTIONS_TABLE: &str = "memory.collections";
const HOME_PREFIX: &str = "~/";
const CATCH_ALL_PREFIX: &str = "**";
/// Whether a project keeps a topic index when `[memory] index` is unset.
pub const INDEX_DEFAULT: bool = false;

/// The `[memory]` table as written. Global-only, so a repository cannot move
/// its notes into a collection other projects read, or read theirs.
#[derive(Deserialize, Default, Debug, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct MemoryFileConfig {
    pub global_dir: Option<String>,
    pub global_decisions: Option<bool>,
    pub index: Option<bool>,
    pub collections: Option<Vec<CollectionRuleFile>>,
}

/// One `[[memory.collections]]` element as written.
#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub struct CollectionRuleFile {
    pub name: String,
    pub projects: Vec<String>,
}

impl MemoryFileConfig {
    pub(crate) fn merge(&mut self, overlay: Self) {
        self.global_dir = overlay.global_dir.or(self.global_dir.take());
        self.global_decisions = overlay.global_decisions.or(self.global_decisions);
        self.index = overlay.index.or(self.index);
        self.collections = overlay.collections.or(self.collections.take());
    }
}

/// Which global memory collections a project sees, and where they live.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct MemoryConfig {
    /// A folder synced outside Caudra that holds the collections instead of
    /// the state directory.
    pub global_dir: Option<PathBuf>,
    /// Lets the decision engine read global notes.
    pub global_decisions: bool,
    /// Keeps a topic index at the head of a project's memory view, which
    /// dreams write and recall reads.
    pub index: bool,
    pub collections: Vec<CollectionRule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CollectionRule {
    pub collection: Collection,
    /// Globs over project roots, `~/` already expanded.
    pub projects: Vec<String>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum MemoryConfigError {
    #[error("invalid config: memory.collections: {0}")]
    Name(#[from] CollectionError),
    #[error(
        "invalid config: memory.collections `{collection}`: project pattern `{pattern}` must start with `/`, `~/` or `**`"
    )]
    RelativePattern { collection: String, pattern: String },
    #[error(
        "invalid config: memory.collections `{collection}`: project pattern `{pattern}`: {reason}"
    )]
    Pattern {
        collection: String,
        pattern: String,
        reason: String,
    },
    #[error("invalid config: memory.global_dir `{0}` must be an absolute path or start with `~/`")]
    RelativeGlobalDir(String),
}

impl MemoryConfig {
    pub const FIELDS: &[ConfigField] = &[
        ConfigField {
            name: "global_dir",
            ty: "string",
            default: ConfigValue::Varies("`global/` in the state directory"),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "A folder that holds the global memory collections instead, such as one a file sync tool keeps in step between machines. Each collection is a `<collection>/memories/` folder in it. While the folder is missing, global notes stay out of the view and recall, and nothing is deleted. Dreams never change the collections in this folder",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "global_decisions",
            ty: "bool",
            default: ConfigValue::Bool(false),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "Lets the decision engine read global notes: recall, search ranking and duplicate advice then cover the collections a project sees, and `memory_scope` and a dream's decision features may judge them. When off, the engine reads only project notes",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "index",
            ty: "bool",
            default: ConfigValue::Bool(INDEX_DEFAULT),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "Keeps a topic index at the head of the memory view once a project's notes no longer fit a line each. Dreams write its rows, each naming a kind of task and up to 4 notes it needs, at most 40 rows and 4 KiB, and recall reads them for candidates. A row whose note changed stays out until the next dream rewrites the index",
            ..ConfigField::GLOBAL
        },
    ];

    pub const COLLECTION_FIELDS: &[ConfigField] = &[
        ConfigField {
            name: "name",
            ty: "string",
            default: ConfigValue::Required("\"work\""),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "The collection: lowercase ASCII letters, digits and `-`, at most 64 bytes",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "projects",
            ty: "string[]",
            default: ConfigValue::Required("[\"~/work/**\"]"),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "Globs over project roots that see this collection, such as `~/work/**`. A linked worktree matches as its main checkout. `**` matches every project",
            ..ConfigField::GLOBAL
        },
    ];

    pub(crate) fn from_file(file: MemoryFileConfig) -> Result<Self, MemoryConfigError> {
        let global_dir = file
            .global_dir
            .map(|dir| expand_home(&dir).ok_or(MemoryConfigError::RelativeGlobalDir(dir)))
            .transpose()?;
        let collections = file
            .collections
            .unwrap_or_default()
            .into_iter()
            .map(CollectionRule::from_file)
            .collect::<Result<_, _>>()?;
        Ok(Self {
            global_dir,
            global_decisions: file.global_decisions.unwrap_or_default(),
            index: file.index.unwrap_or(INDEX_DEFAULT),
            collections,
        })
    }

    /// The collections the project rooted at `root` sees, the one it writes
    /// to first: every collection a rule matches, in file order, or the
    /// fallback when none does.
    pub fn visible(&self, root: &Path) -> Vec<Collection> {
        let path = root.to_string_lossy();
        let mut visible: Vec<Collection> = Vec::new();
        for rule in &self.collections {
            if !visible.contains(&rule.collection) && rule.matches(&path) {
                visible.push(rule.collection.clone());
            }
        }
        if visible.is_empty() {
            visible.push(Collection::fallback());
        }
        visible
    }
}

impl CollectionRule {
    fn from_file(file: CollectionRuleFile) -> Result<Self, MemoryConfigError> {
        let collection = Collection::new(&file.name)?;
        let projects = file
            .projects
            .into_iter()
            .map(|pattern| {
                let expanded = match pattern.starts_with(CATCH_ALL_PREFIX) {
                    true => Some(pattern.clone()),
                    false => expand_home(&pattern).map(|path| path.to_string_lossy().into_owned()),
                };
                let expanded = expanded.ok_or_else(|| MemoryConfigError::RelativePattern {
                    collection: file.name.clone(),
                    pattern: pattern.clone(),
                })?;
                glob(&expanded).map_err(|error| MemoryConfigError::Pattern {
                    collection: file.name.clone(),
                    pattern,
                    reason: error.kind().to_string(),
                })?;
                Ok::<_, MemoryConfigError>(expanded)
            })
            .collect::<Result<_, _>>()?;
        Ok(Self {
            collection,
            projects,
        })
    }

    fn matches(&self, path: &str) -> bool {
        self.projects
            .iter()
            .any(|pattern| glob(pattern).is_ok_and(|glob| glob.compile_matcher().is_match(path)))
    }
}

fn glob(pattern: &str) -> Result<Glob, globset::Error> {
    GlobBuilder::new(pattern)
        .literal_separator(true)
        .backslash_escape(false)
        .build()
}

/// `path` with a leading `~/` made the home directory, or `None` when it is
/// relative.
fn expand_home(path: &str) -> Option<PathBuf> {
    match path.strip_prefix(HOME_PREFIX) {
        Some(rest) => paths::home().map(|home| home.join(rest)),
        None => Some(PathBuf::from(path)).filter(|path| path.is_absolute()),
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const WORK: &str = "work";
    const CLIENT: &str = "client";
    const EVERYTHING: &str = "everything";
    #[cfg(not(windows))]
    const WORK_PROJECT: &str = "/home/me/work/api";
    #[cfg(not(windows))]
    const CLIENT_PROJECT: &str = "/home/me/work/client-a";
    #[cfg(not(windows))]
    const NESTED_CLIENT_PROJECT: &str = "/home/me/work/client-a/nested";
    #[cfg(not(windows))]
    const HOBBY_PROJECT: &str = "/home/me/hobby/game";
    #[cfg(windows)]
    const WORK_PROJECT: &str = r"C:\Users\me\work\api";
    #[cfg(windows)]
    const CLIENT_PROJECT: &str = r"C:\Users\me\work\client-a";
    #[cfg(windows)]
    const NESTED_CLIENT_PROJECT: &str = r"C:\Users\me\work\client-a\nested";
    #[cfg(windows)]
    const HOBBY_PROJECT: &str = r"C:\Users\me\hobby\game";

    fn config(rules: &str) -> MemoryConfig {
        MemoryConfig::from_file(toml::from_str(rules).unwrap()).unwrap()
    }

    fn names(visible: Vec<Collection>) -> Vec<String> {
        visible.iter().map(ToString::to_string).collect()
    }

    #[cfg(not(windows))]
    const RULES: &str = r#"
[[collections]]
name = "work"
projects = ["/home/me/work/**"]

[[collections]]
name = "client"
projects = ["/home/me/work/client-*"]
"#;
    #[cfg(windows)]
    const RULES: &str = r#"
[[collections]]
name = "work"
projects = ['C:\Users\me\work\**']

[[collections]]
name = "client"
projects = ['C:\Users\me\work\client-*']
"#;

    #[test_case(HOBBY_PROJECT, &["default"] ; "no_match_uses_the_fallback")]
    #[test_case(WORK_PROJECT, &[WORK] ; "one_match")]
    #[test_case(CLIENT_PROJECT, &[WORK, CLIENT] ; "first_match_writes")]
    fn rules_pick_the_visible_collections(root: &str, expected: &[&str]) {
        assert_eq!(names(config(RULES).visible(Path::new(root))), expected);
    }

    #[test]
    fn a_catch_all_replaces_the_fallback() {
        let rules =
            format!("{RULES}\n[[collections]]\nname = \"{EVERYTHING}\"\nprojects = [\"**\"]\n");

        let config = config(&rules);

        assert_eq!(
            names(config.visible(Path::new(HOBBY_PROJECT))),
            [EVERYTHING]
        );
        assert_eq!(
            names(config.visible(Path::new(CLIENT_PROJECT))),
            [WORK, CLIENT, EVERYTHING]
        );
    }

    #[test]
    fn a_star_stays_in_one_directory() {
        let config = config(RULES);

        assert_eq!(
            names(config.visible(Path::new(NESTED_CLIENT_PROJECT))),
            [WORK]
        );
    }

    #[test]
    fn home_is_expanded_in_patterns_and_the_global_dir() {
        let Some(home) = paths::home() else {
            return;
        };
        let config = config(
            "global_dir = \"~/sync/caudra\"\n[[collections]]\nname = \"work\"\nprojects = [\"~/work/**\"]\n",
        );

        assert_eq!(config.global_dir, Some(home.join("sync/caudra")));
        assert_eq!(names(config.visible(&home.join("work/api"))), [WORK]);
    }

    #[test_case("[[collections]]\nname = \"Work\"\nprojects = [\"**\"]\n" ; "invalid_name")]
    #[test_case("[[collections]]\nname = \"../x\"\nprojects = [\"**\"]\n" ; "traversing_name")]
    #[test_case("[[collections]]\nname = \"work\"\nprojects = [\"work/**\"]\n" ; "relative_pattern")]
    #[test_case("[[collections]]\nname = \"work\"\nprojects = [\"/a/[\"]\n" ; "broken_pattern")]
    #[test_case("global_dir = \"sync\"\n" ; "relative_global_dir")]
    fn invalid_rules_are_refused(text: &str) {
        let file: MemoryFileConfig = toml::from_str(text).unwrap();

        assert!(MemoryConfig::from_file(file).is_err());
    }

    #[test]
    fn an_unknown_key_is_refused() {
        assert!(toml::from_str::<MemoryFileConfig>("collection = \"work\"\n").is_err());
    }
}
