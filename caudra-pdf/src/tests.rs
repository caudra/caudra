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
const SMALL_SQUARE: &str = "#place(top + left, dx: 3cm, dy: 3cm, square(size: 6pt, fill: black))\n";
/// A page of 200 by 100 units, turned a quarter, each unit 2 points.
const SCALED_TURNED_PAGE: &str = "/MediaBox [0 0 200 100] /Rotate 90 /UserUnit 2";
const USER_UNIT: f64 = 2.0;
/// [`SCALED_TURNED_PAGE`] as displayed, in points.
const DISPLAYED: (f64, f64) = (200.0, 400.0);
const FONT_SIZE: f64 = 12.0;
const AT_10_50: &str = "BT /F1 12 Tf 10 50 Td (Turned) Tj ET";
const LETTER: &str = "/MediaBox [0 0 612 792]";
const MENTIONS_ENCRYPT: &str = "BT /F1 12 Tf 72 700 Td (/Encrypt << /V 2 /Length 128 >>) Tj ET";
const DRAW_IMAGE: &str = "q 100 0 0 100 72 600 cm /Im1 Do Q";
const SHORTENED: char = '…';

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
    text(bytes.to_vec(), &TextOptions::default())
        .unwrap()
        .pages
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

/// The page numbers each of a diff's pairs aligns.
fn numbers(diff: &Diff) -> Vec<(Option<usize>, Option<usize>)> {
    diff.alignment.iter().map(|pair| (pair.a, pair.b)).collect()
}

/// A stream object of `dictionary`'s entries holding `data`.
fn stream(dictionary: &str, data: &[u8]) -> Vec<u8> {
    [
        format!("<< {dictionary} /Length {} >>\nstream\n", data.len()).as_bytes(),
        data,
        b"\nendstream",
    ]
    .concat()
}

