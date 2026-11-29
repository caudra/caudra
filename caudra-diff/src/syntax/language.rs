use std::ffi::OsStr;
use std::path::Path;

use workcell_source_languages::Language;
use workcell_syntax_runtime::Grammar as GuestGrammar;

const ASTRO_EXTENSION: &str = "astro";
const DELIMITERS: &[&str] = &["(", ")", "[", "]", "{", "}", ",", ";", ":", "."];
const MARKUP_DELIMITERS: &[&str] = &["<", ">", "</", "/>", "=", ",", ";", ":"];
const ASTRO_DELIMITERS: &[&str] = &["<", ">", "</", "/>", "=", ",", ";", ":", "{", "}", "---"];

const RUST: Support = syntax(
    &[
        "string_literal",
        "raw_string_literal",
        "char_literal",
        "line_comment",
        "block_comment",
    ],
    DELIMITERS,
);
const SCRIPT: Support = syntax(
    &["string", "comment", "regex", "jsx_text", "string_fragment"],
    DELIMITERS,
);
const PYTHON: Support = syntax(&["string", "comment"], DELIMITERS);
const GLEAM: Support = syntax(
    &["string", "comment", "statement_comment", "module_comment"],
    DELIMITERS,
);
const GO: Support = syntax(
    &[
        "interpreted_string_literal",
        "raw_string_literal",
        "rune_literal",
        "comment",
    ],
    DELIMITERS,
);
const HTML: Support = syntax(
    &[
        "text",
        "raw_text",
        "quoted_attribute_value",
        "attribute_value",
        "comment",
    ],
    MARKUP_DELIMITERS,
);
const JAVA: Support = syntax(
    &[
        "string_literal",
        "character_literal",
        "line_comment",
        "block_comment",
    ],
    DELIMITERS,
);
const C: Support = syntax(
    &[
        "string_literal",
        "char_literal",
        "system_lib_string",
        "preproc_arg",
        "comment",
    ],
    DELIMITERS,
);
/// 180 corpus pairs: 7141 -> 7307 non-moved changed lines, 2.78% of pairs worse than the line engine.
const OBJC: Support = Support::LineOnly;
const CPP: Support = syntax(
    &[
        "string_literal",
        "raw_string_literal",
        "char_literal",
        "system_lib_string",
        "preproc_arg",
        "comment",
    ],
    DELIMITERS,
);
const CSHARP: Support = syntax(
    &[
        "string_literal",
        "verbatim_string_literal",
        "raw_string_literal",
        "interpolated_string_expression",
        "character_literal",
        "comment",
    ],
    DELIMITERS,
);
const RUBY: Support = syntax(
    &[
        "string",
        "heredoc_body",
        "regex",
        "string_array",
        "symbol_array",
        "character",
        "comment",
    ],
    DELIMITERS,
);
/// 200 corpus pairs: 7052 -> 7061 non-moved changed lines, 3.5% of pairs worse than the line engine.
const PHP: Support = Support::LineOnly;
const SWIFT: Support = syntax(
    &[
        "line_string_literal",
        "multi_line_string_literal",
        "raw_string_literal",
        "comment",
        "multiline_comment",
    ],
    DELIMITERS,
);
const KOTLIN: Support = syntax(
    &[
        "string_literal",
        "multiline_string_literal",
        "character_literal",
        "line_comment",
        "block_comment",
    ],
    DELIMITERS,
);
const SCALA: Support = syntax(
    &[
        "string",
        "interpolated_string",
        "character_literal",
        "comment",
        "block_comment",
    ],
    DELIMITERS,
);
const BASH: Support = syntax(
    &[
        "string",
        "raw_string",
        "ansi_c_string",
        "heredoc_body",
        "comment",
    ],
    DELIMITERS,
);
const LUA: Support = syntax(&["string", "comment"], DELIMITERS);
/// 200 corpus pairs: 3210 -> 3187 non-moved changed lines, but 2.5% of pairs worse than the line engine.
const ELIXIR: Support = Support::LineOnly;
const MARKDOWN: Support = syntax(
    &[
        "inline",
        "code_fence_content",
        "indented_code_block",
        "html_block",
        "minus_metadata",
        "plus_metadata",
    ],
    DELIMITERS,
);
/// 200 corpus pairs: 4424 -> 4373 non-moved changed lines, but 3.0% of pairs worse than the line engine.
const ZIG: Support = Support::LineOnly;
const NIX: Support = syntax(
    &["string_expression", "indented_string_expression", "comment"],
    DELIMITERS,
);
const DART: Support = syntax(
    &["string_literal", "comment", "documentation_comment"],
    DELIMITERS,
);
const TOML: Support = syntax(&["string", "comment"], DELIMITERS);
/// 2458 corpus pairs: 100314 -> 101493 non-moved changed lines, 2.03% of pairs worse than the line engine.
const YAML: Support = Support::LineOnly;
/// 52 corpus pairs: 94% fall back on parse errors, so the parse is wasted.
const SQL: Support = Support::LineOnly;
/// 38 corpus pairs: 2397 -> 2354 non-moved changed lines, but 2.6% of pairs worse than the line engine.
const CSS: Support = Support::LineOnly;
/// 1181 corpus pairs: 30340 -> 32771 non-moved changed lines, 3.98% of pairs worse than the line engine.
const JSON: Support = Support::LineOnly;
const HCL: Support = syntax(
    &[
        "string_lit",
        "quoted_template",
        "heredoc_template",
        "comment",
    ],
    DELIMITERS,
);
const CONTAINERFILE: Support = syntax(
    &[
        "shell_command",
        "double_quoted_string",
        "single_quoted_string",
        "json_string",
        "comment",
    ],
    DELIMITERS,
);
const MAKE: Support = syntax(
    &["shell_text", "shell_command", "text", "string", "comment"],
    DELIMITERS,
);
const CMAKE: Support = syntax(
    &[
        "quoted_argument",
        "bracket_argument",
        "line_comment",
        "bracket_comment",
    ],
    DELIMITERS,
);
const PROTOBUF: Support = syntax(&["string", "comment"], DELIMITERS);
const XML: Support = syntax(
    &["CharData", "AttValue", "CDSect", "Comment"],
    MARKUP_DELIMITERS,
);
/// 200 corpus pairs: 10183 -> 10134 non-moved changed lines, but 3.5% of pairs worse than the line engine.
const TLAPLUS: Support = Support::LineOnly;
/// 200 corpus pairs: 3310 -> 3304 non-moved changed lines, 0.5% of pairs worse than the line engine.
const TYPST: Support = syntax(
    &[
        "text",
        "string",
        "raw_text",
        "line_comment",
        "block_comment",
    ],
    DELIMITERS,
);
/// 200 corpus pairs: 2032 -> 1935 non-moved changed lines, 0% of pairs worse than the line engine.
const ASTRO: Support = syntax(
    &[
        "text",
        "raw_text",
        "frontmatter_js_block",
        "permissible_text",
        "attribute_js_expr",
        "attribute_value",
        "quoted_attribute_value",
        "attribute_backtick_string",
        "comment",
    ],
    ASTRO_DELIMITERS,
);

