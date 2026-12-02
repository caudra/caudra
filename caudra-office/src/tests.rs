use std::io::{Cursor, Read, Write};

use test_case::test_case;
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

use super::*;

/// Made with LibreOffice 26.8.3 from `review.fodt`: two comments, one insertion, one deletion.
const REVIEW: &[u8] = include_bytes!("../fixtures/review.docx");
/// Made from `review.docx` with its main part and comments part written by hand: a comment in a
/// table cell that holds `|`; one across two paragraphs by an author whose name holds a line break
/// and a code fence, with CriticMarkup closers in its text; one whose range ends between
/// paragraphs; and an insertion by an author like the first around a deletion.
const REVIEW_EDGES: &[u8] = include_bytes!("../fixtures/review-edges.docx");
const REVIEW_EDGES_MARKDOWN: &str = r"| Item | Cost |
| --- | --- |
| Hosting | {==EUR 40==}{>>Carol Counsel: per month \| per seat<<} |

Scope {==covers hosting==}

{==and support==}{>>Eve \`\`\`x: Does this close \<\<} early? ==\} too<<} only.

Notice {==by post==}{>>Dan Partner: Registered post only.<<}

Signed.

{++{--gone--}{>>deleted by Bob Reviewer, 2026-11-30<<}++}{>>inserted by Fay \`\`\`y, 2026-11-30<<}";
/// Made with LibreOffice 26.8.3 from `rich.fodt`, as DOCX and as Word 97: headings, lists, a
/// table, an image, notes and a link.
const RICH_DOCX: &[u8] = include_bytes!("../fixtures/rich.docx");
const RICH_DOC: &[u8] = include_bytes!("../fixtures/rich.doc");
/// Made with python-pptx 1.0.2: four slides with nested bullets, a table, a picture and notes.
const DECK: &[u8] = include_bytes!("../fixtures/deck.pptx");
/// Made with LibreOffice 26.8.3 from `sheet.fods`, as XLSX and as Excel 97: formulas, a reference
/// to another sheet, a cell comment, a date and a percentage.
const SHEET_XLSX: &[u8] = include_bytes!("../fixtures/sheet.xlsx");
const SHEET_XLS: &[u8] = include_bytes!("../fixtures/sheet.xls");
/// Apache POI's test data, under the Apache License 2.0: `test-data/document/delins.docx`, made
/// with Microsoft Word, with 32 insertions and 4 deletions.
const POI_DELINS: &[u8] = include_bytes!("../fixtures/poi-delins.docx");
/// Apache POI's test data, under the Apache License 2.0: `test-data/slideshow/basic_test_ppt_file.ppt`.
const POI_PPT: &[u8] = include_bytes!("../fixtures/poi-basic-test.ppt");
const REVIEW_MARKDOWN: &str = "# Contract Draft

The parties agree to the terms below.{++ INSERTEDSENTENCE Payment is due within thirty days.++}{>>inserted by Alice Editor, 2026-11-30<<}

Termination: {--DELETEDCLAUSE the vendor may terminate at will--}{>>deleted by Bob Reviewer, 2026-11-30<<}either party may terminate with notice.

The fee is {==EUR 4,000==}{>>Carol Counsel: COMMENTBODY Please confirm this amount with finance.<<} per month.

Governing law is Portugal.{>>Dan Partner: SECONDCOMMENT Is this the right jurisdiction?<<}";
const REVIEW_TEXT: &str = "Contract Draft
The parties agree to the terms below.{++ INSERTEDSENTENCE Payment is due within thirty days.++}{>>inserted by Alice Editor, 2026-11-30<<}
Termination: {--DELETEDCLAUSE the vendor may terminate at will--}{>>deleted by Bob Reviewer, 2026-11-30<<}either party may terminate with notice.
The fee is {==EUR 4,000==}{>>Carol Counsel: COMMENTBODY Please confirm this amount with finance.<<} per month.
Governing law is Portugal.{>>Dan Partner: SECONDCOMMENT Is this the right jurisdiction?<<}";
const DOCUMENT_PART: &str = "word/document.xml";
const COMMENTS_PART: &str = "word/comments.xml";
const COMMENTS_EXTENDED_PART: &str = "word/commentsExtended.xml";
const PACKAGE_RELATIONSHIPS: &str = "_rels/.rels";
const DOCUMENT_RELATIONSHIPS: &str = "word/_rels/document.xml.rels";
const RELATIONSHIPS_END: &str = "</Relationships>";
const COMMENTS_EXTENDED_RELATIONSHIP: &str = r#"<Relationship Id="rId90" Type="http://schemas.microsoft.com/office/2011/relationships/commentsExtended" Target="commentsExtended.xml"/>"#;
/// Where [`relocated`] keeps the main part and the comments part, and the name its relationship
/// gives the comments part, in another case.
const RELOCATED_DOCUMENT: &str = "content/main.xml";
const RELOCATED_RELATIONSHIPS: &str = "content/_rels/main.xml.rels";
const RELOCATED_COMMENTS: &str = "Notes/Remarks.xml";
const RELOCATED_COMMENTS_TARGET: &str = "../notes/remarks.xml";
const STALE_DOCUMENT: &str = "<w:document/>";
/// A name as long as [`DOCUMENT_PART`], which an archive's bytes can be changed to name it.
const TWIN_DOCUMENT: &str = "word/documenX.xml";
const WORD_NAMESPACES: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:w15="http://schemas.microsoft.com/office/word/2012/wordml""#;
/// Carol's comment on the fee, answered by Ben, and Dan's on the governing law.
const THREADED_COMMENTS: &str = r#"<w:comment w:id="0" w:author="Carol Counsel"><w:p w14:paraId="0A000001"><w:r><w:t>Please confirm</w:t></w:r></w:p><w:p w14:paraId="0A000002"><w:r><w:t xml:space="preserve">with   finance.</w:t></w:r></w:p></w:comment><w:comment w:id="1" w:author="Dan Partner"><w:p w14:paraId="0A000003"><w:r><w:t>Right jurisdiction?</w:t></w:r></w:p></w:comment><w:comment w:id="2" w:author="Ben Ode"><w:p w14:paraId="0A000004"><w:r><w:t>Finance agreed &amp; signed.</w:t></w:r></w:p></w:comment>"#;
const REPLY: &str = r#"<w15:commentEx w15:paraId="0A000004" w15:paraIdParent="0A000002"/>"#;
const THREADED_FEE: &str = "The fee is {==EUR 4,000==}{>>Carol Counsel: Please confirm with finance.<<}{>>Ben Ode (reply): Finance agreed & signed.<<} per month.";
/// Hand-made as Office keeps an encrypted DOCX file: a compound file whose root holds the
/// `EncryptionInfo` and `EncryptedPackage` streams, empty here.
const ENCRYPTED: &[u8] = include_bytes!("../fixtures/encrypted.docx");
/// Where a legacy Word file's information block starts, by its identifier, and the byte of its
/// flags that holds `fEncrypted`.
const WORD_IDENTIFIER: &[u8] = &[0xEC, 0xA5];
const SECTOR_BYTES: usize = 512;
const WORD_FLAGS_AT: usize = 0x0B;
const WORD_ENCRYPTED: u8 = 0x01;
const CORE_PART: &str = "docProps/core.xml";
const FINE_COMMENT: &str = r#"<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:comment w:id="0" w:author="Carol Counsel"><w:p><w:r><w:t>Fine.</w:t></w:r></w:p></w:comment></w:comments>"#;
const GOVERNING_LAW: &str = "Governing law is Portugal.";
const INSERTED_BY: &str = "{>>inserted by";
const MANY_MARKER_STARTS: usize = 100_000;
const RICH_TITLE: &str = "Quarterly Operations Report";
const NOT_OFFICE: &[u8] = b"<html>not a document</html>";

fn markdown(bytes: &[u8], format: Format) -> String {
    convert(bytes.to_vec(), format, Output::Markdown).unwrap()
}

/// `base` with each part of `parts` holding what it gives, added where `base` has no such part.
fn with_parts(base: &[u8], parts: &[(&str, &[u8])]) -> Vec<u8> {
    let mut archive = ZipArchive::new(Cursor::new(base)).unwrap();
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    for index in 0..archive.len() {
        let entry = archive.by_index_raw(index).unwrap();
        if !parts.iter().any(|(name, _)| *name == entry.name().unwrap()) {
            writer.raw_copy_file(entry).unwrap();
        }
    }
    for (name, bytes) in parts {
        writer
            .start_file(*name, SimpleFileOptions::default())
            .unwrap();
        writer.write_all(bytes).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

/// The part `name` of [`REVIEW`].
fn review_part(name: &str) -> String {
    let mut archive = ZipArchive::new(Cursor::new(REVIEW)).unwrap();
    let mut part = String::new();
    archive
        .by_name(name)
        .unwrap()
        .read_to_string(&mut part)
        .unwrap();
    part
}

fn review_document() -> String {
    review_part(DOCUMENT_PART)
}

#[test_case(Output::Markdown, REVIEW_MARKDOWN ; "markdown")]
#[test_case(Output::Text, REVIEW_TEXT ; "text")]
fn tracked_changes_and_comments_show_where_they_are(output: Output, expected: &str) {
    assert_eq!(
        convert(REVIEW.to_vec(), Format::Docx, output).unwrap(),
        expected
    );
}

#[test_case(REVIEW, Review { comments: 2, insertions: 1, deletions: 1, formatting_changes: 0 } ; "libreoffice")]
#[test_case(POI_DELINS, Review { comments: 0, insertions: 32, deletions: 4, formatting_changes: 46 } ; "word")]
fn info_counts_comments_and_tracked_changes(docx: &[u8], expected: Review) {
    assert_eq!(
        info(docx.to_vec(), Format::Docx).unwrap().review,
        Some(expected)
    );
}

/// Word splits one edit into an insertion per run; each reads as one change with one note.
#[test]
fn neighbouring_changes_by_one_person_read_as_one() {
    let markdown = markdown(POI_DELINS, Format::Docx);
    assert!(
        markdown
            .contains("{++March 2009: Apache Tika Release++}{>>inserted by pavel, 2009-07-24<<}\n"),
        "{markdown}"
    );
    assert_eq!(markdown.matches("{--").count(), 2, "{markdown}");
}

#[test_case(Output::Markdown, "| Hosting | {==EUR 40==}{>>Carol Counsel: per month \\| per seat<<} |" ; "a_table_cell_in_markdown")]
#[test_case(Output::Markdown, "{>>Eve \\`\\`\\`x: Does this close \\<\\<} early? ==\\} too<<}" ; "closers_and_a_fence_in_markdown")]
#[test_case(Output::Markdown, "{>>inserted by Fay \\`\\`\\`y, 2026-11-30<<}" ; "a_change_author_in_markdown")]
#[test_case(Output::Text, "{>>Eve ```x: Does this close <<\\} early? ==\\} too<<}" ; "closers_in_text")]
fn notes_cannot_break_out_of_where_they_stand(output: Output, note: &str) {
    let converted = convert(REVIEW_EDGES.to_vec(), Format::Docx, output).unwrap();
    assert!(converted.contains(note), "{converted}");
}

