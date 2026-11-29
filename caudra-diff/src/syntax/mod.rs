//! Independent syntax matching based on Falleri et al., "Fine-grained and
//! Accurate Source Code Differencing" (ASE 2014), with Chawathe-style move
//! classes, patience/LIS alignment, and bounded sequence recovery. Only the
//! published algorithms informed this implementation, not GumTree's source.

use std::path::Path;
use std::time::Instant;

pub(crate) use budget::Budget;
use language::Grammar;
use scope::Parsed;
use tree::Tree;
use workcell_syntax_runtime::{SyntaxError, SyntaxRuntime};

use crate::{Diff, Engine, FallbackReason};

mod align;
mod budget;
mod classify;
mod inject;
pub(crate) mod language;
mod matching;
mod moves;
pub(crate) mod scope;
mod spans;
mod tree;

/// The syntax diff, or why it fell back, plus both parsed sides whenever
/// parsing itself succeeded, so line-engine hunks still get scopes. Only a
/// file with a grammar asks for `runtime`.
pub(crate) fn diff(
    path: Option<&Path>,
    before: &str,
    after: &str,
    budget: &mut Budget,
    runtime: impl FnOnce() -> Result<SyntaxRuntime, SyntaxError>,
) -> (Result<Diff, FallbackReason>, Option<Parsed>) {
    let started = Instant::now();
    let grammar = path.and_then(Grammar::from_path);
    let (result, parsed) = match grammar.map(|grammar| (grammar, runtime())) {
        Some((grammar, Ok(runtime))) => run(&runtime, grammar, before, after, budget),
        Some((_, Err(error))) => (Err(tree::fallback(&error, budget)), None),
        None => (Err(FallbackReason::NoGrammar), None),
    };
    if let Err(reason) = &result {
        tracing::debug!(lang = ?grammar, bytes = before.len() + after.len(), work = budget.cost.work,
            tree_nodes = budget.cost.tree_nodes, unmatched_nodes = budget.cost.unmatched_nodes,
            ?reason, elapsed = ?started.elapsed(), "syntax diff fell back to line diff");
    }
    (result, parsed)
}

fn run(
    runtime: &SyntaxRuntime,
    grammar: Grammar,
    before: &str,
    after: &str,
    budget: &mut Budget,
) -> (Result<Diff, FallbackReason>, Option<Parsed>) {
    let parsed = tree::parse(runtime, before, grammar, budget).and_then(|before_tree| {
        Ok(Parsed {
            runtime: runtime.clone(),
            grammar,
            before: before_tree,
            after: tree::parse(runtime, after, grammar, budget)?,
        })
    });
    match parsed {
        Ok(parsed) => (structural(&parsed, before, after, budget), Some(parsed)),
        Err(reason) => (Err(reason), None),
    }
}

fn structural(
    parsed: &Parsed,
    before: &str,
    after: &str,
    budget: &mut Budget,
) -> Result<Diff, FallbackReason> {
    let before = Tree::new(before, &parsed.before, parsed.grammar, budget)?;
    let after = Tree::new(after, &parsed.after, parsed.grammar, budget)?;
    let mapping = matching::match_trees(&before, &after, budget)?;
    let mut moves = moves::detect(&before, &after, &mapping, budget)?;
    let hunks = align::hunks(&before, &after, &mapping, &mut moves, budget)?;
    budget.deadline()?;
    Ok(Diff {
        hunks,
        moves: moves.pairs,
        engine: Engine::Syntax(parsed.grammar),
    })
}

#[cfg(test)]
mod tests {
    use std::ops::Range;

    use test_case::test_case;
    use workcell_source_languages::Language;
    use workcell_syntax_runtime::SyntaxRuntime;

    use super::{Budget, Grammar, Parsed};
    use crate::{ChangeKind, Diff, DiffLine, FallbackReason, SpanKind, emphasis_ranges, span_text};

    const PARSE: &str = "the syntax engine must handle the supported source";
    const CHANGED: &str = "only edited tokens receive change emphasis";
    const MOVED: &str = "only unique relocated blocks receive move links";
    const IN_PLACE: &str = "lines the line alignment pairs in place are not moved";
    const BUDGET: &str = "resource limits must return deterministic fallback reasons";
    const COORDINATES: &str =
        "span boundaries preserve UTF-8 bytes and expose character coordinates";
    const MIXED_MOVE: &str = "an inline move must not turn the whole line into a move band";
    const REFINEMENT: &str = "unchanged lines inside an edited literal must stay unchanged";
    const ATOM_LINES: usize = 240;
    const RUST: Grammar = Grammar::Language(Language::Rust);
    const RECOVERY: &str = "an inserted sibling must not steal an edited container's match";

