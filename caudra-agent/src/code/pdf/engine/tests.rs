use std::collections::BTreeMap;
use std::fs;
use std::io::Cursor;
use std::process::Command;
use std::time::Instant;

use caudra_pdf::{MAX_PPI, MAX_RENDER_PAGES, RenderPages};
use caudra_typst::{Format, Now, OutputOptions, PackageDirs, Request};
use image::{ImageFormat, Rgb, RgbImage};
use tempfile::TempDir;
use test_case::test_case;

use super::*;
use crate::engine::testing;

/// The environment variable that has [`the_pdf_engine_process`] run the engine.
const ENTRY_MARKER: &str = "CAUDRA_TEST_PDF_ENGINE";
const ENTRY_TEST: &str = "the_pdf_engine_process";
const RUN: &str = "run";
const MAIN: &str = "main.typ";
const CHART: &str = "chart.png";
const FIRST: &str = "Apples grow on trees in the orchard behind the old farmhouse.";
const SECOND: &str = "Bridges span the wide valley where the morning trains cross.";
const CHANGED: &str = "Bridges span the wide valley where the evening trains cross.";
const LAYOUT: &str = "#set page(paper: \"a5\", margin: 2cm)\n";
/// A page whose drawing at [`MAX_PPI`] stays within `caudra_pdf::MAX_RENDER_PIXELS`, at about
/// 140 MB of pixels: past [`SMALL`] on its own, and many seconds for [`MAX_RENDER_PAGES`] of them.
const LARGE_PAGE: &str = "#set page(width: 25cm, height: 25cm)\nLarge\n";
const PNG_MAGIC: &[u8] = b"\x89PNG";
const NOT_A_PDF: &[u8] = b"<html>not a pdf</html>";
/// How much of a PDF a truncated copy keeps.
const KEPT_PERCENT: usize = 55;
const PPI: f32 = 72.0;
const SHORT: Limits = Limits {
    time: Duration::from_secs(1),
    memory: LIMITS.memory,
};
#[cfg(any(target_os = "linux", windows))]
const SMALL_MEBIBYTES: u64 = 128;
#[cfg(any(target_os = "linux", windows))]
const SMALL: Limits = Limits {
    time: LIMITS.time,
    memory: SMALL_MEBIBYTES * MEBIBYTE,
};
/// How long a job stopped while it runs may take to end, its start included: far less than
/// [`LIMITS`] allow, even on a busy machine.
const PROMPTLY: Duration = Duration::from_secs(10);

/// The command that runs [`the_pdf_engine_process`] in this test binary as the engine.
pub(super) fn entry_command() -> Command {
    let module = module_path!()
        .split_once("::")
        .map_or(module_path!(), |(_, module)| module);
    testing::entry_command(&format!("{module}::{ENTRY_TEST}"), ENTRY_MARKER, RUN)
}

/// The engine's process when this test binary runs as one, and otherwise nothing.
#[test]
fn the_pdf_engine_process() {
    testing::run_entry::<Pdfs>(ENTRY_MARKER);
}

/// The PDF Typst compiles `source` to, beside a small PNG chart.
fn typst(source: &str) -> Vec<u8> {
    let directory = TempDir::new().unwrap();
    fs::write(directory.path().join(MAIN), source).unwrap();
    fs::write(directory.path().join(CHART), chart()).unwrap();
    let request = Request {
        root: directory.path().to_owned(),
        main: MAIN.to_owned(),
        inputs: BTreeMap::new(),
        now: Now::current(),
        output: OutputOptions {
            format: Format::Pdf,
            ..OutputOptions::default()
        },
        packages: PackageDirs {
            cache: directory.path().join("cache"),
            data: None,
        },
        system_fonts: false,
    };
    let mut compiled = caudra_typst::compile(&request).unwrap();
    assert!(compiled.succeeded(), "{:?}", compiled.diagnostics);
    compiled.output.remove(0)
}

fn chart() -> Vec<u8> {
    let image = RgbImage::from_fn(20, 10, |x, _| Rgb([(x * 12) as u8, 40, 200]));
    let mut png = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
        .unwrap();
    png
}

fn document(second: &str) -> Vec<u8> {
    typst(&format!(
        "{LAYOUT}{FIRST}\n#image(\"{CHART}\", width: 3cm)\n#pagebreak()\n{second}\n"
    ))
}

fn never() -> bool {
    false
}

/// What a job gave, for comparing the engine's process with this one.
#[derive(Debug, PartialEq)]
enum Given {
    Info(Box<Info>),
    Text(TextPages),
    Rendered(Vec<RenderedPage>),
    Images(Vec<PageImage>),
    Diff(Diff),
}

#[derive(Clone, Copy, Debug)]
enum Kind {
    Info,
    Text,
    Render,
    Images,
    Diff,
}

fn give(engine: &Engine, kind: Kind, pdf: &[u8], changed: &[u8]) -> Result<Given, PdfEngineError> {
    let engine = engine.place(&never)?;
    Ok(match kind {
        Kind::Info => Given::Info(Box::new(engine.info(pdf, &never)?)),
        Kind::Text => Given::Text(engine.text(
            pdf,
            TextOptions {
                pages: None,
                positions: true,
                blocks: true,
                budget: None,
            },
            &never,
        )?),
        Kind::Render => Given::Rendered(engine.render(
            pdf,
            RenderOptions {
                pages: RenderPages::First(MAX_RENDER_PAGES),
                ppi: PPI,
            },
            &never,
        )?),
        Kind::Images => Given::Images(engine.images(pdf, 1, &never)?),
        Kind::Diff => Given::Diff(engine.diff(pdf, changed, DiffOptions::default(), &never)?),
    })
}

