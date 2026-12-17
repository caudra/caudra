use caudra_lua::docs_render;

use crate::gen_plugins::with_lua_notice;
use crate::page_header;

pub fn generate() -> String {
    format!(
        "{}{}",
        page_header(
            "Lua API",
            "Caudra's experimental Lua plugin API mirrors Neovim's API."
        ),
        with_lua_notice(&docs_render::site_page())
    )
}
