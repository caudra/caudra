//! A project's `.caudra/init.lua` runs only as the exact files the user
//! trusted. Everything that run can execute or that grants it permissions is
//! read once, before trust is checked: the script, its `plugin.toml`, and
//! every module under `lua/` that `require` could load. The digest covers all
//! of them, and the VM runs this snapshot, never the files on disk, so a
//! module edited after the check cannot load later through `require`.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use caudra_config::config_file::project_init_lua_path;
use caudra_storage::StateDir;
use caudra_storage::init_lua_trust;

use crate::plugin_permissions::MANIFEST_FILE;

const INIT_KEY: &str = "init.lua";
const LUA_DIR: &str = "lua";
const LUA_EXTENSION: &str = "lua";
const MODULE_KEY_PREFIX: &str = "lua/";
/// Bounds what an untrusted checkout can make Caudra read before asking.
const MAX_SNAPSHOT_BYTES: u64 = 16 * 1024 * 1024;
/// Also ends a symlink cycle under `lua/`.
const MAX_MODULE_DEPTH: usize = 32;
const SNAPSHOT_TOO_LARGE: &str = "project Lua under .caudra/ is larger than Caudra reads";
const MODULES_TOO_DEEP: &str = "project Lua modules under .caudra/lua/ nest too deep";

/// Module sources by their path under `lua/`, joined by `/`.
pub(crate) type PinnedModules = BTreeMap<String, String>;

/// What the VM reads for a pinned run instead of the project files.
#[derive(Clone)]
pub(crate) struct PinnedSources {
    pub(crate) manifest: Option<String>,
    pub(crate) modules: Arc<PinnedModules>,
}

/// A project `init.lua` that did not run because its exact files are not
/// trusted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UntrustedInit {
    /// The project directory the trust belongs to.
    pub project: PathBuf,
    pub path: PathBuf,
    pub digest: String,
}

/// The project Lua as read at one moment, with its digest.
pub struct ProjectInit {
    project: PathBuf,
    pub(crate) path: PathBuf,
    pub(crate) source_path: PathBuf,
    pub(crate) source: String,
    pub(crate) pinned: PinnedSources,
    digest: String,
}

impl ProjectInit {
    /// `None` when `cwd` has no `.caudra/init.lua`.
    pub fn read(cwd: &Path) -> io::Result<Option<Self>> {
        let path = project_init_lua_path(cwd);
        if !path.is_file() {
            return Ok(None);
        }
        let dir = path.parent().unwrap_or(cwd);
        let mut budget = MAX_SNAPSHOT_BYTES;
        let source_path = fs::canonicalize(&path)?;
        let source = read_bounded(&source_path, &mut budget)?;
        let manifest = match read_bounded(&dir.join(MANIFEST_FILE), &mut budget) {
            Ok(manifest) => Some(manifest),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        let mut modules = PinnedModules::new();
        let lua_dir = dir.join(LUA_DIR);
        if lua_dir.is_dir() {
            collect_modules(&lua_dir, &lua_dir, 0, &mut budget, &mut modules)?;
        }
        let module_keys: Vec<String> = modules
            .keys()
            .map(|key| format!("{MODULE_KEY_PREFIX}{key}"))
            .collect();
        let digest = init_lua_trust::digest(
            [(INIT_KEY, source.as_bytes())]
                .into_iter()
                .chain(
                    manifest
                        .as_deref()
                        .map(|text| (MANIFEST_FILE, text.as_bytes())),
                )
                .chain(
                    module_keys
                        .iter()
                        .zip(modules.values())
                        .map(|(key, text)| (key.as_str(), text.as_bytes())),
                ),
        );
        Ok(Some(Self {
            project: fs::canonicalize(cwd)?,
            path,
            source_path,
            source,
            pinned: PinnedSources {
                manifest,
                modules: Arc::new(modules),
            },
            digest,
        }))
    }

    pub fn digest(&self) -> &str {
        &self.digest
    }

    /// `None` when these exact files are trusted for the project. A trust
    /// store that cannot be read trusts nothing.
    pub fn untrusted(&self, state_dir: &StateDir) -> Option<UntrustedInit> {
        let trusted = init_lua_trust::is_trusted(state_dir, &self.project, &self.digest)
            .unwrap_or_else(|error| {
                tracing::warn!(
                    %error,
                    project = %self.project.display(),
                    "could not read project init.lua trust"
                );
                false
            });
        (!trusted).then(|| UntrustedInit {
            project: self.project.clone(),
            path: self.path.clone(),
            digest: self.digest.clone(),
        })
    }
}

fn read_bounded(path: &Path, budget: &mut u64) -> io::Result<String> {
    let size = fs::metadata(path)?.len();
    *budget = budget
        .checked_sub(size)
        .ok_or_else(|| io::Error::new(io::ErrorKind::FileTooLarge, SNAPSHOT_TOO_LARGE))?;
    fs::read_to_string(path)
}

/// Every `.lua` file `require` could reach, following symlinks as `require`
/// does. A name that is not UTF-8 or a dangling link is something `require`
/// can never load, so it is left out.
fn collect_modules(
    root: &Path,
    directory: &Path,
    depth: usize,
    budget: &mut u64,
    modules: &mut PinnedModules,
) -> io::Result<()> {
    if depth > MAX_MODULE_DEPTH {
        return Err(io::Error::new(io::ErrorKind::InvalidData, MODULES_TOO_DEEP));
    }
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        let metadata = match fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if metadata.is_dir() {
            collect_modules(root, &path, depth + 1, budget, modules)?;
        } else if metadata.is_file()
            && path
                .extension()
                .is_some_and(|extension| extension == LUA_EXTENSION)
            && let Some(key) = path.strip_prefix(root).ok().and_then(module_key)
        {
            modules.insert(key, read_bounded(&path, budget)?);
        }
    }
    Ok(())
}

