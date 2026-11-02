//! The golden suite: every fixture under `tests/golden` is diffed and scored
//! by the bytes whose label differs from the fixture's, against the ratchet in
//! `tests/golden/scores.tsv`. `CAUDRA_DIFF_BLESS=1` rewrites the ratchet.

#[path = "support/golden.rs"]
mod golden;

use std::collections::BTreeMap;
use std::env;
use std::fmt::Write;
use std::fs;
use std::path::Path;

use caudra_diff::{
    ChangeKind, Diff, DiffHunk, DiffLine, DiffSpan, Engine, FallbackReason, SpanKind, diff_untimed,
};
use test_case::test_case;

use golden::{
    AFTER_SEPARATOR, BEFORE_SEPARATOR, Case, GOLDEN_DIR, GoldenError, Invalid, Label, Labelled,
    Side, diff_labels, lines, load_cases, parse, render,
};

const SCORES_FILE: &str = "scores.tsv";
const SCORES_HEADER: &str = "case\tscore";
const BLESS_ENV: &str = "CAUDRA_DIFF_BLESS";
const SHOWN_LINES: usize = 5;
const UNRECORDED: &str = "no recorded score; run with CAUDRA_DIFF_BLESS=1 to record it";
const STALE: &str = "recorded score has no golden file; run with CAUDRA_DIFF_BLESS=1 to drop it";
const REGRESSED: &str = "scores worse than recorded";
const ROUND_TRIP: &str = "rendering parsed labels must parse back to the same labels";
const LABELS_WRONG: &str = "the labeller must follow the scoring rule";

fn scores_path() -> String {
    format!("{GOLDEN_DIR}/{SCORES_FILE}")
}

fn cases() -> Vec<Case> {
    load_cases(Path::new(GOLDEN_DIR)).unwrap_or_else(|error| panic!("{error}"))
}

fn engine_diff(case: &Case) -> Diff {
    diff_untimed(
        Some(&case.path),
        case.side(Side::Before),
        case.side(Side::After),
    )
}

fn read_scores() -> BTreeMap<String, usize> {
    let text = fs::read_to_string(scores_path()).unwrap_or_default();
    text.lines()
        .skip(1)
        .filter_map(|line| {
            let (name, score) = line.split_once('\t')?;
            Some((name.to_owned(), score.parse().ok()?))
        })
        .collect()
}

fn write_scores(scores: &BTreeMap<String, usize>) {
    let mut text = format!("{SCORES_HEADER}\n");
    for (name, score) in scores {
        let _ = writeln!(text, "{name}\t{score}");
    }
    fs::write(scores_path(), text).unwrap_or_else(|error| panic!("{}: {error}", scores_path()));
}

/// The first lines whose labels differ, each as the expected and the actual
/// marked-up text.
fn mismatch_view(case: &Case, actual: &[Vec<Label>; 2]) -> String {
    let mut view = String::new();
    let mut shown = 0;
    for side in Side::BOTH {
        let Labelled { text, labels } = &case.golden.sides[side.index()];
        let actual = &actual[side.index()];
        for (number, line) in lines(text).iter().enumerate() {
            let bytes = line.content.start..line.end;
            if labels[bytes.clone()] == actual[bytes.clone()] || shown == SHOWN_LINES {
                continue;
            }
            shown += 1;
            let line_text = &text[bytes.clone()];
            let _ = write!(
                view,
                "\n  {side} line {}\n    expected {:?}\n    actual   {:?}",
                number + 1,
                render(line_text, &labels[bytes.clone()], side),
                render(line_text, &actual[bytes], side),
            );
        }
    }
    view
}