    fn run(
        grammar: Grammar,
        before: &str,
        after: &str,
        budget: &mut Budget,
    ) -> (Result<Diff, FallbackReason>, Option<Parsed>) {
        let runtime = SyntaxRuntime::shared().expect("the syntax runtime starts");
        super::run(&runtime, grammar, before, after, budget)
    }

    fn syntax(grammar: Grammar, before: &str, after: &str) -> Diff {
        run(grammar, before, after, &mut Budget::deterministic())
            .0
            .expect(PARSE)
    }

    fn changed(diff: &Diff, added: bool) -> Vec<String> {
        diff.hunks
            .iter()
            .flat_map(|hunk| &hunk.lines)
            .filter_map(|line| match line {
                DiffLine::Added(spans) if added => Some(spans),
                DiffLine::Removed(spans) if !added => Some(spans),
                _ => None,
            })
            .flat_map(|spans| {
                spans
                    .iter()
                    .filter(|span| span.kind == SpanKind::Changed)
                    .map(|span| span.text.clone())
            })
            .collect()
    }

    #[test_case(Grammar::Language(Language::Rust), "fn f() { let name = value; }\n", "fn f() { let title = value; }\n", &["name"], &["title"]; "rename")]
    #[test_case(Grammar::Language(Language::Python), "sum(numbers)\n", "len(numbers)\n", &["sum"], &["len"]; "callee replacement")]
    #[test_case(Grammar::Language(Language::TypeScript), "const n = sum(numbers);\n", "const n = len(numbers);\n", &["sum"], &["len"]; "typescript callee")]
    #[test_case(Grammar::Language(Language::Tsx), "const a = <Box title=\"old\" />;\n", "const a = <Box title=\"new\" />;\n", &["old"], &["new"]; "tsx")]
    #[test_case(Grammar::Language(Language::JavaScript), "const a = <Box title=\"old\" />;\n", "const a = <Box title=\"new\" />;\n", &["old"], &["new"]; "jsx in javascript")]
    #[test_case(Grammar::Language(Language::Python), "\"\"\"A long documentation string with an old word.\"\"\"\n", "\"\"\"A long documentation string with an updated word.\"\"\"\n", &["old"], &["updated"]; "docstring word")]
    #[test_case(Grammar::Astro, "<a href=\"/docs\" title=\"old\">Docs</a>\n", "<a href=\"/docs\" title=\"new\">Docs</a>\n", &["old"], &["new"]; "astro attribute")]
    #[test_case(Grammar::Astro, "---\nconst title = \"old\";\n---\n<h1>{title}</h1>\n", "---\nconst title = \"new\";\n---\n<h1>{title}</h1>\n", &["old"], &["new"]; "astro frontmatter word")]
    #[test_case(Grammar::Astro, "<h1>{format(title)}</h1>\n", "<h1>{shout(title)}</h1>\n", &["format"], &["shout"]; "astro expression word")]
    #[test_case(Grammar::Astro, "---\nconst count = items.length;\n---\n", "---\nconst count = items.size;\n---\n", &["length"], &["size"]; "astro frontmatter member")]
    #[test_case(Grammar::Astro, "<p>{items.length}</p>\n", "<p>{items.size}</p>\n", &["length"], &["size"]; "astro expression member")]
    #[test_case(Grammar::Astro, "<a href={site.base}>Home</a>\n", "<a href={site.root}>Home</a>\n", &["base"], &["root"]; "astro attribute member")]
    #[test_case(Grammar::Language(Language::Html), "<script>\nconst count = items.length;\n</script>\n", "<script>\nconst count = items.size;\n</script>\n", &["length"], &["size"]; "html script member")]
    #[test_case(Grammar::Language(Language::Html), "<script type=\"text/x-template\">\n<p>{{ items.length }}</p>\n</script>\n", "<script type=\"text/x-template\">\n<p>{{ items.size }}</p>\n</script>\n", &["items.length"], &["items.size"]; "html template script stays words")]
    fn marks_only_edits(grammar: Grammar, before: &str, after: &str, old: &[&str], new: &[&str]) {
        let diff = syntax(grammar, before, after);
        assert_eq!(changed(&diff, false), old, "{CHANGED}: {diff:?}");
        assert_eq!(changed(&diff, true), new, "{CHANGED}: {diff:?}");
    }

