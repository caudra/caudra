//! The Office engine as the `caudra` binary runs it, with the allocator a release ships, where the
//! engine's own tests run in their test binary.
#![cfg(debug_assertions)]

#[cfg(all(test, caudra_dev_dylib))]
extern crate dev_dylib;

use std::path::PathBuf;

use caudra_agent::code::office::engine::{Engine, LIMITS, OfficeEngineError};
use caudra_office::{Format, OfficeError, Output, Review};

const BINARY: &str = env!("CARGO_BIN_EXE_caudra");
const REVIEW: &[u8] = include_bytes!("../caudra-office/fixtures/review.docx");
const INSERTION: &str = "{++ INSERTEDSENTENCE Payment is due within thirty days.++}";
const COMMENT: &str = "{==EUR 4,000==}{>>Carol Counsel: ";

fn never() -> bool {
    false
}

fn engine() -> Engine {
    Engine::Binary(PathBuf::from(BINARY), LIMITS)
}

#[test]
fn a_docx_file_reads_through_the_binarys_engine() {
    let info = engine().info(REVIEW, Format::Docx, &never).unwrap();
    assert_eq!(
        info.review,
        Some(Review {
            comments: 2,
            insertions: 1,
            deletions: 1,
            formatting_changes: 0,
        })
    );
    let markdown = engine()
        .convert(REVIEW, Format::Docx, Output::Markdown, &never)
        .unwrap();
    assert!(
        markdown.contains(INSERTION) && markdown.contains(COMMENT),
        "{markdown}"
    );
}

#[test]
fn a_damaged_file_fails_in_the_binarys_engine() {
    let damaged = &REVIEW[..REVIEW.len() / 2];
    let refused = engine().convert(damaged, Format::Docx, Output::Text, &never);
    assert!(
        matches!(
            refused,
            Err(OfficeEngineError::Office(OfficeError::Malformed(_)))
        ),
        "{refused:?}"
    );
}
