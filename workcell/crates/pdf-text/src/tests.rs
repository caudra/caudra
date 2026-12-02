use test_case::test_case;

use super::*;

const PAGE_WIDTH: f64 = 612.0;
const PAGE_HEIGHT: f64 = 792.0;
const FONT_SIZE: f64 = 12.0;
const TOLERANCE: f64 = 0.5;
/// Past the catalog, short of the page tree.
const CUT_AT: usize = 60;
const TWO_COLUMNS: &str = "BT /F1 12 Tf 72 700 Td (Left one) Tj 0 -14 Td (Left two) Tj ET \
     BT /F1 12 Tf 320 700 Td (Right one) Tj 0 -14 Td (Right two) Tj ET";
const HYPHENATED: &str = "BT /F1 12 Tf 72 700 Td (an exam-) Tj 0 -14 Td (ple of it) Tj ET";
const AT_72_700: &str = "BT /F1 12 Tf 72 700 Td (Hello) Tj ET";
const USER_UNIT: f64 = 2.0;
/// Characters a line of a page drawn past its character limit holds: as many as fit across it.
const CROWDED_LINE_CHARS: usize = 1_000;
/// More than the last 8 KiB a trailer is looked for in.
const PADDING: usize = 16 * 1024;

/// A PDF whose pages draw `contents` in Helvetica, each turned by `rotate` degrees.
fn pdf(contents: &[&str], rotate: u32) -> Vec<u8> {
    pdf_with(contents, &format!("/Rotate {rotate}"))
}

/// A PDF whose pages draw `contents` in Helvetica, each page's dictionary holding `entries`.
fn pdf_with(contents: &[&str], entries: &str) -> Vec<u8> {
    let page_ids: Vec<usize> = (0..contents.len()).map(|index| 4 + 2 * index).collect();
    let kids = page_ids
        .iter()
        .map(|id| format!("{id} 0 R"))
        .collect::<Vec<_>>()
        .join(" ");
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        format!(
            "<< /Type /Pages /Kids [{kids}] /Count {} >>",
            contents.len()
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
    ];
    for (content, id) in contents.iter().zip(&page_ids) {
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {PAGE_WIDTH} {PAGE_HEIGHT}] {entries} /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>",
            id + 1
        ));
        objects.push(format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ));
    }
    let mut bytes = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(bytes.len());
        bytes.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", index + 1).as_bytes());
    }
    let xref = bytes.len();
    bytes.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for offset in offsets {
        bytes.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    bytes.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    bytes
}

fn first_page(bytes: Vec<u8>) -> PageText {
    let pdf = open(bytes).unwrap();
    page_text(&pdf.pages()[0], &InterpreterCache::new(), &settings())
}

#[test_case(TWO_COLUMNS, "Left one\nLeft two\nRight one\nRight two" ; "two_columns_in_drawing_order")]
#[test_case(HYPHENATED, "an example of it" ; "a_hyphenated_word_joins")]
fn a_page_reads_in_drawing_order(content: &str, expected: &str) {
    assert_eq!(first_page(pdf(&[content], 0)).text(), expected);
}

#[test]
fn a_run_is_placed_from_the_top_left_corner() {
    let text = first_page(pdf(&[AT_72_700], 0));
    let run = &text.lines[0].runs[0];
    assert_eq!(run.text, "Hello");
    assert!((run.x - 72.0).abs() < TOLERANCE, "{run:?}");
    let top = PAGE_HEIGHT - 700.0 - 0.75 * FONT_SIZE;
    assert!((run.y - top).abs() < TOLERANCE, "{run:?}");
    assert!((run.h - FONT_SIZE).abs() < TOLERANCE, "{run:?}");
    assert!((run.font_size - FONT_SIZE).abs() < TOLERANCE, "{run:?}");
    assert!(run.font.is_some());
    assert_eq!(text.visible_chars, "Hello".len());
}