    #[test_case(Grammar::Language(Language::Rust), "const DOC: &str = r#\"\n", "\"#;\n", 0; "raw_string_start")]
    #[test_case(Grammar::Language(Language::Rust), "const DOC: &str = r#\"\n", "\"#;\n", ATOM_LINES / 2; "raw_string_middle")]
    #[test_case(Grammar::Language(Language::Rust), "const DOC: &str = r#\"\n", "\"#;\n", ATOM_LINES - 1; "raw_string_end")]
    #[test_case(Grammar::Language(Language::Python), "\"\"\"\n", "\"\"\"\n", ATOM_LINES / 2; "docstring")]
    #[test_case(Grammar::Language(Language::TypeScript), "/*\n", "*/\n", ATOM_LINES / 2; "comment")]
    fn large_atoms_keep_unchanged_words(grammar: Grammar, open: &str, close: &str, edited: usize) {
        let body = (0..ATOM_LINES)
            .map(|line| format!("word{line} remains unchanged in this long source literal.\n"))
            .collect::<String>();
        let before = format!("{open}{body}{close}");
        let old = format!("word{edited}");
        let after = before.replacen(&old, "updated", 1);
        let diff = syntax(grammar, &before, &after);
        let changed_lines = diff
            .hunks
            .iter()
            .flat_map(|hunk| &hunk.lines)
            .filter(|line| !matches!(line, DiffLine::Unchanged(_)))
            .count();
        assert_eq!(changed_lines, 2, "{REFINEMENT}");
        assert_eq!(changed(&diff, false), [old], "{CHANGED}");
        assert_eq!(changed(&diff, true), ["updated"], "{CHANGED}");
    }

    #[test_case(Grammar::Language(Language::Python), "PROBE = \"\"\"first\nsecond\nthird\nlast\n\"\"\"\n", "SWEEP = \"sweep\"\nPROBE = \"\"\"first\nsecond\nnew\nthird\nlast\n\"\"\"\n"; "assignment_before_docstring")]
    #[test_case(Grammar::Language(Language::TypeScript), "const probe = `first\nsecond\nthird\nlast`;\n", "const sweep = `sweep`;\nconst probe = `first\nsecond\nnew\nthird\nlast`;\n"; "declaration_before_template")]
    fn recovers_the_similar_sibling(grammar: Grammar, before: &str, after: &str) {
        let diff = syntax(grammar, before, after);
        let changed_lines = diff
            .hunks
            .iter()
            .flat_map(|hunk| &hunk.lines)
            .filter(|line| !matches!(line, DiffLine::Unchanged(_)))
            .count();
        assert_eq!(changed_lines, 2, "{RECOVERY}");
        assert!(changed(&diff, false).is_empty(), "{RECOVERY}");
    }

    #[test_case(RUST, "fn a() {\n    first();\n}\nfn b() {\n    second();\n}\n", "fn b() {\n    second();\n}\nfn a() {\n    first();\n}\n", &[(1..4, 4..7)]; "reorder")]
    #[test_case(RUST, "fn a() {\n    work();\n}\nfn b() {\n}\n", "fn a() {\n}\nfn b() {\n    work();\n}\n", &[(2..3, 4..5)]; "move into block")]
    #[test_case(RUST, "fn a() { work(); }\n", "fn a() { work(); }\nfn b() { work(); }\n", &[]; "copy")]
    #[test_case(RUST, "fn a() { work(); }\nfn b() { other(); }\n", "fn b() { other(); }\nfn a() { work(); }\nfn a() { work(); }\n", &[]; "ambiguous duplicate")]
    #[test_case(Grammar::Astro, "---\nfunction a() {\n  first();\n}\nfunction b() {\n  second();\n}\n---\n<p>{a()}</p>\n", "---\nfunction b() {\n  second();\n}\nfunction a() {\n  first();\n}\n---\n<p>{a()}</p>\n", &[(2..5, 5..8)]; "astro frontmatter reorder")]
    fn move_links(
        grammar: Grammar,
        before: &str,
        after: &str,
        expected: &[(Range<usize>, Range<usize>)],
    ) {
        let diff = syntax(grammar, before, after);
        let actual: Vec<_> = diff
            .moves
            .iter()
            .map(|pair| (pair.before_lines.clone(), pair.after_lines.clone()))
            .collect();
        assert_eq!(actual, expected, "{MOVED}: {diff:?}");
    }

    #[test_case(Grammar::Language(Language::C), "#if defined(A)\nstatic int first(int value)\n{\n    return value + 1;\n}\n#endif\n\n#if defined(B)\n    #pragma push\n", "#if defined(A)\nstatic int first(int value)\n{\n    return value + 1;\n}\n#endif\n\n#if defined(B)\n    #pragma push\n#endif\n"; "closed_conditional")]
    fn reparented_lines_in_place_are_not_moves(grammar: Grammar, before: &str, after: &str) {
        let diff = syntax(grammar, before, after);
        assert!(diff.moves.is_empty(), "{IN_PLACE}: {diff:?}");
    }

