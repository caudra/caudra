use caudra_lua_macro::{lua_fn, lua_table};
use mlua::{Lua, Result as LuaResult};

use crate::plugin_permissions::PluginPermissions;
use crate::runtime::working_dir;

/// Return the working directory as an absolute path. Like `vim.uv.cwd`.
/// This is the session's directory: in a tool call, and in a command, keymap
/// or session event of one tab. Code that runs for no session, such as
/// `init.lua` and global UI events, sees the process's.
///
/// @return (string?) Working directory, or nil if it cannot be determined.
/// @example
/// local cwd = caudra.uv.cwd()
/// if cwd then print("working in: " .. cwd) end
#[lua_fn(guard = Env)]
fn cwd(lua: &Lua) -> LuaResult<Option<String>> {
    Ok(working_dir(lua)
        .ok()
        .and_then(|p| p.to_str().map(String::from)))
}

/// Return the current user's home directory. Like `vim.uv.os_homedir`.
///
/// @return (string?) Home directory path, or nil if it cannot be determined.
/// @example
/// local home = caudra.uv.os_homedir() -- e.g. "/home/user"
#[lua_fn(guard = Env)]
fn os_homedir(_lua: &Lua) -> LuaResult<Option<String>> {
    Ok(caudra_storage::paths::home().and_then(|p| p.to_str().map(String::from)))
}

/// Look up the environment variable {name}. Like `vim.uv.os_getenv`.
/// Returns nil when the variable is not set.
///
/// @param name string Name of the environment variable.
/// @return (string?) Variable value, or nil if not set.
/// @example
/// local editor = caudra.uv.os_getenv("EDITOR") or "vi"
#[lua_fn(guard = Env)]
fn os_getenv(_lua: &Lua, name: String) -> LuaResult<Option<String>> {
    Ok(std::env::var(&name).ok())
}

lua_table! {
    /// System and environment utilities, modelled after `vim.uv`.
    ///
    /// Provides access to the working directory, home directory, and environment
    /// variables. None of these functions throw.
    ///
    /// ```lua
    /// local home = caudra.uv.os_homedir()
    /// ```
    "caudra.uv" => pub(crate) fn create_uv_table(perms: &PluginPermissions), DOCS [
        cwd(perms), os_homedir(perms), os_getenv(perms),
    ]
}