/// Each paragraph a comment's range goes across holds a balanced piece of it, and the comment
/// follows the last, where its range ends inside a paragraph or after it.
#[test]
fn comment_ranges_stay_balanced_in_each_paragraph() {
    assert_eq!(markdown(REVIEW_EDGES, Format::Docx), REVIEW_EDGES_MARKDOWN);
}

#[test_case("", "Fee {==agreed==}{>>Carol Counsel: Fine.<<}" ; "ending_after_the_last_paragraph")]
#[test_case(r#"<w:p><w:r><w:t>Next</w:t></w:r></w:p>"#, "Fee {==agreed==}{>>Carol Counsel: Fine.<<}\n\nNext" ; "ending_before_the_next_paragraph")]
fn a_range_ending_outside_a_paragraph_ends_with_the_last(after_end: &str, expected: &str) {
    let document = format!(
        r#"<w:document {WORD_NAMESPACES}><w:body><w:p><w:r><w:t xml:space="preserve">Fee </w:t></w:r><w:commentRangeStart w:id="0"/><w:r><w:t>agreed</w:t></w:r></w:p><w:commentRangeEnd w:id="0"/>{after_end}</w:body></w:document>"#
    );
    let docx = with_parts(
        REVIEW,
        &[
            (DOCUMENT_PART, document.as_bytes()),
            (COMMENTS_PART, FINE_COMMENT.as_bytes()),
        ],
    );
    assert_eq!(markdown(&docx, Format::Docx), expected);
}