#[test_case(Kind::Info ; "info")]
#[test_case(Kind::Text ; "text")]
#[test_case(Kind::Render ; "render")]
#[test_case(Kind::Images ; "images")]
#[test_case(Kind::Diff ; "diff")]
fn a_job_in_the_engine_process_gives_what_it_gives_in_process(kind: Kind) {
    let (pdf, changed) = (document(SECOND), document(CHANGED));
    let own = give(&Engine::InProcess, kind, &pdf, &changed).unwrap();
    let child = give(&Engine::Entry(LIMITS), kind, &pdf, &changed).unwrap();
    assert_eq!(own, child);
}

/// Rendered pages and images cross as parts beside the answer, and come back in place.
#[test]
fn files_come_back_beside_their_pages_and_images() {
    let pdf = document(SECOND);
    let engine = Engine::Entry(LIMITS).place(&never).unwrap();
    let options = RenderOptions {
        pages: RenderPages::First(MAX_RENDER_PAGES),
        ppi: PPI,
    };
    let pages = engine.render(&pdf, options, &never).unwrap();
    assert_eq!(pages.len(), 2);
    assert!(pages.iter().all(|page| page.png.starts_with(PNG_MAGIC)));
    let [image] = engine.images(&pdf, 1, &never).unwrap().try_into().unwrap();
    assert!(image.bytes.starts_with(PNG_MAGIC));
}

#[test]
fn the_changed_page_of_a_diff_comes_back() {
    let diff = Engine::Entry(LIMITS)
        .place(&never)
        .unwrap()
        .diff(
            &document(SECOND),
            &document(CHANGED),
            DiffOptions::default(),
            &never,
        )
        .unwrap();
    let changed: Vec<_> = diff
        .pages
        .iter()
        .filter(|page| page.changed_ratio > 0.0)
        .map(|page| (page.a, page.b))
        .collect();
    assert_eq!(changed, [(Some(2), Some(2))]);
}

/// Web fetch's reading of a PDF, its text or why it could not read it, crosses from the engine
/// process as web fetch's own reader gives it.
#[test_case(document(SECOND) ; "a_pdf")]
#[test_case(truncated() ; "a_truncated_pdf")]
fn web_text_crosses_from_the_engine_process(pdf: Vec<u8>) {
    let place = Engine::Entry(LIMITS).place(&never).unwrap();
    let Ok((Answer::WebText(read), _)) = place.run(Job::WebText, &[&pdf], &never) else {
        panic!("the engine answered another job");
    };
    assert_eq!(read, NativePdfExtractor.extract(&pdf));
    let Ok((Answer::WebPageCount(pages), _)) = place.run(Job::WebPageCount, &[&pdf], &never) else {
        panic!("the engine answered another job");
    };
    assert_eq!(pages, NativePdfExtractor.page_count(&pdf));
}

/// Web fetch and the browser read a PDF in the engine as web fetch's own reader would.
#[test_case(document(SECOND) ; "a_pdf")]
#[test_case(NOT_A_PDF.to_vec() ; "not_a_pdf")]
fn the_isolated_reader_reads_as_web_fetch_reads(pdf: Vec<u8>) {
    assert_eq!(
        IsolatedPdfExtractor.extract(&pdf),
        NativePdfExtractor.extract(&pdf)
    );
    assert_eq!(
        IsolatedPdfExtractor.page_count(&pdf),
        NativePdfExtractor.page_count(&pdf)
    );
}

fn truncated() -> Vec<u8> {
    let mut pdf = document(SECOND);
    pdf.truncate(pdf.len() * KEPT_PERCENT / 100);
    pdf
}

#[test_case(NOT_A_PDF.to_vec(), PdfError::NotPdf ; "not_a_pdf")]
#[test_case(truncated(), PdfError::Truncated ; "truncated")]
fn why_a_file_cannot_be_read_crosses_from_the_engine_process(pdf: Vec<u8>, error: PdfError) {
    assert_eq!(
        Engine::Entry(LIMITS)
            .place(&never)
            .and_then(|place| place.info(&pdf, &never)),
        Err(PdfEngineError::Pdf(error))
    );
}

fn render_every_large_page(engine: &Engine, stop: &dyn Fn() -> bool) -> PdfEngineError {
    let pages = vec![LARGE_PAGE; MAX_RENDER_PAGES].join("#pagebreak()\n");
    let options = RenderOptions {
        pages: RenderPages::First(MAX_RENDER_PAGES),
        ppi: MAX_PPI,
    };
    engine
        .place(&never)
        .and_then(|place| place.render(&typst(&pages), options, stop))
        .unwrap_err()
}

#[test]
fn a_job_past_the_time_limit_is_refused() {
    assert_eq!(
        render_every_large_page(&Engine::Entry(SHORT), &never),
        PdfEngineError::TimeLimit(SHORT.time.as_secs())
    );
}

/// This test binary allocates with the system's allocator, so the arena that caps the engine on
/// macOS holds nothing here.
#[cfg(any(target_os = "linux", windows))]
#[test]
fn a_job_allocating_past_the_memory_cap_is_refused() {
    assert_eq!(
        render_every_large_page(&Engine::Entry(SMALL), &never),
        PdfEngineError::MemoryLimit(SMALL_MEBIBYTES)
    );
}

#[test]
fn a_stopped_job_ends_at_once() {
    let started = Instant::now();
    assert_eq!(
        render_every_large_page(&Engine::Entry(LIMITS), &|| true),
        PdfEngineError::Cancelled
    );
    assert!(started.elapsed() < PROMPTLY, "{:?}", started.elapsed());
}
