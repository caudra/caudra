use workcell_syntax_runtime::Grammar;

/// The grammars Lua plugins reach by [`Grammar::name`], besides [`DOCKERFILE_ALIAS`].
const LUA_GRAMMARS: [Grammar; 33] = [
    Grammar::Rust,
    Grammar::Python,
    Grammar::TypeScript,
    Grammar::JavaScript,
    Grammar::Gleam,
    Grammar::Go,
    Grammar::Html,
    Grammar::Java,
    Grammar::C,
    Grammar::Cpp,
    Grammar::CSharp,
    Grammar::Ruby,
    Grammar::Php,
    Grammar::Swift,
    Grammar::Kotlin,
    Grammar::Scala,
    Grammar::Bash,
    Grammar::Lua,
    Grammar::Elixir,
    Grammar::Markdown,
    Grammar::Starlark,
    Grammar::Zig,
    Grammar::Nix,
    Grammar::Dart,
    Grammar::Sql,
    Grammar::Toml,
    Grammar::Yaml,
    Grammar::Containerfile,
    Grammar::Css,
    Grammar::Hcl,
    Grammar::Json,
    Grammar::Make,
    Grammar::Typst,
];
const DOCKERFILE_ALIAS: &str = "dockerfile";

/// The grammar a Lua plugin calls `name`.
pub fn grammar_for_name(name: &str) -> Option<Grammar> {
    if name == DOCKERFILE_ALIAS {
        return Some(Grammar::Containerfile);
    }
    LUA_GRAMMARS
        .into_iter()
        .find(|grammar| grammar.name() == name)
}

#[cfg(test)]
mod tests {
    use test_case::test_case;
    use workcell_syntax_runtime::{Document, Grammar, ParseOptions, SyntaxRuntime};

    use super::grammar_for_name;

    #[test_case("rust", Some(Grammar::Rust); "rust")]
    #[test_case("c_sharp", Some(Grammar::CSharp); "c_sharp")]
    #[test_case("kotlin", Some(Grammar::Kotlin); "kotlin")]
    #[test_case("containerfile", Some(Grammar::Containerfile); "containerfile")]
    #[test_case("dockerfile", Some(Grammar::Containerfile); "dockerfile_alias")]
    #[test_case("typst", Some(Grammar::Typst); "typst")]
    #[test_case("tsx", None; "tsx_is_not_offered")]
    #[test_case("Rust", None; "names_are_case_sensitive")]
    fn names_resolve_to_grammars(name: &str, expected: Option<Grammar>) {
        assert_eq!(grammar_for_name(name), expected);
    }

    #[test]
    fn php_clone_arguments_and_partial_application_parse_without_recovery() {
        const SOURCE: &str =
            "<?php function copy($object) { return clone($object, ['name' => apply(?, 1)]); }";
        let runtime = SyntaxRuntime::shared().unwrap();
        let language = runtime.language(Grammar::Php).unwrap();
        let document = Document::parse(
            &runtime,
            &language,
            SOURCE.as_bytes(),
            &ParseOptions::default(),
        )
        .unwrap();
        let root = document.root_node();
        assert!(!root.has_error(), "{}", document.to_sexp(root).unwrap());
    }
}
