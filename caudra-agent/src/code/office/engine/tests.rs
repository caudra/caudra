use std::process::Command;

use test_case::test_case;

use super::*;
use crate::engine::testing;

/// The environment variable that has [`the_office_engine_process`] run the engine.
const ENTRY_MARKER: &str = "CAUDRA_TEST_OFFICE_ENGINE";
const ENTRY_TEST: &str = "the_office_engine_process";
const RUN: &str = "run";
/// A DOCX file with two comments, an insertion and a deletion, and a deck of four slides.
const REVIEW: &[u8] = include_bytes!("../../../../../caudra-office/fixtures/review.docx");
const DECK: &[u8] = include_bytes!("../../../../../caudra-office/fixtures/deck.pptx");
const INSERTION: &str = "{++ INSERTEDSENTENCE Payment is due within thirty days.++}";
const NOT_A_DOCUMENT: &[u8] = b"PK\x03\x04 not an archive";

/// The command that runs [`the_office_engine_process`] in this test binary as the engine.
pub(super) fn entry_command() -> Command {
    let module = module_path!()
        .split_once("::")
        .map_or(module_path!(), |(_, module)| module);
    testing::entry_command(&format!("{module}::{ENTRY_TEST}"), ENTRY_MARKER, RUN)
}

/// The engine's process when this test binary runs as one, and otherwise nothing.
#[test]
fn the_office_engine_process() {
    testing::run_entry::<Documents>(ENTRY_MARKER);
}

fn never() -> bool {
    false
}

#[test_case(REVIEW, Format::Docx ; "docx")]
#[test_case(DECK, Format::Pptx ; "pptx")]
fn a_job_in_the_engine_process_gives_what_it_gives_in_process(bytes: &[u8], format: Format) {
    let (own, child) = (Engine::InProcess, Engine::Entry(LIMITS));
    assert_eq!(
        child.info(bytes, format, &never),
        own.info(bytes, format, &never)
    );
    let converted = child.convert(bytes, format, Output::Markdown, &never);
    assert_eq!(
        converted,
        own.convert(bytes, format, Output::Markdown, &never)
    );
    assert!(converted.is_ok());
}

#[test]
fn tracked_changes_cross_from_the_engine_process() {
    let markdown = Engine::Entry(LIMITS)
        .convert(REVIEW, Format::Docx, Output::Markdown, &never)
        .unwrap();
    assert!(markdown.contains(INSERTION), "{markdown}");
}

#[test_case(NOT_A_DOCUMENT, Format::Docx ; "docx")]
#[test_case(&REVIEW[..REVIEW.len() / 2], Format::Docx ; "truncated_docx")]
#[test_case(NOT_A_DOCUMENT, Format::Ppt ; "ppt")]
fn why_a_document_cannot_be_read_crosses_from_the_engine_process(bytes: &[u8], format: Format) {
    let refused = Engine::Entry(LIMITS).convert(bytes, format, Output::Text, &never);
    assert!(
        matches!(
            refused,
            Err(OfficeEngineError::Office(OfficeError::Malformed(_)))
        ),
        "{refused:?}"
    );
    assert_eq!(
        refused,
        Engine::InProcess.convert(bytes, format, Output::Text, &never)
    );
}
