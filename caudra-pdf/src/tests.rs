use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::Cursor;
use std::path::Path;

use caudra_typst::{Format, Now, OutputOptions, PackageDirs, Request};
use image::{ImageFormat as Encoding, Rgb, RgbImage};
use tempfile::TempDir;
use test_case::test_case;

use super::*;

/// Names the folder of the PDF trial corpus, whose larger files tests read only when it is set.
const CORPUS: &str = "CAUDRA_PDF_CORPUS";
const MAIN: &str = "main.typ";
const MULTILINGUAL: &[u8] = include_bytes!("../fixtures/multilingual-two-column.pdf");
const ENCRYPTED_AES: &[u8] = include_bytes!("../fixtures/encrypted-aes256.pdf");
const ENCRYPTED_RC4: &[u8] = include_bytes!("../fixtures/encrypted-rc4.pdf");
const ENCRYPTED_PASSWORD: &[u8] = include_bytes!("../fixtures/encrypted-password.pdf");
const SCANNED: &[u8] = include_bytes!("../fixtures/scanned.pdf");
const PHOTO: &[u8] = include_bytes!("../fixtures/photo.jpg");
const PHOTO_FILE: &str = "photo.jpg";
const CHART_FILE: &str = "chart.png";
const SEALED: &str = "Sealed report";
const PNG_MAGIC: &[u8] = b"\x89PNG";
const JPEG_MAGIC: &[u8] = &[0xFF, 0xD8];
const POINTS_PER_CM: f64 = 72.0 / 2.54;
const TOLERANCE: f64 = 3.0;
const PAGE_ONE: &str =
    "Apples grow on trees in the orchard behind the old farmhouse near the river.";
const PAGE_TWO: &str =
    "Bridges span the wide valley where the morning trains cross toward the city.";
const PAGE_THREE: &str =
    "Copper wires carry the signal from the station to every house on the hill.";
const INSERTED: &str =
    "Dolphins swim beside the boats that leave the harbour before the sun rises.";
const CHANGED_THREE: &str =
    "Copper wires carry the signal from the station to every barn on the hill.";
const LAYOUT: &str =
    "#set page(paper: \"a5\", margin: 2cm)\n#set document(title: \"Field notes\")\n";
const BLOCKS: &str = "#set page(paper: \"a5\", margin: 2cm)\n#set par(spacing: 2em)\n= Findings\nThe first paragraph tells what the survey found in the northern fields, over two lines at least so that it wraps.\n\nThe second paragraph says what to do next.\n";
const MARKER: &str =
    "#set page(paper: \"a5\", margin: 0cm)\n#place(top + left, dx: 2cm, dy: 3cm)[Marker]\n";
const IMAGES: &str = "#image(\"photo.jpg\", width: 4cm)\n#image(\"chart.png\", width: 3cm)\n";
const HUGE_PAGE: &str = "#set page(width: 100cm, height: 100cm)\nBig\n";

/// The PDF Typst compiles `source` to, beside `files`.
fn typst(source: &str, files: &[(&str, &[u8])]) -> Vec<u8> {
    let directory = TempDir::new().unwrap();
    fs::write(directory.path().join(MAIN), source).unwrap();
    for (name, bytes) in files {
        fs::write(directory.path().join(name), bytes).unwrap();
    }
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

fn pages(texts: &[&str]) -> Vec<u8> {
    typst(&format!("{LAYOUT}{}", texts.join("\n#pagebreak()\n")), &[])
}

fn all_text(bytes: &[u8]) -> String {
    text(bytes, &TextOptions::default())
        .unwrap()
        .into_iter()
        .map(|page| page.text)
        .collect::<Vec<_>>()
        .join("\n")
}

fn chart() -> Vec<u8> {
    let image = RgbImage::from_fn(20, 10, |x, _| Rgb([(x * 12) as u8, 40, 200]));
    let mut png = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut png), Encoding::Png)
        .unwrap();
    png
}

fn position(text: &str, needle: &str) -> usize {
    text.find(needle)
        .unwrap_or_else(|| panic!("{needle:?} not in {text:?}"))
}