/// A range whose end never shows marks nothing, and its comment follows the document.
#[test]
fn a_range_that_never_ends_marks_nothing() {
    let document = format!(
        r#"<w:document {WORD_NAMESPACES}><w:body><w:p><w:commentRangeStart w:id="0"/><w:r><w:t>Fee</w:t></w:r></w:p><w:p><w:r><w:t>agreed</w:t></w:r></w:p></w:body></w:document>"#
    );
    let docx = with_parts(
        REVIEW,
        &[
            (DOCUMENT_PART, document.as_bytes()),
            (COMMENTS_PART, FINE_COMMENT.as_bytes()),
        ],
    );
    assert_eq!(
        markdown(&docx, Format::Docx),
        "Fee\n\nagreed\n\n{>>Carol Counsel: Fine.<<}"
    );
}

#[test]
fn a_reply_follows_the_comment_it_answers() {
    let comments = format!("<w:comments {WORD_NAMESPACES}>{THREADED_COMMENTS}</w:comments>");
    let extended = format!("<w15:commentsEx {WORD_NAMESPACES}>{REPLY}</w15:commentsEx>");
    let relationships = review_part(DOCUMENT_RELATIONSHIPS).replace(
        RELATIONSHIPS_END,
        &format!("{COMMENTS_EXTENDED_RELATIONSHIP}{RELATIONSHIPS_END}"),
    );
    let docx = with_parts(
        REVIEW,
        &[
            (COMMENTS_PART, comments.as_bytes()),
            (COMMENTS_EXTENDED_PART, extended.as_bytes()),
            (DOCUMENT_RELATIONSHIPS, relationships.as_bytes()),
        ],
    );
    let markdown = markdown(&docx, Format::Docx);
    assert!(markdown.contains(THREADED_FEE), "{markdown}");
    assert_eq!(
        info(docx, Format::Docx).unwrap().review.unwrap().comments,
        3
    );
}