/// The key a module path under `lua/` is pinned under.
pub(crate) fn module_key(relative: &Path) -> Option<String> {
    let parts = relative
        .components()
        .map(|component| match component {
            Component::Normal(part) => part.to_str(),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    (!parts.is_empty()).then(|| parts.join("/"))
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const INIT: &str = "require('tools')";
    const MODULE: &str = "return {}";
    const MANIFEST: &str = "[permissions]\nnet = true\n";
    const EDITS_UNTRUST: &str = "editing any project Lua that could run must change the digest";

    fn project(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (path, text) in files {
            let path = dir.path().join(".caudra").join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        dir
    }

    fn digest_of(files: &[(&str, &str)]) -> String {
        let dir = project(files);
        ProjectInit::read(dir.path())
            .unwrap()
            .unwrap()
            .digest()
            .to_owned()
    }

    #[test]
    fn no_init_lua_reads_nothing() {
        let dir = project(&[("lua/tools.lua", MODULE)]);

        assert!(ProjectInit::read(dir.path()).unwrap().is_none());
    }

    #[test_case(&[("init.lua", "require('tools') ")]; "init_lua")]
    #[test_case(&[("lua/tools.lua", "return { }")]; "a_module")]
    #[test_case(&[("lua/acme/deep.lua", MODULE)]; "a_new_nested_module")]
    #[test_case(&[("plugin.toml", "[permissions]\nnet = false\n")]; "plugin_toml")]
    fn any_project_lua_edit_changes_the_digest(edit: &[(&str, &str)]) {
        let base = [
            ("init.lua", INIT),
            ("lua/tools.lua", MODULE),
            ("plugin.toml", MANIFEST),
        ];
        let mut edited = base.to_vec();
        for (path, text) in edit {
            match edited.iter_mut().find(|(existing, _)| existing == path) {
                Some(entry) => entry.1 = text,
                None => edited.push((path, text)),
            }
        }

        assert_ne!(digest_of(&base), digest_of(&edited), "{EDITS_UNTRUST}");
    }

    #[test_case("lua/notes.txt"; "a_file_require_cannot_load")]
    #[test_case("caudra.toml"; "a_file_outside_lua")]
    fn files_require_cannot_reach_leave_the_digest_alone(path: &str) {
        let base = [("init.lua", INIT)];

        assert_eq!(digest_of(&base), digest_of(&[base[0], (path, MODULE)]));
    }

    #[test]
    fn modules_are_pinned_by_their_path_under_lua() {
        let dir = project(&[("init.lua", INIT), ("lua/acme/tools.lua", MODULE)]);

        let init = ProjectInit::read(dir.path()).unwrap().unwrap();

        assert_eq!(
            init.pinned
                .modules
                .get("acme/tools.lua")
                .map(String::as_str),
            Some(MODULE)
        );
    }

    #[test]
    fn an_oversized_snapshot_is_refused() {
        let oversized = "-".repeat(MAX_SNAPSHOT_BYTES as usize + 1);
        let dir = project(&[("init.lua", INIT), ("lua/big.lua", &oversized)]);

        let error = ProjectInit::read(dir.path()).err().unwrap();

        assert_eq!(error.to_string(), SNAPSHOT_TOO_LARGE);
    }
}