#[test]
fn a_two_column_page_reads_its_left_column_first() {
    let text = all_text(MULTILINGUAL);
    let headings = [
        "Ligatures and hyphenation",
        "Mathematics",
        "日本語",
        "中文",
        "العربية",
        "עברית",
        "More text",
    ];
    let found: Vec<usize> = headings
        .iter()
        .map(|heading| position(&text, heading))
        .collect();
    assert!(found.is_sorted(), "{found:?}");
    position(
        &text,
        "the final affidavits, efficiently fulfilling the flawless workflow",
    );
}

#[test_case("כל בני האדם נולדו בני חורין" ; "hebrew")]
#[test_case("متساوين في الكرامة والحقوق" ; "arabic")]
#[test_case("すべての人間は、生まれながらにして自由であり" ; "japanese")]
#[test_case("人人生而自由，在尊严和权利上一律平等" ; "chinese")]
fn a_script_reads_in_logical_order(sentence: &str) {
    position(&all_text(MULTILINGUAL), sentence);
}

#[test_case(ENCRYPTED_AES, "AES 256-bit" ; "aes_256")]
#[test_case(ENCRYPTED_RC4, "RC4 128-bit" ; "rc4_128")]
fn an_empty_user_password_opens(bytes: &[u8], algorithm: &str) {
    assert_eq!(info(bytes).unwrap().encryption.as_deref(), Some(algorithm));
    position(&all_text(bytes), SEALED);
}

#[test]
fn a_user_password_is_refused() {
    assert_eq!(info(ENCRYPTED_PASSWORD), Err(PdfError::PasswordProtected));
}

#[test_case(b"<html><body>Blocked</body></html>", PdfError::NotPdf ; "html")]
#[test_case(&MULTILINGUAL[..MULTILINGUAL.len() / 2], PdfError::Truncated ; "cut_in_half")]
#[test_case(&ENCRYPTED_AES[..ENCRYPTED_AES.len() - 100], PdfError::Truncated ; "cut_near_the_end")]
fn a_file_that_cannot_be_read_says_why(bytes: &[u8], error: PdfError) {
    assert_eq!(text(bytes, &TextOptions::default()), Err(error));
}

#[test]
fn a_scanned_page_is_told_apart() {
    let scanned = info(SCANNED).unwrap();
    assert!(scanned.pages[0].scanned, "{:?}", scanned.pages[0]);
    assert_eq!(all_text(SCANNED), "");
    let typeset = info(ENCRYPTED_AES).unwrap();
    assert!(!typeset.pages[0].scanned, "{:?}", typeset.pages[0]);
}

#[test]
fn info_lists_pages_fonts_metadata_and_outline() {
    let bytes = typst(
        &format!("{LAYOUT}= Intro\nText.\n#pagebreak()\n= Method\nMore.\n"),
        &[],
    );
    let info = info(&bytes).unwrap();
    assert_eq!(info.page_count, 2);
    assert_eq!(info.metadata.title.as_deref(), Some("Field notes"));
    assert_eq!(info.encryption, None);
    let outline: Vec<(&str, Option<usize>)> = info
        .outline
        .iter()
        .map(|entry| (entry.title.as_str(), entry.page))
        .collect();
    assert_eq!(outline, [("Intro", Some(1)), ("Method", Some(2))]);
    let page = &info.pages[0];
    assert_eq!(
        (page.width.round(), page.height.round(), page.rotation),
        (420.0, 595.0, 0)
    );
    assert!(!page.fonts.is_empty());
    for font in &page.fonts {
        assert!(font.embedded, "{font:?}");
        assert!(!font.name.contains('+'), "{font:?}");
    }
}

#[test]
fn a_run_is_placed_where_the_page_draws_it() {
    let pages = text(
        &typst(MARKER, &[]),
        &TextOptions {
            positions: true,
            ..TextOptions::default()
        },
    )
    .unwrap();
    let runs = pages[0].runs.as_ref().unwrap();
    let marker = runs.iter().find(|run| run.text == "Marker").unwrap();
    assert!(
        (marker.x - 2.0 * POINTS_PER_CM).abs() < TOLERANCE,
        "{marker:?}"
    );
    assert!(
        (marker.y - 3.0 * POINTS_PER_CM).abs() < TOLERANCE,
        "{marker:?}"
    );
    assert!(marker.w > marker.h, "{marker:?}");
}