const RULES: &[(Language, Support)] = &[
    (Language::Rust, RUST),
    (Language::Python, PYTHON),
    (Language::TypeScript, SCRIPT),
    (Language::Tsx, SCRIPT),
    (Language::JavaScript, SCRIPT),
    (Language::Gleam, GLEAM),
    (Language::Go, GO),
    (Language::Html, HTML),
    (Language::Java, JAVA),
    (Language::C, C),
    (Language::Cpp, CPP),
    (Language::CSharp, CSHARP),
    (Language::Ruby, RUBY),
    (Language::Php, PHP),
    (Language::Swift, SWIFT),
    (Language::Kotlin, KOTLIN),
    (Language::Scala, SCALA),
    (Language::Bash, BASH),
    (Language::Lua, LUA),
    (Language::Elixir, ELIXIR),
    (Language::Markdown, MARKDOWN),
    (Language::BazelBuild, PYTHON),
    (Language::BazelModule, PYTHON),
    (Language::BazelBzl, PYTHON),
    (Language::Zig, ZIG),
    (Language::Nix, NIX),
    (Language::Dart, DART),
    (Language::Toml, TOML),
    (Language::Yaml, YAML),
    (Language::Sql, SQL),
    (Language::Css, CSS),
    (Language::Json, JSON),
    (Language::Hcl, HCL),
    (Language::Containerfile, CONTAINERFILE),
    (Language::Make, MAKE),
    (Language::Cuda, CPP),
    (Language::ObjC, OBJC),
    (Language::CMake, CMAKE),
    (Language::Protobuf, PROTOBUF),
    (Language::Xml, XML),
    (Language::TlaPlus, TLAPLUS),
    (Language::Typst, TYPST),
];

