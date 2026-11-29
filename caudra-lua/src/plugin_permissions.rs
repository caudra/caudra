use std::fmt;
use std::path::Path;

use caudra_config::migration::{self, ConfigFormat, Loaded};
use mlua::{Error as LuaError, Function, IntoLuaMulti, Lua, Result as LuaResult};
use tracing::warn;

pub(crate) const MANIFEST_FILE: &str = "plugin.toml";
const MANIFEST_VERSION: u32 = 1;
pub const MANIFEST_FORMAT: ConfigFormat = ConfigFormat {
    file: MANIFEST_FILE,
    latest: MANIFEST_VERSION,
    steps: &[],
    requires_version: false,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Permission {
    FsRead,
    FsWrite,
    Net,
    Run,
    Env,
}

impl Permission {
    pub(crate) const ALL: [Permission; 5] = [
        Permission::FsRead,
        Permission::FsWrite,
        Permission::Net,
        Permission::Run,
        Permission::Env,
    ];

    pub(crate) const fn manifest_key(self) -> &'static str {
        match self {
            Permission::FsRead => "fs_read",
            Permission::FsWrite => "fs_write",
            Permission::Net => "net",
            Permission::Run => "run",
            Permission::Env => "env",
        }
    }
}

impl fmt::Display for Permission {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.manifest_key())
    }
}

#[derive(Debug, Clone)]
pub struct PluginPermissions {
    allowed: [bool; 5],
}

impl PluginPermissions {
    pub fn trusted() -> Self {
        Self { allowed: [true; 5] }
    }

    pub fn denied() -> Self {
        Self {
            allowed: [false; 5],
        }
    }

    pub fn is_allowed(&self, perm: Permission) -> bool {
        self.allowed[perm as usize]
    }

    pub fn from_manifest(manifest: &toml::Value) -> Self {
        let perms = manifest.get("permissions");
        let mut allowed = [true; 5];
        for perm in Permission::ALL {
            allowed[perm as usize] = perms
                .and_then(|p| p.get(perm.manifest_key()))
                .and_then(toml::Value::as_bool)
                .unwrap_or(true);
        }
        Self { allowed }
    }

    pub fn set(&mut self, perm: Permission, value: bool) {
        self.allowed[perm as usize] = value;
    }

    pub fn guard<F, A, R>(&self, perm: Permission, lua: &Lua, f: F) -> LuaResult<Function>
    where
        F: Fn(&Lua, A) -> LuaResult<R> + Send + 'static,
        A: mlua::FromLuaMulti,
        R: IntoLuaMulti,
    {
        if self.is_allowed(perm) {
            lua.create_function(f)
        } else {
            lua.create_function(move |_, _: mlua::MultiValue| -> LuaResult<mlua::Value> {
                Err(denied_error(perm))
            })
        }
    }

    pub fn guard_async<F, Fut, A, R>(
        &self,
        perm: Permission,
        lua: &Lua,
        f: F,
    ) -> LuaResult<Function>
    where
        F: Fn(Lua, A) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = LuaResult<R>> + Send + 'static,
        A: mlua::FromLuaMulti,
        R: IntoLuaMulti,
    {
        if self.is_allowed(perm) {
            lua.create_async_function(f)
        } else {
            lua.create_function(move |_, _: mlua::MultiValue| -> LuaResult<mlua::Value> {
                Err(denied_error(perm))
            })
        }
    }
}

fn denied_error(perm: Permission) -> LuaError {
    let msg = format!(
        "permission denied: '{perm}' not granted for this plugin (grant it in {MANIFEST_FILE} next to the plugin file)"
    );
    warn!(permission = %perm, "{msg}");
    LuaError::runtime(msg)
}

pub(crate) fn load_plugin_permissions_with_trust(
    plugin_dir: Option<&Path>,
) -> (PluginPermissions, bool) {
    let Some(dir) = plugin_dir else {
        return (PluginPermissions::denied(), false);
    };
    let manifest_path = dir.join(MANIFEST_FILE);
    permissions_from(
        dir,
        &manifest_path,
        migration::read(&manifest_path, &MANIFEST_FORMAT),
    )
}

/// The grants of a `plugin.toml` read earlier as `manifest`, so a pinned run
/// never reads the file again.
pub(crate) fn pinned_plugin_permissions(
    dir: &Path,
    manifest: Option<&str>,
) -> (PluginPermissions, bool) {
    permissions_from(
        dir,
        &dir.join(MANIFEST_FILE),
        manifest
            .map(|text| migration::upgrade_text(text.to_owned(), &MANIFEST_FORMAT))
            .transpose(),
    )
}

