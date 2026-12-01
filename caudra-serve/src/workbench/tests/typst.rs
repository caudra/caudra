use std::fs;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use http::{Method, StatusCode};
use serde_json::Value;
use test_case::test_case;

use super::super::typst::{NOT_DOWNLOADED, NOT_TYPST};
use super::{FILE, Fixture};

const DOCUMENT: &str = "report.typ";
const NESTED_DOCUMENT: &str = "chapters/intro.typ";
const COMPILES: &str = "= Report\n\nThe preview shows this.\n";
const FAILS_ON_LINE_3: &str = "= Report\n\n#nowhere-defined\n";
const NEEDS_A_PACKAGE: &str = "#import \"@preview/caudra-never-published:0.1.0\": *\n";
const MISSING_PACKAGE: &str = "@preview/caudra-never-published:0.1.0";
const PDF_MAGIC: &[u8] = b"%PDF";
const UNKNOWN_VARIABLE: &str = "unknown variable";

fn preview(fixture: &Fixture, path: &str) -> Value {
    let reply = fixture.get(&format!("typst?path={path}"));
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    serde_json::from_str(&reply.body).unwrap()
}

#[test_case(DOCUMENT ; "at_the_root")]
#[test_case(NESTED_DOCUMENT ; "in_a_folder")]
fn a_document_compiles_to_a_pdf_that_stays_out_of_the_worktree(path: &str) {
    let fixture = Fixture::new();
    let source = fixture.root.path().join(path);
    fs::create_dir_all(source.parent().unwrap()).unwrap();
    fs::write(&source, COMPILES).unwrap();

    let reply = preview(&fixture, path);

    let pdf = STANDARD.decode(reply["pdf"].as_str().unwrap()).unwrap();
    assert!(pdf.starts_with(PDF_MAGIC));
    assert_eq!(reply["pages"], 1);
    assert_eq!(reply["diagnostics"], Value::Array(Vec::new()));
    assert!(!source.with_extension("pdf").exists());
}

#[test]
fn a_document_with_an_error_answers_where_it_is_without_a_pdf() {
    let fixture = Fixture::new();
    fs::write(fixture.root.path().join(DOCUMENT), FAILS_ON_LINE_3).unwrap();

    let reply = preview(&fixture, DOCUMENT);

    assert_eq!(reply["pdf"], Value::Null);
    let diagnostic = &reply["diagnostics"][0];
    assert_eq!(diagnostic["severity"], "error");
    assert_eq!(diagnostic["file"], DOCUMENT);
    assert_eq!(
        (diagnostic["line"].as_u64(), diagnostic["column"].as_u64()),
        (Some(3), Some(2))
    );
    assert_eq!(diagnostic["end_line"], 3);
    assert!(
        diagnostic["message"]
            .as_str()
            .unwrap()
            .contains(UNKNOWN_VARIABLE),
        "{diagnostic}"
    );
}

#[test]
fn a_package_missing_from_the_cache_is_named_and_never_downloaded() {
    let fixture = Fixture::new();
    fs::write(fixture.root.path().join(DOCUMENT), NEEDS_A_PACKAGE).unwrap();

    let reply = preview(&fixture, DOCUMENT);

    assert_eq!(reply["pdf"], Value::Null);
    let hints: Vec<&str> = reply["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|diagnostic| diagnostic["hints"].as_array().unwrap())
        .filter_map(Value::as_str)
        .collect();
    assert!(
        hints
            .iter()
            .any(|hint| hint.starts_with(NOT_DOWNLOADED) && hint.contains(MISSING_PACKAGE)),
        "{hints:?}"
    );
}

#[test_case("../outside.typ", StatusCode::FORBIDDEN, "" ; "outside_the_worktree")]
#[test_case("missing.typ", StatusCode::NOT_FOUND, "" ; "missing")]
#[test_case("", StatusCode::BAD_REQUEST, "" ; "no_path")]
#[test_case(FILE, StatusCode::BAD_REQUEST, NOT_TYPST ; "not_typst")]
fn a_preview_the_worktree_cannot_give_is_refused(path: &str, status: StatusCode, message: &str) {
    let fixture = Fixture::new();

    let reply = fixture.get(&format!("typst?path={path}"));

    assert_eq!(reply.status, status, "{}", reply.body);
    assert!(reply.body.contains(message), "{}", reply.body);
}

#[test]
fn a_preview_requires_a_credential() {
    let fixture = Fixture::new();
    fs::write(fixture.root.path().join(DOCUMENT), COMPILES).unwrap();

    let reply = fixture.server.send(
        Method::GET,
        &fixture.url(&format!("typst?path={DOCUMENT}")),
        |request| request,
    );

    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
}