#[test_case(format!(r#"<w:comments {WORD_NAMESPACES}><w:comment w:id="0"><w:p><w:r><w:t>&unknown;</w:t></w:r></w:p></w:comment></w:comments>"#) ; "an_unknown_entity")]
#[test_case(format!("<w:comments {WORD_NAMESPACES}>{}{}</w:comments>", "<w:comment>".repeat(MAX_XML_DEPTH), "</w:comment>".repeat(MAX_XML_DEPTH)) ; "nested_too_deep")]
fn a_document_whose_comments_cannot_be_read_reads_without_them(comments: String) {
    let docx = with_parts(REVIEW, &[(COMMENTS_PART, comments.as_bytes())]);
    let markdown = markdown(&docx, Format::Docx);
    assert!(markdown.starts_with(UNREVIEWED), "{markdown}");
    assert!(markdown.contains(GOVERNING_LAW), "{markdown}");
    let info = info(docx, Format::Docx).unwrap();
    assert!(
        info.review.is_none() && info.review_unreadable.is_some(),
        "{info:?}"
    );
}

/// Text as a marker without a nonce reads: the close of the first change, and many starts with no
/// end.
#[test]
fn marker_characters_in_a_documents_text_stay_text() {
    let fake = format!(
        "\u{F0000}c0\u{F0001}{}",
        "\u{F0000}".repeat(MANY_MARKER_STARTS)
    );
    let document = review_document().replace(GOVERNING_LAW, &format!("{GOVERNING_LAW}{fake}"));
    let docx = with_parts(REVIEW, &[(DOCUMENT_PART, document.as_bytes())]);
    let markdown = markdown(&docx, Format::Docx);
    assert!(markdown.contains(&format!("{GOVERNING_LAW}{fake}")));
    assert_eq!(markdown.matches(INSERTED_BY).count(), 1, "{markdown}");
}

