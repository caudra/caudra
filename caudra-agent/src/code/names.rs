//! The global names a snippet's host defines. They are reserved whether or not a run defines
//! them, so an MCP server's namespace never takes one and never shifts when a module appears.

use super::MODULE_DOCS;

/// The one global function the gateway defines beside the modules' namespaces.
pub const HELP: &str = "help";
pub const HISTORY_MODULE: &str = "history";
pub const BOARD_MODULE: &str = "board";
pub const MESSAGING_MODULE: &str = "messaging";
pub const MCP_MODULE: &str = "mcp";
pub const DECISIONS_MODULE: &str = "decisions";
pub const MODELS_MODULE: &str = "models";
pub const EMBEDDINGS_MODULE: &str = "embeddings";
pub const IMAGE_MODULE: &str = "image";
pub const RENDER_MODULE: &str = "render";
pub const SHEET_MODULE: &str = "sheet";
pub const DRAWING_MODULE: &str = "drawing";
pub const GRAPH_MODULE: &str = "graph";
pub const TYPST_MODULE: &str = "typst";
pub const PDF_MODULE: &str = "pdf";
pub const DOCS_MODULE: &str = "docs";
pub const HOST_MODULE: &str = "host";
pub const HOOK_MODULE: &str = "hooks";
pub const BROWSER_MODULE: &str = "browser";
pub const COMPUTER_MODULE: &str = "computer";
pub const APPS_MODULE: &str = "apps";
pub const INTEGRATIONS_MODULE: &str = "integrations";
pub const SEARCH_HELPER: &str = "search";
pub const SERVERS_HELPER: &str = "servers";
pub const RESOURCES_HELPER: &str = "resources";
pub const READ_RESOURCE_HELPER: &str = "read_resource";
pub const DECIDE_HELPER: &str = "decide";
pub const RERANK_HELPER: &str = "rerank";
pub const EMBED_HELPER: &str = "embed";
pub const RANK_HELPER: &str = "rank";
/// Globals earlier versions defined, with the call that replaced each. They stay reserved so the
/// hint is never shadowed by a server's namespace.
pub const RENAMED_GLOBALS: &[(&str, &str)] = &[
    (SEARCH_HELPER, "mcp.search"),
    (SERVERS_HELPER, "mcp.servers"),
    (RESOURCES_HELPER, "await mcp.resources"),
    (READ_RESOURCE_HELPER, "await mcp.read_resource"),
    (DECIDE_HELPER, "await decisions.decide"),
    (RERANK_HELPER, "await decisions.rerank"),
];
/// What the JavaScript runtime's prelude defines beside `help`.
pub const STORE: &str = "store";
pub const LOAD: &str = "load";
pub const CONSOLE: &str = "console";
pub const WITH_TIMEOUT: &str = "withTimeout";
/// Words JavaScript in strict mode or TypeScript's declarations cannot bind as a namespace.
const JS_RESERVED: &[&str] = &[
    "arguments",
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "debugger",
    "default",
    "delete",
    "do",
    "else",
    "enum",
    "eval",
    "export",
    "extends",
    "false",
    "finally",
    "for",
    "function",
    "if",
    "implements",
    "import",
    "in",
    "instanceof",
    "interface",
    "let",
    "new",
    "null",
    "package",
    "private",
    "protected",
    "public",
    "return",
    "static",
    "super",
    "switch",
    "this",
    "throw",
    "true",
    "try",
    "typeof",
    "var",
    "void",
    "while",
    "with",
    "yield",
    "any",
    "bigint",
    "boolean",
    "declare",
    "module",
    "namespace",
    "never",
    "number",
    "object",
    "string",
    "symbol",
    "type",
    "undefined",
    "unknown",
];
/// Globals of the JavaScript the runtime runs, which no namespace may shadow.
const JS_GLOBALS: &[&str] = &[
    STORE,
    LOAD,
    CONSOLE,
    WITH_TIMEOUT,
    "globalThis",
    "Infinity",
    "NaN",
    "AggregateError",
    "Array",
    "ArrayBuffer",
    "Atomics",
    "BigInt",
    "BigInt64Array",
    "BigUint64Array",
    "Boolean",
    "DataView",
    "Date",
    "Error",
    "EvalError",
    "FinalizationRegistry",
    "Float32Array",
    "Float64Array",
    "Function",
    "Int8Array",
    "Int16Array",
    "Int32Array",
    "Intl",
    "Iterator",
    "JSON",
    "Map",
    "Math",
    "Number",
    "Object",
    "Promise",
    "Proxy",
    "RangeError",
    "ReferenceError",
    "Reflect",
    "RegExp",
    "Set",
    "SharedArrayBuffer",
    "String",
    "Symbol",
    "SyntaxError",
    "TypeError",
    "URIError",
    "Uint8Array",
    "Uint8ClampedArray",
    "Uint16Array",
    "Uint32Array",
    "WeakMap",
    "WeakRef",
    "WeakSet",
    "decodeURI",
    "decodeURIComponent",
    "encodeURI",
    "encodeURIComponent",
    "escape",
    "isFinite",
    "isNaN",
    "parseFloat",
    "parseInt",
    "unescape",
];