#[test]
fn blocks_split_headings_from_paragraphs() {
    let pages = text(
        &typst(BLOCKS, &[]),
        &TextOptions {
            blocks: true,
            ..TextOptions::default()
        },
    )
    .unwrap();
    let blocks = pages[0].blocks.as_ref().unwrap();
    let summary: Vec<(&str, bool)> = blocks
        .iter()
        .map(|block| (&block.text[..block.text.len().min(20)], block.bold))
        .collect();
    assert_eq!(
        summary,
        [
            ("Findings", true),
            ("The first paragraph ", false),
            ("The second paragraph", false)
        ]
    );
    assert!(
        blocks[1].text.ends_with("so that it wraps."),
        "{:?}",
        blocks[1]
    );
    assert!(blocks[0].size > blocks[1].size);
    assert!(!blocks[1].font.is_empty());
}

#[test]
fn a_page_s_images_come_with_their_placement() {
    let bytes = typst(IMAGES, &[(PHOTO_FILE, PHOTO), (CHART_FILE, &chart())]);
    let found = images(&bytes, 1).unwrap();
    let [photo, chart] = found.as_slice() else {
        panic!("{found:?}");
    };
    assert_eq!(photo.format, ImageFormat::Jpeg);
    assert!(photo.bytes.starts_with(JPEG_MAGIC));
    assert_eq!((photo.width_px, photo.height_px), (48, 32));
    assert!(
        (photo.w - 4.0 * POINTS_PER_CM).abs() < TOLERANCE,
        "{photo:?}"
    );
    assert_eq!(chart.format, ImageFormat::Png);
    assert!(chart.bytes.starts_with(PNG_MAGIC));
    assert_eq!((chart.width_px, chart.height_px), (20, 10));
    assert!(chart.y > photo.y + photo.h - TOLERANCE, "{chart:?}");
}

#[test]
fn a_page_renders_at_the_resolution_asked() {
    let rendered = render(
        ENCRYPTED_AES,
        &RenderOptions {
            pages: None,
            ppi: POINTS_PER_INCH,
        },
    )
    .unwrap();
    let [page] = rendered.as_slice() else {
        panic!("{rendered:?}");
    };
    assert!(page.png.starts_with(PNG_MAGIC));
    assert_eq!((page.width, page.height), (419, 595));
}

#[test_case(MIN_PPI / 2.0 ; "too_coarse")]
#[test_case(MAX_PPI * 2.0 ; "too_fine")]
fn a_resolution_out_of_range_is_refused(ppi: f32) {
    let options = RenderOptions { pages: None, ppi };
    assert_eq!(
        render(ENCRYPTED_AES, &options),
        Err(PdfError::Ppi {
            ppi,
            min: MIN_PPI,
            max: MAX_PPI
        })
    );
}

#[test]
fn a_render_past_the_pixel_cap_is_refused() {
    let options = RenderOptions {
        pages: None,
        ppi: MAX_PPI,
    };
    assert!(matches!(
        render(&typst(HUGE_PAGE, &[]), &options),
        Err(PdfError::RenderTooLarge {
            page: 1,
            limit: MAX_RENDER_PIXELS,
            ..
        })
    ));
}

#[test_case(vec![0], PdfError::NoSuchPage { page: 0, pages: 1 } ; "page_zero")]
#[test_case(vec![2], PdfError::NoSuchPage { page: 2, pages: 1 } ; "past_the_end")]
#[test_case(vec![1; MAX_RENDER_PAGES + 1], PdfError::TooManyPagesSelected { selected: MAX_RENDER_PAGES + 1, limit: MAX_RENDER_PAGES } ; "too_many")]
fn a_page_selection_out_of_bounds_is_refused(pages: Vec<usize>, error: PdfError) {
    let options = RenderOptions {
        pages: Some(pages),
        ppi: MIN_PPI,
    };
    assert_eq!(render(ENCRYPTED_AES, &options), Err(error));
}

