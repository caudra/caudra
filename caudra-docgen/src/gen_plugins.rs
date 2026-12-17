use caudra_lua::docs_render;

use crate::page_header;

const LUA_NOTICE: &str = "[Experimental Lua plugins](/docs/configuration/#experimental-features) are off by default.\n\n\
    1. Set `lua_plugins = true` under `[experimental]` in the global `caudra.toml`.\n\
    2. Restart Caudra.\n\n\
    `--no-plugins` disables Lua for one run.";

/// Removes the renderer's H1 and places the opt-in notice before its body.
pub fn with_lua_notice(page: &str) -> String {
    match page.split_once('\n') {
        Some((_, rest)) => format!("{LUA_NOTICE}\n{rest}"),
        None => format!("{LUA_NOTICE}\n"),
    }
}

pub fn generate() -> String {
    format!(
        "{}{}",
        page_header(
            "Writing caudra plugins",
            "Add your own tools and commands in Lua, or let the agent write them (experimental)."
        ),
        with_lua_notice(&docs_render::guide_page())
    )
}
