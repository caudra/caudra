//! Tells a snippet the type checker refused apart when it is Python, which the `code` tool ran
//! before it took JavaScript, so the model reads one line on what changed rather than a page of
//! type errors.
//!
//! Only a refused snippet is looked at, so valid JavaScript is never mistaken for Python. A
//! snippet counts as Python when one line is Python's own syntax, or the checker could not find a
//! name only Python defines.

use workcell_js_runtime::{Category, Diagnostic};

pub(super) const GUIDANCE: &str = "The `code` tool runs JavaScript or TypeScript, not Python: call modules with `await`, run calls together with `Promise.all`, print with `console.log`, and `return` the result.";

const LINE_STARTS: &[&str] = &[
    "def ",
    "async def ",
    "elif ",
    "except:",
    "except ",
    "try:",
    "else:",
    "finally:",
    "from ",
    "import ",
];
/// Statements Python ends with a colon where JavaScript opens a brace.
const BLOCK_KEYWORDS: &[&str] = &["if ", "for ", "while ", "with ", "class "];
const PYTHON_MODULE: &str = "asyncio.";
const PYTHON_NAMES: &[&str] = &[
    "None",
    "True",
    "False",
    "print",
    "asyncio",
    "len",
    "range",
    "isinstance",
];
const UNKNOWN_NAME: &str = "Cannot find name '";
const STRING_QUOTES: &[char] = &['"', '\''];
const FORMAT_PREFIX: char = 'f';
/// What may stand before an f-string's `f`: an opening bracket, an operator, or a separator.
const FORMAT_LEADS: &[char] = &['(', '[', '{', '=', ',', ':', '+'];
const BLOCK_END: char = ':';
const BRACE: char = '{';
const IMPORT_FROM: &str = " import ";

/// Whether the checker refused `code` and it reads as Python.
pub(super) fn refused(code: &str, diagnostics: &[Diagnostic]) -> bool {
    let errors: Vec<&Diagnostic> = diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.category == Category::Error)
        .collect();
    !errors.is_empty()
        && (code.lines().any(python_line)
            || errors.iter().any(|error| names_python(&error.message)))
}

fn python_line(line: &str) -> bool {
    let line = line.trim();
    let statement = LINE_STARTS
        .iter()
        .any(|start| line.starts_with(start) && python_statement(start, line));
    let block = line.ends_with(BLOCK_END)
        && !line.contains(BRACE)
        && BLOCK_KEYWORDS
            .iter()
            .any(|keyword| line.starts_with(keyword));
    statement || block || line.contains(PYTHON_MODULE) || has_format_string(line)
}

/// `import x` and `from x import y` are Python; JavaScript names its module in quotes.
fn python_statement(start: &str, line: &str) -> bool {
    match start {
        "from " => line.contains(IMPORT_FROM) && !line.contains(STRING_QUOTES),
        "import " => !line.contains(STRING_QUOTES) && !line.contains(BRACE),
        _ => true,
    }
}

/// `f"…"` or `f'…'` that starts a token.
fn has_format_string(line: &str) -> bool {
    let chars: Vec<char> = line.chars().collect();
    chars.windows(2).enumerate().any(|(index, pair)| {
        pair[0] == FORMAT_PREFIX
            && STRING_QUOTES.contains(&pair[1])
            && index
                .checked_sub(1)
                .and_then(|before| chars.get(before))
                .is_none_or(|before| before.is_whitespace() || FORMAT_LEADS.contains(before))
    })
}

fn names_python(message: &str) -> bool {
    message
        .strip_prefix(UNKNOWN_NAME)
        .and_then(|rest| rest.split_once('\''))
        .is_some_and(|(name, _)| PYTHON_NAMES.contains(&name))
}

#[cfg(test)]
mod tests {
    use test_case::test_case;
    use workcell_js_runtime::{Category, Diagnostic};

    use super::refused;

    const UNKNOWN_PRINT: &str = "Cannot find name 'print'.";
    const UNKNOWN_HELPER: &str = "Cannot find name 'fetchAll'.";
    const NOT_ASSIGNABLE: &str = "Type 'string' is not assignable to type 'number'.";

    fn error(message: &str) -> Diagnostic {
        Diagnostic {
            code: 2304,
            category: Category::Error,
            message: message.to_owned(),
            location: None,
        }
    }

    #[test_case("def total(xs):\n    return sum(xs)", NOT_ASSIGNABLE ; "a_function_definition")]
    #[test_case("import json\nreturn 1", NOT_ASSIGNABLE ; "a_bare_import")]
    #[test_case("from collections import Counter", NOT_ASSIGNABLE ; "a_from_import")]
    #[test_case("results = await asyncio.gather(a(), b())", NOT_ASSIGNABLE ; "asyncio_gather")]
    #[test_case("for item in items:\n    total += item", NOT_ASSIGNABLE ; "a_colon_block")]
    #[test_case("x = f\"{name} done\"", NOT_ASSIGNABLE ; "an_f_string")]
    #[test_case("x = 1", UNKNOWN_PRINT ; "an_unknown_python_name")]
    fn python_is_refused(code: &str, message: &str) {
        assert!(refused(code, &[error(message)]));
    }

    #[test_case("import { a } from 'b';", NOT_ASSIGNABLE ; "an_es_import")]
    #[test_case("for (const item of items) {\n  total += item;\n}", NOT_ASSIGNABLE ; "a_for_of_loop")]
    #[test_case("const label = `${name}: done`;\nconst off = 'f';", NOT_ASSIGNABLE ; "a_template_and_a_quote")]
    #[test_case("switch (x) {\n  case 1:\n    break;\n}", NOT_ASSIGNABLE ; "a_case_label")]
    #[test_case("const all = await fetchAll();", UNKNOWN_HELPER ; "an_unknown_javascript_name")]
    fn javascript_is_left_to_its_type_errors(code: &str, message: &str) {
        assert!(!refused(code, &[error(message)]));
    }

    #[test]
    fn a_snippet_that_checks_is_never_refused() {
        assert!(!refused("def ", &[]));
    }
}