#[test]
fn identical_documents_differ_nowhere() {
    let bytes = pages(&[PAGE_ONE, PAGE_TWO]);
    let diff = diff(&bytes, &bytes, &DiffOptions::default()).unwrap();
    assert_eq!(diff.changed_ratio, 0.0);
    assert!(diff.pages.is_empty(), "{:?}", diff.pages);
    assert_eq!(
        diff.alignment,
        [
            PagePair {
                a: Some(1),
                b: Some(1)
            },
            PagePair {
                a: Some(2),
                b: Some(2)
            }
        ]
    );
}

#[test]
fn an_inserted_page_shifts_the_alignment() {
    let before = pages(&[PAGE_ONE, PAGE_TWO, PAGE_THREE]);
    let after = pages(&[PAGE_ONE, INSERTED, PAGE_TWO, CHANGED_THREE]);
    let diff = diff(&before, &after, &DiffOptions::default()).unwrap();
    assert_eq!(
        diff.alignment,
        [
            PagePair {
                a: Some(1),
                b: Some(1)
            },
            PagePair {
                a: None,
                b: Some(2)
            },
            PagePair {
                a: Some(2),
                b: Some(3)
            },
            PagePair {
                a: Some(3),
                b: Some(4)
            }
        ]
    );
    let [inserted, changed] = diff.pages.as_slice() else {
        panic!("{:?}", diff.pages);
    };
    assert_eq!(
        (inserted.a, inserted.b, inserted.changed_ratio),
        (None, Some(2), 1.0)
    );
    assert_eq!((changed.a, changed.b), (Some(3), Some(4)));
    assert_eq!(
        changed.text_changes,
        [TextChange {
            removed: "house".to_owned(),
            added: "barn".to_owned()
        }]
    );
    assert!(!changed.boxes.is_empty());
    assert!(
        changed.changed_ratio > 0.0 && changed.changed_ratio < 0.2,
        "{changed:?}"
    );
    let expected = (1.0 + changed.changed_ratio) / 4.0;
    assert!(
        (diff.changed_ratio - expected).abs() < 0.01,
        "{}",
        diff.changed_ratio
    );
}

#[test]
fn a_diff_compares_only_the_pages_asked() {
    let before = pages(&[PAGE_ONE, PAGE_TWO, PAGE_THREE]);
    let after = pages(&[PAGE_TWO]);
    let options = DiffOptions {
        a_pages: Some(vec![2]),
        b_pages: None,
    };
    let diff = diff(&before, &after, &options).unwrap();
    assert_eq!(
        diff.alignment,
        [PagePair {
            a: Some(2),
            b: Some(1)
        }]
    );
    assert_eq!(diff.changed_ratio, 0.0);
}

/// Reads every PDF of the trial corpus that [`CORPUS`] names: each reads or fails with a reason,
/// and the derived files fail or read as they were made to.
#[test]
fn the_corpus_reads_or_says_why() {
    let Some(corpus) = env::var_os(CORPUS) else {
        return;
    };
    let corpus = Path::new(&corpus).join("pdf");
    for entry in fs::read_dir(&corpus).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_stem().unwrap().to_string_lossy().into_owned();
        let bytes = fs::read(&path).unwrap();
        let expected = match name.as_str() {
            "derived-html-not-pdf" => Some(PdfError::NotPdf),
            "derived-truncated-55pct-bert" => Some(PdfError::Truncated),
            "derived-encrypted-user-password" => Some(PdfError::PasswordProtected),
            _ => None,
        };
        let read = info(&bytes);
        match expected {
            Some(error) => assert_eq!(read, Err(error), "{name}"),
            None => {
                let info = read.unwrap_or_else(|error| panic!("{name}: {error}"));
                let text = all_text(&bytes);
                let scanned = info.pages.iter().all(|page| page.scanned);
                assert_eq!(text.trim().is_empty(), scanned, "{name}");
            }
        }
    }
    let rotated = info(&fs::read(corpus.join("derived-rotated-resnet.pdf")).unwrap()).unwrap();
    let rotations: Vec<u32> = rotated.pages.iter().map(|page| page.rotation).collect();
    assert_eq!(rotations, [90, 180, 270, 0]);
    let spec = info(&fs::read(corpus.join("pdf-spec-iso32000-2008.pdf")).unwrap()).unwrap();
    assert_eq!(spec.encryption.as_deref(), Some("RC4 40-bit"));
}
