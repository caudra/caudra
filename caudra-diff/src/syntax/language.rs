use std::path::Path;

use tree_sitter::Language as ParserLanguage;
use workcell_source_languages::Language;

const RUST_ATOMS: &[&str] = &[
    "string_literal",
    "raw_string_literal",
    "char_literal",
    "line_comment",
    "block_comment",
];
const SCRIPT_ATOMS: &[&str] = &["string", "comment", "regex", "jsx_text", "string_fragment"];
const PYTHON_ATOMS: &[&str] = &["string", "comment"];
const DELIMITERS: &[&str] = &["(", ")", "[", "]", "{", "}", ",", ";", ":", "."];
const RULES: &[(Grammar, &[&str], &[&str])] = &[
    (Grammar::Rust, RUST_ATOMS, DELIMITERS),
    (Grammar::TypeScript, SCRIPT_ATOMS, DELIMITERS),
    (Grammar::Tsx, SCRIPT_ATOMS, DELIMITERS),
    (Grammar::JavaScript, SCRIPT_ATOMS, DELIMITERS),
    (Grammar::Python, PYTHON_ATOMS, DELIMITERS),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Grammar {
    Rust,
    TypeScript,
    Tsx,
    JavaScript,
    Python,
}

impl Grammar {
    pub(super) fn from_path(path: &Path) -> Option<Self> {
        let language = Language::from_path(path)?;
        if matches!(path.extension()?.to_str()?, "tsx" | "jsx") {
            return Some(Self::Tsx);
        }
        match language {
            Language::Rust => Some(Self::Rust),
            Language::TypeScript => Some(Self::TypeScript),
            Language::JavaScript => Some(Self::JavaScript),
            Language::Python => Some(Self::Python),
            _ => None,
        }
    }

    pub(super) fn parser(self) -> ParserLanguage {
        match self {
            Self::Rust => Language::Rust.grammar(),
            Self::TypeScript => Language::TypeScript.grammar(),
            Self::JavaScript => tree_sitter_typescript::LANGUAGE_TSX.into(),
            Self::Python => Language::Python.grammar(),
            Self::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
        }
    }

    pub(super) fn atom(self, kind: &str) -> bool {
        RULES
            .iter()
            .any(|(grammar, atoms, _)| *grammar == self && atoms.contains(&kind))
    }

    pub(super) fn punctuation(self, kind: &str) -> bool {
        RULES
            .iter()
            .any(|(grammar, _, punctuation)| *grammar == self && punctuation.contains(&kind))
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use test_case::test_case;

    use super::Grammar;

    const LANGUAGE: &str = "only supported grammars enter the syntax engine";

    #[test_case("a.rs", Some(Grammar::Rust); "rust")]
    #[test_case("a.ts", Some(Grammar::TypeScript); "typescript")]
    #[test_case("a.tsx", Some(Grammar::Tsx); "tsx")]
    #[test_case("a.jsx", Some(Grammar::Tsx); "jsx")]
    #[test_case("a.TSX", None; "registry is case sensitive")]
    #[test_case("a.js", Some(Grammar::JavaScript); "javascript")]
    #[test_case("a.py", Some(Grammar::Python); "python")]
    #[test_case("a.go", None; "later grammar")]
    fn path_selects_grammar(path: &str, expected: Option<Grammar>) {
        assert_eq!(Grammar::from_path(Path::new(path)), expected, "{LANGUAGE}");
    }
}