/// How the syntax engine treats one language: the node kinds it collapses
/// into word tokens and the kinds it treats as punctuation, or a measured
/// decision to leave the language on the line engine.
enum Support {
    Syntax(Rules),
    LineOnly,
}

struct Rules {
    atoms: &'static [&'static str],
    punctuation: &'static [&'static str],
}

const fn syntax(atoms: &'static [&'static str], punctuation: &'static [&'static str]) -> Support {
    Support::Syntax(Rules { atoms, punctuation })
}

/// The grammar a file is diffed with. Astro is its own because the language
/// registry, which also feeds the source-code tools, has none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Grammar {
    Astro,
    Language(Language),
}

impl Grammar {
    pub(super) fn from_path(path: &Path) -> Option<Self> {
        let extension = path.extension().and_then(OsStr::to_str);
        if extension == Some(ASTRO_EXTENSION) {
            return Some(Self::Astro);
        }
        let grammar = Self::Language(Language::from_path(path)?);
        grammar.rules().is_some().then_some(grammar)
    }

    /// The registry language whose tags query fits this grammar's trees.
    pub(super) fn language(self) -> Option<Language> {
        match self {
            Self::Astro => None,
            Self::Language(language) => Some(language),
        }
    }

    /// The syntax guest's grammar that parses this one's files.
    pub(super) const fn guest(self) -> GuestGrammar {
        match self {
            Self::Astro => GuestGrammar::Astro,
            Self::Language(language) => language.grammar(),
        }
    }

    /// Whether a line's margin can change what the file means, so a reindent
    /// in it is never only formatting. Python and Starlark nest blocks by
    /// indentation, Scala 3 can too, YAML nests mappings by it, Markdown nests
    /// lists and opens code blocks by it, Typst nests lists by it, a Makefile
    /// recipe must start with a tab, and TLA+ groups a junction list by its
    /// column. Margins inside a
    /// string or heredoc belong to that literal's token, so a change to one is
    /// already content in every language.
    pub(crate) fn margin_matters(self) -> bool {
        let Self::Language(language) = self else {
            return false;
        };
        match language {
            Language::Python
            | Language::BazelBuild
            | Language::BazelModule
            | Language::BazelBzl
            | Language::Scala
            | Language::Yaml
            | Language::Markdown
            | Language::Make
            | Language::TlaPlus
            | Language::Typst => true,
            Language::Rust
            | Language::TypeScript
            | Language::Tsx
            | Language::JavaScript
            | Language::Gleam
            | Language::Go
            | Language::Html
            | Language::Java
            | Language::C
            | Language::Cpp
            | Language::CSharp
            | Language::Ruby
            | Language::Php
            | Language::Swift
            | Language::Kotlin
            | Language::Bash
            | Language::Lua
            | Language::Elixir
            | Language::Zig
            | Language::Nix
            | Language::Dart
            | Language::Toml
            | Language::Sql
            | Language::Css
            | Language::Json
            | Language::Hcl
            | Language::Containerfile
            | Language::Cuda
            | Language::ObjC
            | Language::CMake
            | Language::Protobuf
            | Language::Xml => false,
        }
    }

