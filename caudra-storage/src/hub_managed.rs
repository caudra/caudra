//! The library entries a hub assigned to this node, kept as files under the
//! persistent state root. Each file carries the entry's bare name; loaders
//! give the entries a scope of their own and name them `hub:<name>`, so a
//! node's own `review` and the hub's `hub:review` never compete.

use std::fs::{DirBuilder, File};
use std::io;
#[cfg(unix)]
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use crate::{StateDir, StorageError, exclusive_state_lock};

pub const HUB_MANAGED_DIR: &str = "hub-managed";
pub const SKILLS_DIR: &str = "skills";
pub const SYSTEM_PROMPTS_DIR: &str = "system-prompts";
pub const COMMANDS_DIR: &str = "commands";
/// What the hub assigned, which a sync writes after every entry it changed.
pub const MANIFEST_FILE: &str = "manifest.json";
/// The scope hub entries load under, which no skill pack may take.
pub const HUB_SCOPE: &str = "hub";
pub const HUB_SCOPE_PREFIX: &str = "hub:";
/// Held by every process while it changes the hub-managed root or which hub
/// manages the node, beside the root so emptying the root keeps it.
const HUB_MANAGED_LOCK_FILE: &str = "hub-managed.lock";
/// Held by every process while it changes the user's own library entries.
const LIBRARY_WRITES_LOCK_FILE: &str = "library-writes.lock";
const LOCK_FILE_MODE: u32 = 0o600;
#[cfg(unix)]
const DIRECTORY_MODE: u32 = 0o700;

/// The hub-managed root under `state`, a persistent state root.
pub fn hub_managed_dir(state: &Path) -> PathBuf {
    state.join(HUB_MANAGED_DIR)
}

/// Creates the hub-managed root `root`, and each parent it lacks, as
/// directories only their owner may enter.
pub fn create_hub_managed_dir(root: &Path) -> io::Result<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(DIRECTORY_MODE);
    builder.create(root)
}

/// Waits for, then holds until dropped, the lock every process takes to
/// change the hub-managed root `root` or which hub manages the node.
pub fn lock_hub_managed(root: &Path) -> Result<File, StorageError> {
    exclusive_state_lock(&root.with_file_name(HUB_MANAGED_LOCK_FILE), LOCK_FILE_MODE)
}

/// Waits for, then holds until dropped, the lock every process sharing the
/// hub-managed root `root` takes to change the user's own library entries.
pub fn lock_library_writes(root: &Path) -> Result<File, StorageError> {
    exclusive_state_lock(
        &root.with_file_name(LIBRARY_WRITES_LOCK_FILE),
        LOCK_FILE_MODE,
    )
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
    #[cfg(unix)]
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    #[cfg(unix)]
    use tempfile::TempDir;
    use test_case::test_case;

    #[cfg(unix)]
    use super::{DIRECTORY_MODE, HUB_MANAGED_DIR, create_hub_managed_dir};
    use super::{hub_name, strip_hub_prefix};

    const NAME: &str = "review";
    #[cfg(unix)]
    const STATE: &str = "state";
    #[cfg(unix)]
    const MODE_BITS: u32 = 0o777;

    /// Whatever the umask lets every new directory have, the root and the
    /// state directory it makes are its owner's alone.
    #[cfg(unix)]
    #[test]
    fn the_root_is_its_owners_alone() {
        let dir = TempDir::new().unwrap();
        let state = dir.path().join(STATE);
        let root = state.join(HUB_MANAGED_DIR);

        create_hub_managed_dir(&root).unwrap();

        for made in [&state, &root] {
            let mode = fs::metadata(made).unwrap().permissions().mode() & MODE_BITS;
            assert_eq!(mode, DIRECTORY_MODE);
        }
    }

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
