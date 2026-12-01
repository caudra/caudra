use std::fs;

use http::header::CONTENT_TYPE;
use http::{Method, StatusCode};
use serde_json::{Value, json};
use test_case::test_case;

use super::super::typst::{NOT_DOWNLOADED, NOT_TYPST, TYPST_HEAD_HEADER};
use super::{FILE, Fixture};

const DOCUMENT: &str = "report.typ";
const NESTED_DOCUMENT: &str = "chapters/intro.typ";
const CHAPTER: &str = "chapter.typ";
const COMPILES: &str = "= Report\n\nThe preview shows this.\n";
const INCLUDES_A_CHAPTER: &str = "= Report\n\n#include \"chapter.typ\"\n";
const FAILS_ON_LINE_3: &str = "= Report\n\n#nowhere-defined\n";
const CALLS_A_BROKEN_FUNCTION: &str = "#import \"chapter.typ\": broken\n= Report\n#broken()\n";
const BROKEN_FUNCTION: &str = "#let broken() = nowhere-defined\n";
const NEEDS_A_PACKAGE: &str = "#import \"@preview/caudra-never-published:0.1.0\": *\n";
const MISSING_PACKAGE: &str = "@preview/caudra-never-published:0.1.0";
const PDF_MAGIC: &[u8] = b"%PDF";
const OCTET_STREAM: &str = "application/octet-stream";
const UNKNOWN_VARIABLE: &str = "unknown variable";

/// A preview's JSON head, and the PDF's bytes after it.
fn preview(fixture: &Fixture, path: &str) -> (Value, Vec<u8>) {
    let mut reply = fixture.server.send_raw(
        Some(fixture.server.origin()),
        Method::GET,
        &fixture.url(&format!("typst?path={path}")),
        |request| request.bearer_auth(&fixture.token),
    );
    assert_eq!(
        reply.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&reply.body)
    );
    assert_eq!(reply.headers[CONTENT_TYPE], OCTET_STREAM);
    let head_length: usize = reply.headers[TYPST_HEAD_HEADER]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    let pdf = reply.body.split_off(head_length);
    (serde_json::from_slice(&reply.body).unwrap(), pdf)
}

#[test_case(DOCUMENT ; "at_the_root")]
#[test_case(NESTED_DOCUMENT ; "in_a_folder")]
fn a_document_compiles_to_a_pdf_that_stays_out_of_the_worktree(path: &str) {
    let fixture = Fixture::new();
    let source = fixture.root.path().join(path);
    fs::create_dir_all(source.parent().unwrap()).unwrap();
    fs::write(&source, COMPILES).unwrap();

    let (head, pdf) = preview(&fixture, path);

    assert!(pdf.starts_with(PDF_MAGIC));
    assert_eq!(head["pages"], 1);
    assert_eq!(head["diagnostics"], Value::Array(Vec::new()));
    assert!(!source.with_extension("pdf").exists());
}

#[test]
fn a_preview_names_every_project_file_the_document_read() {
    let fixture = Fixture::new();
    fs::write(fixture.root.path().join(DOCUMENT), INCLUDES_A_CHAPTER).unwrap();
    fs::write(fixture.root.path().join(CHAPTER), COMPILES).unwrap();

    let (head, pdf) = preview(&fixture, DOCUMENT);

    assert!(pdf.starts_with(PDF_MAGIC));
    assert_eq!(head["files"], json!([CHAPTER, DOCUMENT]));
}

#[test]
fn an_error_in_an_imported_file_traces_back_to_the_call() {
    let fixture = Fixture::new();
    fs::write(fixture.root.path().join(DOCUMENT), CALLS_A_BROKEN_FUNCTION).unwrap();
    fs::write(fixture.root.path().join(CHAPTER), BROKEN_FUNCTION).unwrap();

    let (head, _) = preview(&fixture, DOCUMENT);

    let diagnostic = &head["diagnostics"][0];
    assert_eq!(diagnostic["file"], CHAPTER, "{diagnostic}");
    assert_eq!(diagnostic["trace"], json!([format!("{DOCUMENT}:3")]));
}

#[test]
fn a_document_with_an_error_answers_where_it_is_without_a_pdf() {
    let fixture = Fixture::new();
    fs::write(fixture.root.path().join(DOCUMENT), FAILS_ON_LINE_3).unwrap();

    let (reply, pdf) = preview(&fixture, DOCUMENT);

    assert!(pdf.is_empty());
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

    let (reply, pdf) = preview(&fixture, DOCUMENT);

    assert!(pdf.is_empty());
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
