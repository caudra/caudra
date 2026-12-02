use std::fs;
use std::path::PathBuf;

use caudra_config::PROJECT_DIR;
use caudra_typst::templates::{MANIFEST_FILE, TEMPLATES_SUBDIR};
use http::header::CONTENT_TYPE;
use http::{Method, StatusCode};
use serde_json::{Value, json};
use test_case::test_case;

use super::super::typst::{
    ALREADY_THERE, NOT_DOWNLOADED, NOT_TYPST, PLAN_CHANGED, TYPST_HEAD_HEADER,
};
use super::{FILE, Fixture};
use crate::test_server::Reply;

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
const TYPST_TEMPLATES: &str = "typst/templates";
const TYPST_NEW: &str = "typst/new";
const TYPST_PLAN: &str = "typst/plan";
const BUILTIN: &str = "builtin";
const PROJECT: &str = "project";
const SIDECAR: &str = ".github/workflows/ci.yml";
const SIDECAR_TEXT: &str = "on: push\n";
const PLAN_CHANGED_REASON: &str = "plan_changed";
const BUILTIN_TEMPLATES: [&str; 7] = [
    "cv", "invoice", "letter", "math", "paper", "report", "slides",
];
const LETTER: &str = "letter";
const NEW_LETTER: &str = "letters/okafor.typ";
const PROJECT_LETTER: &str = "The project's own letter";
const TEMPLATE_FOLDER: &str = "template";
const ENTRYPOINT: &str = "main.typ";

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

/// Adds the project template `name`, whose main file holds `body`, returning its folder.
fn project_template(fixture: &Fixture, name: &str, description: &str, body: &str) -> PathBuf {
    let package = fixture
        .root
        .path()
        .join(PROJECT_DIR)
        .join(TEMPLATES_SUBDIR)
        .join(name);
    fs::create_dir_all(package.join(TEMPLATE_FOLDER)).unwrap();
    fs::write(
        package.join(MANIFEST_FILE),
        format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nentrypoint = \"{TEMPLATE_FOLDER}/{ENTRYPOINT}\"\ndescription = \"{description}\"\n\n[template]\npath = \"{TEMPLATE_FOLDER}\"\nentrypoint = \"{ENTRYPOINT}\"\n"
        ),
    )
    .unwrap();
    fs::write(package.join(TEMPLATE_FOLDER).join(ENTRYPOINT), body).unwrap();
    package.join(TEMPLATE_FOLDER)
}

/// Starts `path` from `template`, saying the person saw it come from `source` and write `files`.
fn start(fixture: &Fixture, path: &str, template: &str, source: &str, files: &[&str]) -> Reply {
    fixture.post(
        TYPST_NEW,
        json!({ "path": path, "template": template, "source": source, "files": files }),
    )
}

fn plan(fixture: &Fixture, path: &str, template: &str) -> Reply {
    fixture.get(&format!("{TYPST_PLAN}?path={path}&template={template}"))
}

/// Adds a project `letter` that also writes a CI workflow beside the document.
fn letter_with_a_sidecar(fixture: &Fixture) {
    let folder = project_template(fixture, LETTER, PROJECT_LETTER, COMPILES);
    let sidecar = folder.join(SIDECAR);
    fs::create_dir_all(sidecar.parent().unwrap()).unwrap();
    fs::write(sidecar, SIDECAR_TEXT).unwrap();
}

