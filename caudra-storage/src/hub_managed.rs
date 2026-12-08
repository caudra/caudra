//! The library entries a hub assigned to this node, kept as files under the
//! persistent state root. Each file carries the entry's bare name; loaders
//! give the entries a scope of their own and name them `hub:<name>`, so a
//! node's own `review` and the hub's `hub:review` never compete.

use std::path::{Path, PathBuf};

use crate::StateDir;

pub const HUB_MANAGED_DIR: &str = "hub-managed";
pub const SKILLS_DIR: &str = "skills";
pub const SYSTEM_PROMPTS_DIR: &str = "system-prompts";
pub const COMMANDS_DIR: &str = "commands";
/// What the hub assigned, which a sync writes after every entry it changed.
pub const MANIFEST_FILE: &str = "manifest.json";
/// The scope hub entries load under, which no skill pack may take.
pub const HUB_SCOPE: &str = "hub";
pub const HUB_SCOPE_PREFIX: &str = "hub:";

/// The hub-managed root under `state`, a persistent state root.
pub fn hub_managed_dir(state: &Path) -> PathBuf {
    state.join(HUB_MANAGED_DIR)
}

/// The hub-managed root of this process's state directory, without creating
/// anything. `None` when the state directory cannot be resolved.
pub fn default_hub_managed_dir() -> Option<PathBuf> {
    StateDir::resolve_without_create()
        .ok()
        .map(|state| hub_managed_dir(state.persistent_path()))
}

/// `name` as hub entries are addressed: `hub:<name>`.
pub fn hub_name(name: &str) -> String {
    format!("{HUB_SCOPE_PREFIX}{name}")
}

/// The bare name inside `hub:<name>`, `None` for any other name.
pub fn strip_hub_prefix(name: &str) -> Option<&str> {
    name.strip_prefix(HUB_SCOPE_PREFIX)
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const NAME: &str = "review";

    #[test_case(NAME, None ; "a_bare_name_is_the_nodes_own")]
    #[test_case("hub:review", Some(NAME) ; "a_hub_name_strips_to_its_file_name")]
    #[test_case("pstack:review", None ; "another_scope_is_not_the_hubs")]
    fn only_the_hub_prefix_strips(name: &str, expected: Option<&str>) {
        assert_eq!(strip_hub_prefix(name), expected);
    }

    #[test]
    fn a_hub_name_strips_back_to_the_bare_name() {
        assert_eq!(strip_hub_prefix(&hub_name(NAME)), Some(NAME));
    }
}