/// What an old global throws: the call that replaced it.
pub fn renamed(name: &str) -> Option<String> {
    RENAMED_GLOBALS
        .iter()
        .find(|(old, _)| *old == name)
        .map(|(_, new)| format!("`{name}` is not defined. Call `{new}(...)` instead"))
}

/// Whether `name` is a module's namespace, a global the host defines or once defined, or a name
/// JavaScript already binds.
pub fn is_reserved(name: &str) -> bool {
    name == HELP
        || MODULE_DOCS.iter().any(|doc| doc.namespace == name)
        || name == caudra_pstack::NAME
        || RENAMED_GLOBALS.iter().any(|(old, _)| *old == name)
        || [JS_RESERVED, JS_GLOBALS]
            .iter()
            .any(|reserved| reserved.contains(&name))
}

#[cfg(test)]
mod tests {
    use super::{
        CONSOLE, DECIDE_HELPER, HISTORY_MODULE, JS_GLOBALS, JS_RESERVED, STORE, WITH_TIMEOUT,
        is_reserved, renamed,
    };
    use crate::code::{MODULE_DOCS, pstack};
    use test_case::test_case;

    #[test_case(HISTORY_MODULE)]
    #[test_case(DECIDE_HELPER)]
    #[test_case("delete")]
    #[test_case("Math")]
    #[test_case(CONSOLE)]
    #[test_case(STORE)]
    #[test_case(WITH_TIMEOUT)]
    fn reserved_names_cannot_be_shadowed_by_a_server(name: &str) {
        assert!(is_reserved(name));
    }

    #[test]
    fn no_module_namespace_shadows_javascript() {
        for doc in MODULE_DOCS.iter().copied().chain([&pstack::DOC]) {
            let clash = [JS_RESERVED, JS_GLOBALS]
                .iter()
                .any(|names| names.contains(&doc.namespace));
            assert!(!clash, "{}", doc.namespace);
        }
    }

    /// Only the calls whose arguments are easy to get wrong wait for their reference, and a
    /// module's page carries the whole reference of each, so reading the module reads them.
    #[test]
    fn only_calls_easy_to_get_wrong_are_read_first() {
        let read_first: Vec<String> = MODULE_DOCS
            .iter()
            .flat_map(|doc| doc.read_first().map(|member| doc.qualified(member)))
            .collect();
        assert_eq!(
            read_first,
            [
                "history.search",
                "history.read",
                "messaging.publish",
                "messaging.commission",
                "image.generate",
                "render.html",
                "render.svg",
                "render.chart",
                "render.table"
            ]
        );
        for doc in MODULE_DOCS {
            let help = doc.module_help();
            for member in doc.read_first() {
                assert!(help.contains(member.page), "{}", doc.qualified(member));
            }
        }
    }

    #[test]
    fn an_old_global_names_its_replacement() {
        assert_eq!(
            renamed(DECIDE_HELPER).as_deref(),
            Some("`decide` is not defined. Call `await decisions.decide(...)` instead")
        );
        assert_eq!(renamed(HISTORY_MODULE), None);
    }
}
