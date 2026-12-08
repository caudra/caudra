//! The PDF engine as the `caudra` binary runs it, with the allocator a release ships, where the
//! engine's own tests run in their test binary.
#![cfg(debug_assertions)]

#[cfg(all(test, caudra_dev_dylib))]
extern crate dev_dylib;

use std::fs;
use std::path::PathBuf;

use caudra_agent::code::pdf::engine::{Engine, LIMITS};
use caudra_agent::code::typst::engine::{self as typst_engine, request};
use caudra_pdf::{MAX_RENDER_PAGES, RenderOptions, RenderPages, TextOptions};
use tempfile::TempDir;

const BINARY: &str = env!("CARGO_BIN_EXE_caudra");
const MAIN: &str = "main.typ";
const FIRST: &str = "First page.";
const SECOND: &str = "Second page.";
const PNG_MAGIC: &[u8] = b"\x89PNG";
const PPI: f32 = 36.0;

fn never() -> bool {
    false
}

/// A two-page PDF the binary's Typst engine compiles.
fn two_pages() -> Vec<u8> {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join(MAIN),
        format!("{FIRST}\n#pagebreak()\n{SECOND}"),
    )
    .unwrap();
    let job = request(
        dir.path().to_path_buf(),
        MAIN.to_owned(),
        Default::default(),
    )
    .unwrap();
    let mut compiled = typst_engine::Engine::Binary(PathBuf::from(BINARY), typst_engine::LIMITS)
        .compile(job, &never)
        .unwrap();
    compiled.output.remove(0)
}

#[test]
fn a_pdf_reads_through_the_binarys_engine() {
    let pdf = two_pages();
    let place = Engine::Binary(PathBuf::from(BINARY), LIMITS)
        .place(&never)
        .unwrap();
    assert_eq!(place.info(&pdf, &never).unwrap().page_count, 2);
    let texts: Vec<_> = place
        .text(&pdf, TextOptions::default(), &never)
        .unwrap()
        .pages
        .into_iter()
        .map(|page| page.text)
        .collect();
    assert_eq!(texts, [FIRST, SECOND]);
    let options = RenderOptions {
        pages: RenderPages::First(MAX_RENDER_PAGES),
        ppi: PPI,
    };
    let rendered = place.render(&pdf, options, &never).unwrap();
    assert_eq!(rendered.len(), 2);
    assert!(rendered.iter().all(|page| page.png.starts_with(PNG_MAGIC)));
}