    pub(super) fn atom(self, kind: &str) -> bool {
        self.rules()
            .is_some_and(|rules| rules.atoms.contains(&kind))
    }

    pub(super) fn punctuation(self, kind: &str) -> bool {
        self.rules()
            .is_some_and(|rules| rules.punctuation.contains(&kind))
    }

    fn rules(self) -> Option<&'static Rules> {
        let language = match self {
            Self::Astro => return rules(&ASTRO),
            Self::Language(language) => language,
        };
        RULES
            .iter()
            .find(|(row, _)| *row == language)
            .and_then(|(_, support)| rules(support))
    }
}

fn rules(support: &'static Support) -> Option<&'static Rules> {
    match support {
        Support::Syntax(rules) => Some(rules),
        Support::LineOnly => None,
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use test_case::test_case;
    use workcell_source_languages::{ALL, Language};
    use workcell_syntax_runtime::SyntaxRuntime;

    use super::{ASTRO, Grammar, RULES, Support};

    const LANGUAGE: &str = "only supported grammars enter the syntax engine";
    const ROW: &str = "every language has exactly one row";
    const KIND: &str = "every atom kind names a node the grammar produces";

    #[test_case("a.rs", Some(Grammar::Language(Language::Rust)); "rust")]
    #[test_case("a.ts", Some(Grammar::Language(Language::TypeScript)); "typescript")]
    #[test_case("a.tsx", Some(Grammar::Language(Language::Tsx)); "tsx")]
    #[test_case("a.jsx", Some(Grammar::Language(Language::JavaScript)); "jsx")]
    #[test_case("a.TSX", None; "registry is case sensitive")]
    #[test_case("a.js", Some(Grammar::Language(Language::JavaScript)); "javascript")]
    #[test_case("a.py", Some(Grammar::Language(Language::Python)); "python")]
    #[test_case("a.go", Some(Grammar::Language(Language::Go)); "go")]
    #[test_case("a.typ", Some(Grammar::Language(Language::Typst)); "typst")]
    #[test_case("Makefile", Some(Grammar::Language(Language::Make)); "exact filename")]
    #[test_case("src/pages/index.astro", Some(Grammar::Astro); "astro")]
    #[test_case("a.ASTRO", None; "astro is case sensitive")]
    #[test_case("a.json", None; "line only")]
    #[test_case("a.txt", None; "unknown extension")]
    fn path_selects_grammar(path: &str, expected: Option<Grammar>) {
        assert_eq!(Grammar::from_path(Path::new(path)), expected, "{LANGUAGE}");
    }

    #[test]
    fn covers_every_language() {
        for language in ALL {
            let rows = RULES.iter().filter(|(row, _)| row == language).count();
            assert_eq!(rows, 1, "{ROW}: {language:?}");
        }
    }

    #[test]
    fn atom_kinds_exist() {
        let runtime = SyntaxRuntime::shared().expect("the syntax runtime starts");
        let mut missing = Vec::new();
        let grammars = RULES
            .iter()
            .map(|(language, support)| (Grammar::Language(*language), support))
            .chain([(Grammar::Astro, &ASTRO)]);
        for (grammar, support) in grammars {
            let Support::Syntax(rules) = support else {
                continue;
            };
            let parser = runtime
                .language(grammar.guest())
                .expect("the guest knows every grammar");
            for kind in rules.atoms {
                let named = parser.id_for_node_kind(kind, true);
                let anonymous = parser.id_for_node_kind(kind, false);
                if named == 0 && anonymous == 0 {
                    missing.push(format!("{grammar:?} {kind}"));
                }
            }
        }
        assert!(missing.is_empty(), "{KIND}: {missing:?}");
    }
}