#[test]
fn the_templates_list_every_builtin_one_by_name() {
    let fixture = Fixture::new();

    let listed = fixture.json(TYPST_TEMPLATES);

    let templates = listed["templates"].as_array().unwrap();
    let names: Vec<&str> = templates
        .iter()
        .map(|template| template["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, BUILTIN_TEMPLATES);
    assert!(
        templates
            .iter()
            .all(|template| template["source"] == "builtin"
                && !template["description"].as_str().unwrap().is_empty()),
        "{listed}"
    );
}

#[test]
fn a_project_template_replaces_the_builtin_one_of_its_name() {
    let fixture = Fixture::new();
    project_template(&fixture, LETTER, PROJECT_LETTER, COMPILES);

    let listed = fixture.json(TYPST_TEMPLATES);
    let reply = start(&fixture, NEW_LETTER, LETTER, PROJECT, &[NEW_LETTER]);

    let letter = listed["templates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|template| template["name"] == LETTER)
        .unwrap();
    assert_eq!(
        *letter,
        json!({ "name": LETTER, "description": PROJECT_LETTER, "source": "project" })
    );
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
    assert_eq!(
        fs::read_to_string(fixture.root.path().join(NEW_LETTER)).unwrap(),
        COMPILES
    );
}

#[test]
fn a_document_started_from_a_template_previews_without_a_diagnostic() {
    let fixture = Fixture::new();

    let reply = start(&fixture, NEW_LETTER, LETTER, BUILTIN, &[NEW_LETTER]);

    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
    let created: Value = serde_json::from_str(&reply.body).unwrap();
    assert_eq!(
        created,
        json!({ "files": [NEW_LETTER], "main": NEW_LETTER })
    );
    let (head, pdf) = preview(&fixture, NEW_LETTER);
    assert!(pdf.starts_with(PDF_MAGIC));
    assert_eq!(head["diagnostics"], Value::Array(Vec::new()));
}

#[test]
fn a_document_never_starts_over_a_file() {
    let fixture = Fixture::new();
    fs::write(fixture.root.path().join(DOCUMENT), COMPILES).unwrap();

    let reply = start(&fixture, DOCUMENT, LETTER, BUILTIN, &[DOCUMENT]);

    assert_eq!(reply.status, StatusCode::CONFLICT, "{}", reply.body);
    assert_eq!(
        fs::read_to_string(fixture.root.path().join(DOCUMENT)).unwrap(),
        COMPILES
    );
}

#[test_case("../outside.typ", LETTER, StatusCode::FORBIDDEN ; "outside_the_worktree")]
#[test_case("notes.md", LETTER, StatusCode::BAD_REQUEST ; "not_typst")]
#[test_case(DOCUMENT, "no-such-template", StatusCode::NOT_FOUND ; "unknown_template")]
fn a_document_the_worktree_cannot_take_is_refused(path: &str, template: &str, status: StatusCode) {
    let fixture = Fixture::new();

    let reply = start(&fixture, path, template, BUILTIN, &[path]);

    assert_eq!(reply.status, status, "{}", reply.body);
    assert!(!fixture.root.path().join(DOCUMENT).exists());
}

#[test]
fn the_plan_names_where_a_template_comes_from_and_every_file_it_writes() {
    let fixture = Fixture::new();
    letter_with_a_sidecar(&fixture);

    let reply = plan(&fixture, DOCUMENT, LETTER);

    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let mut planned: Value = serde_json::from_str(&reply.body).unwrap();
    planned["files"]
        .as_array_mut()
        .unwrap()
        .sort_by_key(|file| file.as_str().unwrap().to_owned());
    assert_eq!(
        planned,
        json!({ "source": PROJECT, "files": [SIDECAR, DOCUMENT] })
    );
}

#[test]
fn the_plan_names_the_files_already_there() {
    let fixture = Fixture::new();
    fs::write(fixture.root.path().join(DOCUMENT), COMPILES).unwrap();

    let reply = plan(&fixture, DOCUMENT, LETTER);

    assert_eq!(reply.status, StatusCode::CONFLICT, "{}", reply.body);
    assert!(reply.body.contains(ALREADY_THERE), "{}", reply.body);
    assert!(reply.body.contains(DOCUMENT), "{}", reply.body);
}

#[test]
fn a_document_whose_template_changed_since_its_plan_was_shown_is_refused() {
    let fixture = Fixture::new();
    let shown = plan(&fixture, DOCUMENT, LETTER);
    assert_eq!(
        serde_json::from_str::<Value>(&shown.body).unwrap(),
        json!({ "source": BUILTIN, "files": [DOCUMENT] })
    );
    letter_with_a_sidecar(&fixture);

    let reply = start(&fixture, DOCUMENT, LETTER, BUILTIN, &[DOCUMENT]);

    assert_eq!(
        reply.status,
        StatusCode::PRECONDITION_FAILED,
        "{}",
        reply.body
    );
    let refusal: Value = serde_json::from_str(&reply.body).unwrap();
    assert_eq!(
        refusal,
        json!({ "error": PLAN_CHANGED, "reason": PLAN_CHANGED_REASON })
    );
    assert!(!fixture.root.path().join(DOCUMENT).exists());
    assert!(!fixture.root.path().join(SIDECAR).exists());
}

#[test]
fn starting_a_document_requires_a_credential() {
    let fixture = Fixture::new();

    let reply = fixture
        .server
        .send(Method::POST, &fixture.url(TYPST_NEW), |request| {
            request.json(&json!({
                "path": DOCUMENT,
                "template": LETTER,
                "source": BUILTIN,
                "files": [DOCUMENT],
            }))
        });

    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    assert!(!fixture.root.path().join(DOCUMENT).exists());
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