#[test]
fn a_run_on_a_rotated_page_stays_on_the_page_as_displayed() {
    let text = first_page(pdf(&[AT_72_700], 90));
    let run = &text.lines[0].runs[0];
    assert_eq!(run.text, "Hello");
    assert!(run.h > run.w, "{run:?}");
    assert!(run.x >= 0.0 && run.x + run.w <= PAGE_HEIGHT, "{run:?}");
    assert!(run.y >= 0.0 && run.y + run.h <= PAGE_WIDTH, "{run:?}");
}

#[test]
fn pages_are_separated_and_the_text_stops_at_its_bound() {
    let pdf = open(pdf(&[AT_72_700, AT_72_700], 0)).unwrap();
    assert_eq!(
        document_text(&pdf, usize::MAX),
        (format!("Hello{PAGE_SEPARATOR}Hello"), false)
    );
    assert_eq!(document_text(&pdf, 3), ("Hel".to_owned(), true));
}

#[test]
fn a_run_is_scaled_by_the_page_s_user_unit() {
    let text = first_page(pdf_with(&[AT_72_700], &format!("/UserUnit {USER_UNIT}")));
    let run = &text.lines[0].runs[0];
    assert!((run.x - 72.0 * USER_UNIT).abs() < TOLERANCE, "{run:?}");
    assert!(
        (run.font_size - FONT_SIZE * USER_UNIT).abs() < TOLERANCE,
        "{run:?}"
    );
}

#[test]
fn a_page_past_its_character_limit_counts_as_text_left_out() {
    let line = format!("({}) '", "a".repeat(CROWDED_LINE_CHARS));
    let lines = vec![line; MAX_PAGE_CHARS / CROWDED_LINE_CHARS + 1].join(" ");
    let crowded = format!("BT /F1 0.6 Tf 0.6 TL 0 790 Td {lines} ET");
    let pdf = open(pdf(&[&crowded], 0)).unwrap();
    assert!(document_text(&pdf, usize::MAX).1);
}

#[test]
fn a_pdf_that_ends_in_padding_opens() {
    let mut bytes = pdf(&[AT_72_700], 0);
    bytes.extend(std::iter::repeat_n(b'\0', PADDING));
    assert_eq!(first_page(bytes).text(), "Hello");
}

#[test]
fn a_file_that_is_not_a_pdf_is_refused() {
    assert_eq!(
        open(b"<html>blocked</html>".to_vec()).err(),
        Some(OpenError::NotPdf)
    );
}

#[test]
fn a_cut_off_pdf_is_refused_as_truncated() {
    let mut bytes = pdf(&[TWO_COLUMNS], 0);
    bytes.truncate(CUT_AT);
    assert_eq!(open(bytes).err(), Some(OpenError::Truncated));
}

#[test_case("abc", "abc" ; "latin_stays")]
#[test_case("םולש", "שלום" ; "hebrew_turns")]
#[test_case("2024.06.24 ךיראת", "תאריך 2024.06.24" ; "a_date_keeps_its_direction")]
fn a_right_to_left_line_reads_in_logical_order(visual: &str, logical: &str) {
    let units: Vec<String> = visual.chars().map(String::from).collect();
    let units: Vec<&str> = units.iter().map(String::as_str).collect();
    assert_eq!(layout::reorder_rtl(&units), logical);
}

#[test]
fn a_ligature_or_a_marked_letter_keeps_its_order_in_a_right_to_left_line() {
    assert_eq!(
        layout::reorder_rtl(&["\u{0628}", "\u{0644}\u{0627}", "\u{0631}\u{064B}"]),
        "\u{0631}\u{064B}\u{0644}\u{0627}\u{0628}"
    );
}

#[test_case('\u{FB01}', "fi" ; "fi")]
#[test_case('\u{FB03}', "ffi" ; "ffi")]
#[test_case('a', "a" ; "plain")]
fn a_ligature_reads_as_its_letters(ligature: char, letters: &str) {
    assert_eq!(layout::expand_ligature(ligature), letters);
}