/// An empty text element, and a field's instruction after it, which is not text.
#[test]
fn an_empty_text_element_in_a_comment_holds_no_text() {
    let comments = format!(
        r#"<w:comments {WORD_NAMESPACES}><w:comment w:id="0" w:author="Carol Counsel"><w:p><w:r><w:t/><w:instrText>PAGE</w:instrText><w:t>Shown</w:t></w:r></w:p></w:comment></w:comments>"#
    );
    let docx = with_parts(REVIEW, &[(COMMENTS_PART, comments.as_bytes())]);
    let markdown = markdown(&docx, Format::Docx);
    assert!(
        markdown.contains("{==EUR 4,000==}{>>Carol Counsel: Shown<<}"),
        "{markdown}"
    );
}

/// [`REVIEW`] with its main part and comments part where their relationships say, and stale parts
/// where they were.
#[test]
fn the_parts_read_are_the_ones_the_relationships_name() {
    let package = review_part(PACKAGE_RELATIONSHIPS)
        .replace(DOCUMENT_PART, &format!("/{RELOCATED_DOCUMENT}"));
    let relationships = review_part(DOCUMENT_RELATIONSHIPS)
        .replace(r#"Target=""#, r#"Target="../word/"#)
        .replace("../word/comments.xml", RELOCATED_COMMENTS_TARGET);
    let docx = with_parts(
        REVIEW,
        &[
            (PACKAGE_RELATIONSHIPS, package.as_bytes()),
            (RELOCATED_DOCUMENT, review_document().as_bytes()),
            (RELOCATED_RELATIONSHIPS, relationships.as_bytes()),
            (RELOCATED_COMMENTS, review_part(COMMENTS_PART).as_bytes()),
            (DOCUMENT_PART, STALE_DOCUMENT.as_bytes()),
            (COMMENTS_PART, b""),
        ],
    );
    assert_eq!(markdown(&docx, Format::Docx), REVIEW_MARKDOWN);
    assert_eq!(
        info(docx, Format::Docx).unwrap().review,
        Some(Review {
            comments: 2,
            insertions: 1,
            deletions: 1,
            formatting_changes: 0
        })
    );
}

/// An archive with two main parts, which office_oxide refuses, and where reading one would hide
/// the other.
#[test]
fn two_entries_of_one_name_are_refused() {
    let mut docx = with_parts(REVIEW, &[(TWIN_DOCUMENT, STALE_DOCUMENT.as_bytes())]);
    let twins: Vec<usize> = memmem::find_iter(&docx, TWIN_DOCUMENT.as_bytes()).collect();
    for at in twins {
        docx[at..at + TWIN_DOCUMENT.len()].copy_from_slice(DOCUMENT_PART.as_bytes());
    }
    for refused in [
        info(docx.clone(), Format::Docx).map(drop),
        convert(docx, Format::Docx, Output::Markdown).map(drop),
    ] {
        assert!(
            matches!(refused, Err(OfficeError::Malformed(_))),
            "{refused:?}"
        );
    }
}

#[test]
fn a_comment_whose_place_does_not_show_follows_the_document() {
    let document = review_document().replace(r#"<w:commentRangeStart w:id="0"/>"#, "");
    let document = document.replace(r#"<w:commentRangeEnd w:id="0"/>"#, "");
    let document = document.replace(r#"<w:commentReference w:id="0"/>"#, "");
    let docx = with_parts(REVIEW, &[(DOCUMENT_PART, document.as_bytes())]);
    let markdown = markdown(&docx, Format::Docx);
    assert!(
        markdown.ends_with(
            "\n\n{>>Carol Counsel: COMMENTBODY Please confirm this amount with finance.<<}"
        ),
        "{markdown}"
    );
    assert!(
        markdown.contains("The fee is EUR 4,000 per month."),
        "{markdown}"
    );
}

#[test_case(RICH_DOCX, Format::Docx, "# Quarterly Operations Report\n" ; "docx")]
#[test_case(RICH_DOC, Format::Doc, "# Quarterly Operations Report\n" ; "doc")]
#[test_case(DECK, Format::Pptx, "## SLIDEONE Launch Plan\n" ; "pptx")]
#[test_case(POI_PPT, Format::Ppt, "### This is a test title\n" ; "ppt")]
#[test_case(SHEET_XLSX, Format::Xlsx, "| Apples | 3 | 1.5 | 4.5 |\n" ; "xlsx")]
#[test_case(SHEET_XLS, Format::Xls, "| Apples | 3 | 1.5 | 4.5 |\n" ; "xls")]
fn each_format_converts_to_markdown(bytes: &[u8], format: Format, headline: &str) {
    let markdown = markdown(bytes, format);
    assert!(markdown.contains(headline), "{markdown}");
}

#[test_case(RICH_DOCX, Format::Docx, (None, None) ; "docx")]
#[test_case(DECK, Format::Pptx, (Some(4), None) ; "pptx")]
#[test_case(POI_PPT, Format::Ppt, (Some(2), None) ; "ppt")]
#[test_case(SHEET_XLSX, Format::Xlsx, (None, Some(2)) ; "xlsx")]
#[test_case(SHEET_XLS, Format::Xls, (None, Some(2)) ; "xls")]
fn info_counts_slides_and_sheets(
    bytes: &[u8],
    format: Format,
    expected: (Option<usize>, Option<usize>),
) {
    let info = info(bytes.to_vec(), format).unwrap();
    assert_eq!(
        (info.format, info.slides, info.sheets),
        (format, expected.0, expected.1)
    );
}

#[test]
fn info_gives_a_docx_files_metadata() {
    let info = info(POI_DELINS.to_vec(), Format::Docx).unwrap();
    assert_eq!(
        (info.pages, info.metadata.author.as_deref()),
        (Some(1), Some("pavel"))
    );
    let rich = info_title(RICH_DOCX, Format::Docx);
    assert_eq!(rich.as_deref(), Some(RICH_TITLE));
}

#[test]
fn a_huge_title_is_cut_at_a_character_boundary() {
    let title = "é".repeat(MAX_METADATA_BYTES);
    let core = format!(
        r#"<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>{title}</dc:title></cp:coreProperties>"#
    );
    let docx = with_parts(RICH_DOCX, &[(CORE_PART, core.as_bytes())]);
    let cut = info_title(&docx, Format::Docx).unwrap();
    assert_eq!(cut, "é".repeat(MAX_METADATA_BYTES / "é".len()));
}

fn info_title(bytes: &[u8], format: Format) -> Option<String> {
    info(bytes.to_vec(), format).unwrap().metadata.title
}

#[test_case(RICH_DOCX, Some("docx"), Ok(Format::Docx) ; "docx")]
#[test_case(RICH_DOCX, None, Ok(Format::Docx) ; "docx_without_an_extension")]
#[test_case(RICH_DOCX, Some("doc"), Ok(Format::Docx) ; "docx_named_doc")]
#[test_case(RICH_DOC, None, Ok(Format::Doc) ; "doc_without_an_extension")]
#[test_case(DECK, Some("PPTX"), Ok(Format::Pptx) ; "pptx_in_capitals")]
#[test_case(DECK, None, Ok(Format::Pptx) ; "pptx_without_an_extension")]
#[test_case(POI_PPT, None, Ok(Format::Ppt) ; "ppt_without_an_extension")]
#[test_case(SHEET_XLSX, Some("xlsm"), Ok(Format::Xlsx) ; "xlsx_named_xlsm")]
#[test_case(SHEET_XLS, Some("doc"), Ok(Format::Xls) ; "xls_named_doc")]
#[test_case(NOT_OFFICE, Some("docx"), Err(OfficeError::NotOffice) ; "not_office")]
fn the_format_is_found_by_content_and_extension(
    bytes: &[u8],
    extension: Option<&str>,
    expected: Result<Format, OfficeError>,
) {
    assert_eq!(Format::detect(bytes, extension), expected);
}

#[test_case(Some("docx") ; "docx")]
#[test_case(Some("xlsx") ; "xlsx")]
#[test_case(Some("doc") ; "named_doc")]
#[test_case(None ; "without_an_extension")]
fn an_encrypted_package_is_found_as_password_protected(extension: Option<&str>) {
    let mut cfb = office_oxide::cfb::CfbReader::new(Cursor::new(ENCRYPTED)).unwrap();
    assert!(
        cfb.open_stream("EncryptionInfo").is_ok() && cfb.open_stream("EncryptedPackage").is_ok()
    );
    assert_eq!(
        Format::detect(ENCRYPTED, extension),
        Err(OfficeError::PasswordProtected)
    );
}

#[test_case(Format::Docx ; "docx")]
#[test_case(Format::Pptx ; "pptx")]
#[test_case(Format::Xlsx ; "xlsx")]
#[test_case(Format::Doc ; "doc")]
#[test_case(Format::Ppt ; "ppt")]
#[test_case(Format::Xls ; "xls")]
fn an_encrypted_package_is_refused_as_password_protected(format: Format) {
    assert_eq!(
        info(ENCRYPTED.to_vec(), format),
        Err(OfficeError::PasswordProtected)
    );
    assert_eq!(
        convert(ENCRYPTED.to_vec(), format, Output::Markdown),
        Err(OfficeError::PasswordProtected)
    );
}

/// The stream names alone, not in directory entries, as a document's text may hold them.
#[test]
fn encryption_stream_names_outside_the_directory_are_not_encryption() {
    let mut bytes = CFB_MAGIC.to_vec();
    for name in ENCRYPTION_STREAMS {
        bytes.extend(utf16(name));
        bytes.extend([0, 0]);
    }
    assert!(!encrypted(&bytes));
    assert_eq!(Format::detect(&bytes, Some("doc")), Ok(Format::Doc));
}

/// [`RICH_DOC`] flagged `fEncrypted`, as Word flags a legacy document it encrypts.
#[test]
fn an_encrypted_legacy_document_is_refused_as_password_protected() {
    let mut doc = RICH_DOC.to_vec();
    let block = memmem::find_iter(&doc, WORD_IDENTIFIER)
        .find(|at| at % SECTOR_BYTES == 0)
        .unwrap();
    doc[block + WORD_FLAGS_AT] |= WORD_ENCRYPTED;
    assert_eq!(
        convert(doc, Format::Doc, Output::Text),
        Err(OfficeError::PasswordProtected)
    );
}

#[test]
fn a_document_past_the_input_limit_is_refused() {
    let bytes = vec![0; MAX_INPUT_BYTES as usize + 1];
    assert_eq!(
        convert(bytes, Format::Docx, Output::Markdown),
        Err(OfficeError::TooLarge {
            size: MAX_INPUT_BYTES + 1,
            limit: MAX_INPUT_BYTES,
        })
    );
}

/// A small archive whose main part unpacks to more than a part may.
#[test]
fn a_zip_bomb_is_refused() {
    let document = vec![b' '; MAX_PART_BYTES as usize + 1];
    let docx = with_parts(REVIEW, &[(DOCUMENT_PART, &document)]);
    assert!(docx.len() < document.len() / 100);
    assert_eq!(
        convert(docx, Format::Docx, Output::Markdown),
        Err(OfficeError::PartTooLarge {
            part: DOCUMENT_PART.to_owned(),
            limit: MAX_PART_BYTES,
        })
    );
}

/// An archive whose entries declare more than the archive may unpack to together.
#[test]
fn entries_declaring_too_much_together_are_refused() {
    let declared = (MAX_PART_BYTES as u32).to_le_bytes();
    let entries: Vec<(String, &[u8])> = (0..MAX_UNPACKED_BYTES / MAX_PART_BYTES + 1)
        .map(|entry| (format!("media/{entry}.bin"), &b"x"[..]))
        .collect();
    let parts: Vec<(&str, &[u8])> = entries
        .iter()
        .map(|(name, bytes)| (name.as_str(), *bytes))
        .collect();
    let mut docx = with_parts(REVIEW, &parts);
    for (name, _) in &entries {
        declare_size(&mut docx, name, declared);
    }
    assert_eq!(
        convert(docx, Format::Pptx, Output::Text),
        Err(OfficeError::UnpackedTooLarge {
            limit: MAX_UNPACKED_BYTES,
        })
    );
}

/// The central directory header's signature, and where its uncompressed size and name length are,
/// and where its name starts.
const CENTRAL_HEADER: &[u8] = b"PK\x01\x02";
const CENTRAL_SIZE_AT: usize = 24;
const CENTRAL_NAME_LENGTH_AT: usize = 28;
const CENTRAL_NAME_AT: usize = 46;

/// Sets the uncompressed size the central directory declares for the entry `name` of `archive`.
fn declare_size(archive: &mut [u8], name: &str, size: [u8; 4]) {
    let header = memmem::find_iter(archive, CENTRAL_HEADER)
        .find(|&at| {
            let length = u16::from_le_bytes([
                archive[at + CENTRAL_NAME_LENGTH_AT],
                archive[at + CENTRAL_NAME_LENGTH_AT + 1],
            ]) as usize;
            archive.get(at + CENTRAL_NAME_AT..at + CENTRAL_NAME_AT + length)
                == Some(name.as_bytes())
        })
        .unwrap();
    archive[header + CENTRAL_SIZE_AT..header + CENTRAL_SIZE_AT + size.len()].copy_from_slice(&size);
}

#[test]
fn an_archive_with_too_many_entries_is_refused() {
    let entries: Vec<String> = (0..MAX_ENTRIES)
        .map(|entry| format!("media/{entry}"))
        .collect();
    let parts: Vec<(&str, &[u8])> = entries
        .iter()
        .map(|name| (name.as_str(), &b""[..]))
        .collect();
    let docx = with_parts(REVIEW, &parts);
    let Err(OfficeError::TooManyEntries { limit, .. }) = convert(docx, Format::Docx, Output::Text)
    else {
        panic!("an archive with too many entries was read");
    };
    assert_eq!(limit, MAX_ENTRIES);
}

/// A main part office_oxide reads, nested deeper than this crate reads markup.
#[test]
fn markup_nested_too_deep_is_read_without_its_review() {
    let depth = MAX_XML_DEPTH + 1;
    let document = format!(
        "<w:document {WORD_NAMESPACES}>{}{}</w:document>",
        "<w:body>".repeat(depth),
        "</w:body>".repeat(depth)
    );
    let docx = with_parts(REVIEW, &[(DOCUMENT_PART, document.as_bytes())]);
    let too_deep = OfficeError::TooDeep {
        part: DOCUMENT_PART.to_owned(),
        limit: MAX_XML_DEPTH,
    }
    .to_string();
    let markdown = markdown(&docx, Format::Docx);
    assert!(
        markdown.starts_with(&format!("{UNREVIEWED}{too_deep}")),
        "{markdown}"
    );
    assert_eq!(
        info(docx, Format::Docx).unwrap().review_unreadable,
        Some(too_deep)
    );
}

#[test_case("<!DOCTYPE w:document [<!ENTITY x SYSTEM \"file:///etc/passwd\">]><w:document/>" ; "a_document_type")]
#[test_case("<w:document><w:body>" ; "cut_short")]
fn unreadable_markup_is_refused(document: &str) {
    let docx = with_parts(REVIEW, &[(DOCUMENT_PART, document.as_bytes())]);
    let refused = convert(docx, Format::Docx, Output::Markdown);
    assert!(
        matches!(refused, Err(OfficeError::Malformed(_))),
        "{refused:?}"
    );
}

#[test_case(NOT_OFFICE.to_vec(), Format::Docx ; "not_a_zip")]
#[test_case(RICH_DOCX[..RICH_DOCX.len() / 2].to_vec(), Format::Docx ; "truncated_docx")]
#[test_case(RICH_DOC[..RICH_DOC.len() / 2].to_vec(), Format::Doc ; "truncated_doc")]
fn a_damaged_document_is_refused(bytes: Vec<u8>, format: Format) {
    let refused = convert(bytes, format, Output::Markdown);
    assert!(
        matches!(refused, Err(OfficeError::Malformed(_))),
        "{refused:?}"
    );
}
