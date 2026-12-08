//! The Typst engine as the `caudra` binary runs it, with the allocator a release ships, where the
//! `typst` tool's own tests compile in their test binary.
#![cfg(debug_assertions)]

#[cfg(all(test, caudra_dev_dylib))]
extern crate dev_dylib;

use std::fs;
use std::path::PathBuf;

use caudra_agent::code::typst::engine::{Engine, LIMITS, request};
use tempfile::TempDir;
use test_case::test_case;

const BINARY: &str = env!("CARGO_BIN_EXE_caudra");
const MAIN: &str = "main.typ";
const TWO_PAGES: &str = "= Report\nFirst page.\n#pagebreak()\nSecond page.";
const BROKEN: &str = "= Report\n#nonexistent(1)";
const PDF_MAGIC: &[u8] = b"%PDF";

#[test_case(TWO_PAGES, 2, 0 ; "a_document_compiles_to_a_pdf")]
#[test_case(BROKEN, 0, 1 ; "an_error_comes_back_placed")]
fn a_document_compiles_through_the_binarys_engine(document: &str, pages: usize, errors: usize) {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join(MAIN), document).unwrap();
    let job = request(
        dir.path().to_path_buf(),
        MAIN.to_owned(),
        Default::default(),
    )
    .unwrap();
    let compiled = Engine::Binary(PathBuf::from(BINARY), LIMITS)
        .compile(job, &|| false)
        .unwrap();
    assert_eq!(compiled.page_count, pages);
    assert_eq!(
        compiled.diagnostics.len(),
        errors,
        "{:?}",
        compiled.diagnostics
    );
    match compiled.diagnostics.first() {
        Some(diagnostic) => {
            let location = diagnostic.location.as_ref().unwrap();
            assert_eq!((location.file.as_str(), location.start.line), (MAIN, 2));
            assert!(compiled.output.is_empty());
        }
        None => assert!(compiled.output[0].starts_with(PDF_MAGIC)),
    }
}