/// A PDF of one page whose dictionary holds `entries`, drawing `content` with Helvetica as `F1`
/// and `image`, when there is one, as `Im1`.
fn handmade(entries: &str, content: &str, image: Option<Vec<u8>>) -> Vec<u8> {
    let mut objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        format!(
            "<< /Type /Page /Parent 2 0 R {entries} /Resources << /Font << /F1 5 0 R >> /XObject << /Im1 6 0 R >> >> /Contents 4 0 R >>"
        )
        .into_bytes(),
        stream("", content.as_bytes()),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
    ];
    objects.extend(image);
    let mut bytes = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(bytes.len());
        bytes.extend_from_slice(format!("{} 0 obj\n", index + 1).as_bytes());
        bytes.extend_from_slice(object);
        bytes.extend_from_slice(b"\nendobj\n");
    }
    let xref = bytes.len();
    let size = objects.len() + 1;
    bytes.extend_from_slice(format!("xref\n0 {size}\n0000000000 65535 f \n").as_bytes());
    for offset in offsets {
        bytes.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    bytes.extend_from_slice(
        format!("trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes(),
    );
    bytes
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
    assert_eq!(
        info(bytes.to_vec()).unwrap().encryption.as_deref(),
        Some(algorithm)
    );
    position(&all_text(bytes), SEALED);
}

#[test]
fn a_user_password_is_refused() {
    assert_eq!(
        info(ENCRYPTED_PASSWORD.to_vec()),
        Err(PdfError::PasswordProtected)
    );
}

#[test_case(b"<html><body>Blocked</body></html>", PdfError::NotPdf ; "html")]
#[test_case(&MULTILINGUAL[..MULTILINGUAL.len() / 2], PdfError::Truncated ; "cut_in_half")]
#[test_case(&ENCRYPTED_AES[..ENCRYPTED_AES.len() - 100], PdfError::Truncated ; "cut_near_the_end")]
fn a_file_that_cannot_be_read_says_why(bytes: &[u8], error: PdfError) {
    assert_eq!(text(bytes.to_vec(), &TextOptions::default()), Err(error));
}

#[test]
fn a_scanned_page_is_told_apart() {
    let scanned = info(SCANNED.to_vec()).unwrap();
    assert!(scanned.pages[0].scanned, "{:?}", scanned.pages[0]);
    assert_eq!(all_text(SCANNED), "");
    let typeset = info(ENCRYPTED_AES.to_vec()).unwrap();
    assert!(!typeset.pages[0].scanned, "{:?}", typeset.pages[0]);
}

#[test]
fn info_lists_pages_fonts_metadata_and_outline() {
    let bytes = typst(
        &format!("{LAYOUT}= Intro\nText.\n#pagebreak()\n= Method\nMore.\n"),
        &[],
    );
    let info = info(bytes).unwrap();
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
        typst(MARKER, &[]),
        &TextOptions {
            positions: true,
            ..TextOptions::default()
        },
    )
    .unwrap()
    .pages;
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
        typst(BLOCKS, &[]),
        &TextOptions {
            blocks: true,
            ..TextOptions::default()
        },
    )
    .unwrap()
    .pages;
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
    let found = images(bytes, 1).unwrap();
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
        ENCRYPTED_AES.to_vec(),
        &RenderOptions {
            pages: RenderPages::First(MAX_RENDER_PAGES),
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
    let options = RenderOptions {
        pages: RenderPages::First(1),
        ppi,
    };
    assert_eq!(
        render(ENCRYPTED_AES.to_vec(), &options),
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
        pages: RenderPages::First(1),
        ppi: MAX_PPI,
    };
    assert!(matches!(
        render(typst(HUGE_PAGE, &[]), &options),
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
        pages: RenderPages::Listed(pages),
        ppi: MIN_PPI,
    };
    assert_eq!(render(ENCRYPTED_AES.to_vec(), &options), Err(error));
}

#[test]
fn identical_documents_differ_nowhere() {
    let bytes = pages(&[PAGE_ONE, PAGE_TWO]);
    let diff = diff(bytes.clone(), bytes, &DiffOptions::default()).unwrap();
    assert_eq!(diff.changed_ratio, 0.0);
    assert!(diff.pages.is_empty(), "{:?}", diff.pages);
    assert_eq!(numbers(&diff), [(Some(1), Some(1)), (Some(2), Some(2))]);
}

#[test]
fn an_inserted_page_shifts_the_alignment() {
    let before = pages(&[PAGE_ONE, PAGE_TWO, PAGE_THREE]);
    let after = pages(&[PAGE_ONE, INSERTED, PAGE_TWO, CHANGED_THREE]);
    let diff = diff(before, after, &DiffOptions::default()).unwrap();
    assert_eq!(
        numbers(&diff),
        [
            (Some(1), Some(1)),
            (None, Some(2)),
            (Some(2), Some(3)),
            (Some(3), Some(4))
        ]
    );
    assert_eq!(diff.alignment[1].a_size, None);
    let a5 = diff.alignment[1].b_size.clone().unwrap();
    assert_eq!((a5.width.round(), a5.height.round()), (420.0, 595.0));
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
    let diff = diff(before, after, &options).unwrap();
    assert_eq!(numbers(&diff), [(Some(2), Some(1))]);
    assert_eq!(diff.changed_ratio, 0.0);
}

#[test]
fn a_small_drawing_alone_still_counts_as_a_change() {
    let before = typst(LAYOUT, &[]);
    let after = typst(&format!("{LAYOUT}{SMALL_SQUARE}"), &[]);
    let diff = diff(before, after, &DiffOptions::default()).unwrap();
    let [page] = diff.pages.as_slice() else {
        panic!("{:?}", diff.pages);
    };
    assert!(page.text_changes.is_empty(), "{page:?}");
    assert!(!page.boxes.is_empty(), "{page:?}");
    assert!(
        page.changed_ratio > 0.0 && page.changed_ratio < 0.01,
        "{page:?}"
    );
    assert!(diff.changed_ratio > 0.0, "{}", diff.changed_ratio);
}

/// A page turned a quarter and twice the size of its points reads, draws and compares at the
/// size it shows at.
#[test]
fn a_page_is_measured_as_displayed_after_its_rotation_and_user_unit() {
    let bytes = handmade(SCALED_TURNED_PAGE, AT_10_50, None);
    let page = &info(bytes.clone()).unwrap().pages[0];
    assert_eq!(
        (page.width, page.height, page.rotation),
        (DISPLAYED.0, DISPLAYED.1, 90)
    );
    let rendered = render(
        bytes.clone(),
        &RenderOptions {
            pages: RenderPages::First(1),
            ppi: POINTS_PER_INCH,
        },
    )
    .unwrap();
    assert_eq!(
        (rendered[0].width, rendered[0].height),
        (DISPLAYED.0 as u32, DISPLAYED.1 as u32)
    );
    let options = TextOptions {
        positions: true,
        ..TextOptions::default()
    };
    let read = text(bytes.clone(), &options).unwrap();
    let run = &read.pages[0].runs.as_ref().unwrap()[0];
    assert!(
        (run.font_size - FONT_SIZE * USER_UNIT).abs() < TOLERANCE,
        "{run:?}"
    );
    assert!(
        run.x + run.w <= DISPLAYED.0 && run.y + run.h <= DISPLAYED.1,
        "{run:?}"
    );
    let diff = diff(bytes.clone(), bytes, &DiffOptions::default()).unwrap();
    let size = PageSize {
        width: DISPLAYED.0,
        height: DISPLAYED.1,
    };
    assert_eq!(
        diff.alignment,
        [PagePair {
            a: Some(1),
            b: Some(1),
            a_size: Some(size.clone()),
            b_size: Some(size),
        }]
    );
}

#[test]
fn text_that_only_mentions_encryption_is_not_encrypted() {
    let bytes = handmade(LETTER, MENTIONS_ENCRYPT, None);
    assert_eq!(info(bytes).unwrap().encryption, None);
}

/// A JPEG whose frame says another size than the image's dictionary is decoded and written as a
/// PNG file of the pixels hayro read, never passed through as the file it is.
#[test]
fn a_jpeg_of_another_size_than_declared_is_not_passed_through() {
    let image = stream(
        "/Type /XObject /Subtype /Image /Width 10 /Height 10 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode",
        PHOTO,
    );
    let bytes = handmade(LETTER, DRAW_IMAGE, Some(image));
    let found = images(bytes, 1).unwrap();
    let [image] = found.as_slice() else {
        panic!("{found:?}");
    };
    assert_eq!(image.format, ImageFormat::Png, "{image:?}");
    assert!(image.bytes.starts_with(PNG_MAGIC));
}

#[test]
fn a_jpeg_s_frame_header_gives_its_size() {
    assert_eq!(images::jpeg_size(PHOTO), Some((48, 32)));
    assert_eq!(images::jpeg_size(PNG_MAGIC), None);
}

#[test_case(Some(1), 1, Some(2) ; "stops_before_a_page_past_the_budget")]
#[test_case(Some(0), 0, Some(1) ; "reads_nothing_when_one_page_is_past_it")]
#[test_case(None, 2, None ; "reads_every_page_without_one")]
fn text_stops_at_its_budget(budget_pages: Option<usize>, read: usize, stopped: Option<usize>) {
    let bytes = pages(&[PAGE_ONE, PAGE_TWO]);
    let options = TextOptions {
        budget: budget_pages.map(|pages| pages * PAGE_ONE.len() + PAGE_ONE.len() / 2),
        ..TextOptions::default()
    };
    let read_pages = text(bytes, &options).unwrap();
    assert_eq!(
        (read_pages.pages.len(), read_pages.stopped_before),
        (read, stopped)
    );
}

#[test]
fn a_render_of_the_first_pages_draws_those_there_are() {
    let rendered = render(
        pages(&[PAGE_ONE]),
        &RenderOptions {
            pages: RenderPages::First(MAX_RENDER_PAGES),
            ppi: MIN_PPI,
        },
    )
    .unwrap();
    assert_eq!(rendered.len(), 1);
}

#[test]
fn a_whole_document_past_the_page_limit_says_how_many_pages_it_has() {
    let pages = MAX_DIFF_PAGES + 1;
    assert_eq!(
        selected(None, pages, MAX_DIFF_PAGES),
        Err(PdfError::TooManyPages {
            pages,
            limit: MAX_DIFF_PAGES
        })
    );
}

fn changed_page(changes: usize, text: &str) -> PageDiff {
    PageDiff {
        a: Some(1),
        b: Some(1),
        text_changes: vec![
            TextChange {
                removed: text.to_owned(),
                added: String::new(),
            };
            changes
        ],
        omitted_text_changes: 0,
        boxes: Vec::new(),
        changed_ratio: 0.0,
    }
}

/// Text changes keep in page order while they fit, and the rest count as omitted.
#[test]
fn text_changes_past_the_diff_s_room_count_as_omitted() {
    let word = "a".repeat(MAX_CHANGE_CHARS);
    let fit = MAX_DIFF_TEXT_BYTES / word.len();
    let first = fit / 2;
    let mut pages = vec![
        changed_page(first, &word),
        changed_page(fit, &word),
        changed_page(1, "b"),
    ];
    diff::bound(&mut pages);
    let counts: Vec<_> = pages
        .iter()
        .map(|page| (page.text_changes.len(), page.omitted_text_changes))
        .collect();
    assert_eq!(counts, [(first, 0), (fit - first, first), (0, 1)]);
}

#[test]
fn a_long_text_change_is_cut_short() {
    let mut pages = vec![changed_page(1, &"a".repeat(MAX_CHANGE_CHARS + 1))];
    diff::bound(&mut pages);
    let removed = &pages[0].text_changes[0].removed;
    assert_eq!(removed.chars().count(), MAX_CHANGE_CHARS + 1);
    assert!(removed.ends_with(SHORTENED));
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
        let read = info(bytes.clone());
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
    let rotated = info(fs::read(corpus.join("derived-rotated-resnet.pdf")).unwrap()).unwrap();
    let rotations: Vec<u32> = rotated.pages.iter().map(|page| page.rotation).collect();
    assert_eq!(rotations, [90, 180, 270, 0]);
    let spec = info(fs::read(corpus.join("pdf-spec-iso32000-2008.pdf")).unwrap()).unwrap();
    assert_eq!(spec.encryption.as_deref(), Some("RC4 40-bit"));
}