#[test]
fn goldens_hold_their_scores() {
    let cases = cases();
    let scored: Vec<(&Case, [Vec<Label>; 2], usize)> = cases
        .iter()
        .map(|case| {
            let (actual, score) = case.score(&engine_diff(case));
            (case, actual, score)
        })
        .collect();
    if env::var_os(BLESS_ENV).is_some() {
        write_scores(
            &scored
                .iter()
                .map(|(case, _, score)| (case.name.clone(), *score))
                .collect(),
        );
        return;
    }

    let mut recorded = read_scores();
    let mut failures = Vec::new();
    for (case, actual, score) in &scored {
        match recorded.remove(&case.name) {
            None => failures.push(format!("{}: {UNRECORDED}", case.name)),
            Some(previous) if *score > previous => failures.push(format!(
                "{}: {REGRESSED}: {score} mismatched bytes, recorded {previous}{}",
                case.name,
                mismatch_view(case, actual)
            )),
            Some(previous) if *score < previous => {
                eprintln!(
                    "{}: improved from {previous} to {score}; bless to ratchet it",
                    case.name
                );
            }
            Some(_) => {}
        }
    }
    failures.extend(recorded.keys().map(|name| format!("{name}: {STALE}")));
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

#[test]
fn every_golden_round_trips_through_render() {
    for case in cases() {
        let mut file = BEFORE_SEPARATOR.to_owned();
        for side in Side::BOTH {
            if side == Side::After {
                file.push_str(AFTER_SEPARATOR);
            }
            let Labelled { text, labels } = &case.golden.sides[side.index()];
            file.push_str(&render(text, labels, side));
        }
        let reparsed = parse(&file).unwrap_or_else(|error| panic!("{}: {error}", case.name));
        assert_eq!(reparsed, case.golden, "{}: {ROUND_TRIP}", case.name);
    }
}

fn side_labels(markup: &str, side: Side) -> Result<Labelled, GoldenError> {
    let file = match side {
        Side::Before => format!("{BEFORE_SEPARATOR}{markup}{AFTER_SEPARATOR}"),
        Side::After => format!("{BEFORE_SEPARATOR}{AFTER_SEPARATOR}{markup}"),
    };
    parse(&file).map(|golden| golden.sides[side.index()].clone())
}

const U: Label = Label::Unchanged;
const C: Label = Label::Changed;
const W: Label = Label::Whitespace;
const M: Label = Label::Moved;

#[test_case("a[-b-]c\n", Side::Before, &[U, C, U, U] ; "changed on before")]
#[test_case("{+ab+}\n", Side::After, &[C, C, U] ; "inserted on after")]
#[test_case("<~a[-b-][_ _]c~>\n", Side::Before, &[M, C, W, M, U] ; "change and whitespace inside a move")]
#[test_case("<~a{+b+}~>[_\t_]", Side::After, &[M, C, W] ; "whitespace after a move")]
fn markers_label_their_bytes(markup: &str, side: Side, expected: &[Label]) {
    let labelled = side_labels(markup, side).expect("valid markup");
    assert_eq!(labelled.labels, expected);
}

#[test_case("x\n", 0, Invalid::MissingBefore ; "no before separator")]
#[test_case("=== before\na\n", 11, Invalid::MissingAfter ; "no after separator")]
fn a_file_missing_a_separator_is_rejected(file: &str, offset: usize, invalid: Invalid) {
    assert_eq!(parse(file), Err(GoldenError { offset, invalid }));
}

#[test_case("a[-b", Side::Before, 12, Invalid::Unclosed("[-") ; "unclosed marker")]
#[test_case("a-]b", Side::Before, 12, Invalid::StrayClose("-]") ; "stray close")]
#[test_case("{+b+}", Side::Before, 11, Invalid::WrongSide("{+", Side::Before) ; "insertion on before")]
#[test_case("[-b-]", Side::After, 21, Invalid::WrongSide("[-", Side::After) ; "deletion on after")]
#[test_case("{+a<~b~>+}", Side::After, 24, Invalid::Nested("<~") ; "move inside a change")]
#[test_case("<~a<~b~>~>", Side::After, 24, Invalid::Nested("<~") ; "move inside a move")]
#[test_case("<~[-a[_ _]-]~>", Side::Before, 16, Invalid::Nested("[_") ; "three deep")]
#[test_case("a{++}", Side::After, 22, Invalid::Empty("{+") ; "empty marker")]
#[test_case("[{+-+}x", Side::After, 21, Invalid::DelimiterInSource("[-") ; "delimiter left by stripping")]
#[test_case("=== after\n", Side::After, 21, Invalid::ExtraSeparator ; "second after separator")]
#[test_case("a{+b\n+}", Side::After, 25, Invalid::NewlineLabel ; "newline on a partly changed line")]
#[test_case("<~a[_\n_]~>", Side::After, 26, Invalid::NewlineLabel ; "newline unlike the last byte")]
fn invalid_goldens_name_the_offset(markup: &str, side: Side, offset: usize, invalid: Invalid) {
    let markup = match side {
        Side::Before => format!("{markup}\n"),
        Side::After => markup.to_owned(),
    };
    assert_eq!(
        side_labels(&markup, side),
        Err(GoldenError { offset, invalid })
    );
}

fn spans(parts: &[(&str, SpanKind)]) -> Vec<DiffSpan> {
    parts
        .iter()
        .map(|(text, kind)| DiffSpan {
            text: (*text).to_owned(),
            kind: *kind,
        })
        .collect()
}

fn one_hunk(lines: Vec<DiffLine>) -> Diff {
    Diff {
        hunks: vec![DiffHunk {
            before_start: 1,
            after_start: 1,
            kind: ChangeKind::Edited,
            lines,
            scope: None,
        }],
        moves: Vec::new(),
        engine: Engine::Line(FallbackReason::NoGrammar),
    }
}

#[test_case(
    DiffLine::Added(spans(&[("ab", SpanKind::Changed)])), "", "ab\r\n", &[C, C, C, C] ;
    "a fully changed line labels its crlf"
)]
#[test_case(
    DiffLine::Added(spans(&[("a", SpanKind::Plain), ("b", SpanKind::Changed)])), "", "ab\n", &[U, C, U] ;
    "a partly changed line leaves its newline"
)]
#[test_case(
    DiffLine::Added(spans(&[(" ", SpanKind::Whitespace), ("b", SpanKind::Changed)])), "", " b\n", &[W, C, C] ;
    "the newline takes the last byte's label"
)]
#[test_case(DiffLine::Added(Vec::new()), "", "\n", &[C] ; "an empty added line without spans is changed")]
#[test_case(
    DiffLine::Added(spans(&[("", SpanKind::Plain)])), "", "\n", &[U] ;
    "an empty added line takes its span's kind"
)]
#[test_case(
    DiffLine::Reindented {
        before: spans(&[("b", SpanKind::Plain)]),
        after: spans(&[(" ", SpanKind::Whitespace), ("b", SpanKind::Plain)]),
    },
    "b\n", " b\n", &[W, U, U] ;
    "a reindented line leaves its newline"
)]
fn the_labeller_follows_the_scoring_rule(
    line: DiffLine,
    before: &str,
    after: &str,
    expected: &[Label],
) {
    let [_, labels] = diff_labels(&one_hunk(vec![line]), before, after);
    assert_eq!(labels, expected, "{LABELS_WRONG}");
}