    #[test_case("fn f() { first(a,b,c,d,e,f); second(g,h,i,j,k,l); }\n", "fn f() { second(g,h,i,j,k,l); first(a,b,c,d,e,f); }\n"; "inline reorder")]
    fn moves_inside_a_changed_line(before: &str, after: &str) {
        let diff = syntax(Grammar::Language(Language::Rust), before, after);
        assert_eq!(diff.moves.len(), 1, "{MIXED_MOVE}: {diff:?}");
        for line in &diff.hunks[0].lines {
            if let DiffLine::Added(spans) | DiffLine::Removed(spans) = line {
                assert!(
                    spans
                        .iter()
                        .any(|span| matches!(span.kind, SpanKind::Moved(_))),
                    "{MIXED_MOVE}: {diff:?}"
                );
                assert!(!crate::is_moved_line(spans), "{MIXED_MOVE}");
            }
        }
    }

    #[test_case("fn f() {}  \n", "fn f() {}\n", "  "; "trailing spaces")]
    #[test_case("  \n", " \n", "  "; "whitespace only")]
    fn trailing_trivia_is_not_a_code_edit(before: &str, after: &str, expected: &str) {
        let diff = syntax(Grammar::Language(Language::Rust), before, after);
        let DiffLine::Reindented { before, .. } = &diff.hunks[0].lines[0] else {
            panic!("{CHANGED}: {diff:?}");
        };
        assert_eq!(
            before
                .iter()
                .filter(|span| span.kind == SpanKind::Whitespace)
                .map(|span| span.text.as_str())
                .collect::<String>(),
            expected,
            "{CHANGED}"
        );
    }

    #[test_case("fn f(){ x(); }\n", "fn f() { x(); }\n", ChangeKind::Whitespace; "spaces")]
    #[test_case("fn f(){ x(); }\n", "fn f() {\n    x();\n}\n", ChangeKind::Formatting; "line breaks")]
    fn equal_tokens_skip_matching(before: &str, after: &str, kind: ChangeKind) {
        let mut budget = Budget::deterministic();
        budget.match_nodes = 0;
        let diff = run(
            Grammar::Language(Language::Rust),
            before,
            after,
            &mut budget,
        )
        .0
        .expect(PARSE);
        assert!(diff.moves.is_empty(), "{MOVED}");
        assert_eq!(diff.hunks[0].kind, kind, "{CHANGED}");
        assert!(
            changed(&diff, false).is_empty() && changed(&diff, true).is_empty(),
            "{CHANGED}"
        );
    }

    #[test_case("fn {{{{{", 300_000, 60_000, FallbackReason::ErrorRatio; "error heavy")]
    #[test_case("fn f() { let x = 1; }", 3, 60_000, FallbackReason::TreeNodes; "tree nodes")]
    #[test_case("fn f() { let x = 1; }", 300_000, 0, FallbackReason::MatchNodes; "matching nodes")]
    fn falls_back_without_a_clock(
        before: &str,
        tree_nodes: usize,
        match_nodes: usize,
        expected: FallbackReason,
    ) {
        for _ in 0..2 {
            let mut budget = Budget::deterministic();
            budget.tree_nodes = tree_nodes;
            budget.match_nodes = match_nodes;
            assert_eq!(
                run(
                    Grammar::Language(Language::Rust),
                    before,
                    "fn g() {}",
                    &mut budget
                )
                .0
                .err(),
                Some(expected),
                "{BUDGET}"
            );
        }
    }

    #[test_case("fn f() { let café = 1; }\r\n", "fn f() { let café = 2; }\r\n", 20..21; "crlf")]
    #[test_case("fn f() { let café = 1; }", "fn f() { let café = 2; }", 20..21; "no final newline")]
    fn byte_labels_become_character_ranges(before: &str, after: &str, expected: Range<usize>) {
        let diff = syntax(Grammar::Language(Language::Rust), before, after);
        let spans = diff
            .hunks
            .iter()
            .flat_map(|hunk| &hunk.lines)
            .find_map(|line| match line {
                DiffLine::Added(spans) => Some(spans),
                _ => None,
            })
            .expect(PARSE);
        assert_eq!(emphasis_ranges(spans), vec![expected], "{COORDINATES}");
        assert_eq!(
            span_text(spans),
            after.lines().next().unwrap(),
            "{COORDINATES}"
        );
    }
}
