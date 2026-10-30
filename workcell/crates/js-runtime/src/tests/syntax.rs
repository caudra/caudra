use test_case::test_case;

use super::image;
use crate::{Error, Limits, Location, SourceKind, SyntaxError};

/// Each source would loop forever or call an undefined function if it ran.
const MODULE: &str =
    "export const meta = { name: \"x\" };\nwhile (true) {}\nundefined_host_call();";
const BODY: &str = "while (true) {}\nreturn await host(\"x\");";

fn check(source: &str, kind: SourceKind) -> Result<(), Error> {
    image(Limits::default()).check_syntax(source, kind)
}

fn syntax_error(source: &str, kind: SourceKind) -> SyntaxError {
    match check(source, kind) {
        Err(Error::Syntax(error)) => error,
        other => panic!("expected a syntax error, got {other:?}"),
    }
}

#[test_case(MODULE, SourceKind::Module; "module")]
#[test_case(BODY, SourceKind::Body; "body")]
fn valid_sources_compile_without_running(source: &str, kind: SourceKind) {
    check(source, kind).expect("the source compiles");
}

#[test_case("return 1;", SourceKind::Body => true; "return_in_a_body")]
#[test_case("return 1;", SourceKind::Module => false; "return_in_a_module")]
#[test_case("export const x = 1;", SourceKind::Module => true; "export_in_a_module")]
#[test_case("export const x = 1;", SourceKind::Body => false; "export_in_a_body")]
#[test_case("await host(\"x\");", SourceKind::Module => true; "top_level_await_in_a_module")]
#[test_case("let a;\nlet a;", SourceKind::Body => false; "redeclaration")]
#[test_case("with ({}) {}", SourceKind::Body => false; "with_in_strict_code")]
#[test_case("const r = /(/;", SourceKind::Body => false; "invalid_regexp")]
fn sources_compile_by_kind(source: &str, kind: SourceKind) -> bool {
    match check(source, kind) {
        Ok(()) => true,
        Err(Error::Syntax(_)) => false,
        Err(other) => panic!("the check failed: {other}"),
    }
}

#[test_case("const a = 1;\nconst = 2;", SourceKind::Body => (2, 7); "body_line_excludes_the_wrapper")]
#[test_case("export const meta = {};\nlet x = ;", SourceKind::Module => (2, 9); "module")]
#[test_case("const s = \"\u{e9}\u{e9}\"; )", SourceKind::Body => (1, 17); "columns_count_code_points")]
#[test_case("if (x) {\n  call();", SourceKind::Body => (2, 10); "unclosed_brace_points_at_the_end")]
fn syntax_errors_are_located(source: &str, kind: SourceKind) -> (u32, u32) {
    let error = syntax_error(source, kind);
    assert!(error.message.starts_with("SyntaxError: "), "{error}");
    let Location { line, column } = error.location.expect("a location");
    (line, column)
}