fn permissions_from(
    dir: &Path,
    manifest_path: &Path,
    loaded: Result<Option<Loaded>, impl fmt::Display>,
) -> (PluginPermissions, bool) {
    match loaded {
        Ok(Some(loaded)) => match toml::from_str::<toml::Value>(&loaded.text) {
            Ok(val) => (PluginPermissions::from_manifest(&val), true),
            Err(e) => {
                warn!(
                    path = %manifest_path.display(),
                    error = %e,
                    "invalid {MANIFEST_FILE}, denying all permissions"
                );
                (PluginPermissions::denied(), false)
            }
        },
        Ok(None) => {
            warn!(
                dir = %dir.display(),
                "no {MANIFEST_FILE} next to plugin; all permissions denied. Create one \
                 (even an empty file) next to it to grant permissions"
            );
            (PluginPermissions::denied(), false)
        }
        Err(e) => {
            warn!(
                path = %manifest_path.display(),
                error = %e,
                "cannot load {MANIFEST_FILE}, denying all permissions"
            );
            (PluginPermissions::denied(), false)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use caudra_config::config_version::CONFIG_VERSION_KEY;

    #[test]
    fn trusted_allows_everything() {
        let p = PluginPermissions::trusted();
        for perm in Permission::ALL {
            assert!(p.is_allowed(perm), "{perm} should be allowed");
        }
    }

    #[test]
    fn denied_blocks_everything() {
        let p = PluginPermissions::denied();
        for perm in Permission::ALL {
            assert!(!p.is_allowed(perm), "{perm} should be denied");
        }
    }

    #[test]
    fn from_manifest_partial() {
        let val: toml::Value = toml::from_str(
            r#"
            [permissions]
            fs_read = false
            net = false
            "#,
        )
        .unwrap();
        let p = PluginPermissions::from_manifest(&val);
        assert!(!p.is_allowed(Permission::FsRead));
        assert!(p.is_allowed(Permission::FsWrite));
        assert!(!p.is_allowed(Permission::Net));
        assert!(p.is_allowed(Permission::Run));
        assert!(p.is_allowed(Permission::Env));
    }

    #[test]
    fn from_manifest_missing_section() {
        let val: toml::Value = toml::from_str("[package]\nname = \"test\"").unwrap();
        let p = PluginPermissions::from_manifest(&val);
        for perm in Permission::ALL {
            assert!(p.is_allowed(perm), "{perm} should default to allowed");
        }
    }

    fn load_manifest(content: &str) -> (PluginPermissions, bool) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(MANIFEST_FILE), content).unwrap();
        load_plugin_permissions_with_trust(Some(dir.path()))
    }

    #[test]
    fn newer_manifest_version_denies_everything() {
        let (permissions, trusted) = load_manifest(&format!(
            "{CONFIG_VERSION_KEY} = {}\n[permissions]\nnet = true\n",
            MANIFEST_VERSION + 1
        ));

        assert!(!trusted);
        for perm in Permission::ALL {
            assert!(!permissions.is_allowed(perm), "{perm} should be denied");
        }
    }

    #[test]
    fn current_manifest_version_keeps_its_grants() {
        let (permissions, trusted) = load_manifest(&format!(
            "{CONFIG_VERSION_KEY} = {MANIFEST_VERSION}\n[permissions]\nnet = false\n"
        ));

        assert!(trusted);
        for perm in Permission::ALL {
            assert_eq!(
                permissions.is_allowed(perm),
                perm != Permission::Net,
                "{perm}"
            );
        }
    }

    #[test]
    fn an_unversioned_manifest_keeps_its_grants() {
        let (permissions, trusted) = load_manifest("[permissions]\nnet = false\n");

        assert!(trusted);
        assert!(!permissions.is_allowed(Permission::Net));
        assert!(permissions.is_allowed(Permission::Run));
    }

    #[test]
    fn a_pinned_manifest_grants_what_it_says_without_reading_the_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(MANIFEST_FILE),
            "[permissions]\nnet = true\n",
        )
        .unwrap();

        let (permissions, trusted) =
            pinned_plugin_permissions(dir.path(), Some("[permissions]\nnet = false\n"));
        assert!(trusted);
        assert!(!permissions.is_allowed(Permission::Net));

        let (permissions, trusted) = pinned_plugin_permissions(dir.path(), None);
        assert!(!trusted);
        assert!(!permissions.is_allowed(Permission::Net));
    }

    #[test]
    fn the_manifest_format_chains_its_steps() {
        assert_eq!(MANIFEST_FORMAT.check(), Ok(()));
    }

    #[test]
    fn set_modifies_single_permission() {
        let mut p = PluginPermissions::trusted();
        p.set(Permission::Net, false);
        p.set(Permission::Run, false);
        assert!(p.is_allowed(Permission::FsRead));
        assert!(p.is_allowed(Permission::FsWrite));
        assert!(!p.is_allowed(Permission::Net));
        assert!(!p.is_allowed(Permission::Run));
        assert!(p.is_allowed(Permission::Env));
    }

    #[test]
    fn guard_allowed_calls_inner() {
        let lua = Lua::new();
        let perms = PluginPermissions::trusted();
        let func = perms
            .guard(Permission::FsRead, &lua, |_, ()| Ok(42))
            .unwrap();
        let result: i32 = func.call(()).unwrap();
        assert_eq!(result, 42);
    }

    #[test]
    fn guard_denied_returns_error() {
        let lua = Lua::new();
        let perms = PluginPermissions::denied();
        let func = perms
            .guard(Permission::FsRead, &lua, |_, ()| Ok(42))
            .unwrap();
        let err = func.call::<i32>(()).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("permission denied"));
        assert!(msg.contains("fs_read"));
    }
}
