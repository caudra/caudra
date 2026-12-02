//! How `file_read` reads Office documents and PDFs: in the Office engine's and the PDF engine's
//! child processes, under their time and memory limits, as Markdown the model reads but cannot
//! write back.

use std::fmt::Write;

use caudra_agent::code::office::engine::{
    Engine as OfficeEngine, OfficeEngineError, Place as OfficePlace,
};
use caudra_agent::code::pdf::engine::{Engine as PdfEngine, PdfEngineError, Place as PdfPlace};
use caudra_office::{Format, OfficeError, Output};
use caudra_pdf::{PdfError, TextOptions, TextPages};
use workcell::files::{
    DocumentConverter, DocumentExtractionError, DocumentExtractor, DocumentKind,
};

const OFFICE_HINT: &str = "The `code` tool's `sheet` module edits `.xlsx` workbooks. Word and PowerPoint files cannot be changed here, and the `docs` module converts them to Markdown or PDF.";
const PDF_HINT: &str = "Use the `code` tool's `pdf` module to work with its pages.";
/// The most PDF text one read converts; the pages past it are left out with a note.
const MAX_PDF_TEXT_BYTES: usize = 32 * 1024 * 1024;
const MEBIBYTE: usize = 1024 * 1024;

/// Converts with the engines this process runs jobs in, [`OfficeEngine::current`] and
/// [`PdfEngine::current`].
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct EngineDocumentExtractor;

impl DocumentExtractor for EngineDocumentExtractor {
    fn max_input_bytes(&self) -> usize {
        usize::try_from(caudra_office::MAX_INPUT_BYTES.max(caudra_pdf::MAX_INPUT_BYTES))
            .unwrap_or(usize::MAX)
    }

    fn converter(
        &self,
        kind: DocumentKind,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Box<dyn DocumentConverter>, DocumentExtractionError> {
        Ok(match kind {
            DocumentKind::Office => Box::new(OfficeConverter(
                OfficeEngine::current()
                    .place(cancelled)
                    .map_err(office_error)?,
            )),
            DocumentKind::Pdf => Box::new(PdfConverter(
                PdfEngine::current().place(cancelled).map_err(pdf_error)?,
            )),
        })
    }

    fn edit_hint(&self, kind: DocumentKind) -> Option<String> {
        Some(
            match kind {
                DocumentKind::Office => OFFICE_HINT,
                DocumentKind::Pdf => PDF_HINT,
            }
            .to_owned(),
        )
    }
}

/// Converts in the Office engine's place it holds.
struct OfficeConverter(OfficePlace);

impl DocumentConverter for OfficeConverter {
    /// The format comes from the file's contents, so an encrypted DOCX, PPTX or XLSX file, a
    /// compound file whatever its extension, is refused as protected by a password.
    fn extract(
        &self,
        extension: &str,
        bytes: &[u8],
        cancelled: &dyn Fn() -> bool,
    ) -> Result<String, DocumentExtractionError> {
        let format = Format::detect(bytes, Some(extension))
            .map_err(|error| office_error(OfficeEngineError::Office(error)))?;
        self.0
            .convert(bytes, format, Output::Markdown, cancelled)
            .map_err(office_error)
    }
}

/// Converts in the PDF engine's place it holds.
struct PdfConverter(PdfPlace);

impl DocumentConverter for PdfConverter {
    fn extract(
        &self,
        _extension: &str,
        bytes: &[u8],
        cancelled: &dyn Fn() -> bool,
    ) -> Result<String, DocumentExtractionError> {
        let options = TextOptions {
            budget: Some(MAX_PDF_TEXT_BYTES),
            ..TextOptions::default()
        };
        let read = self.0.text(bytes, options, cancelled).map_err(pdf_error)?;
        Ok(pages_markdown(&read))
    }
}

/// Each page under a heading that names it, then a note naming the page the text stops before.
fn pages_markdown(read: &TextPages) -> String {
    let mut markdown = String::new();
    for page in &read.pages {
        if !markdown.is_empty() {
            markdown.push_str("\n\n");
        }
        let _ = write!(
            markdown,
            "## Page {}\n\n{}",
            page.page,
            page.text.trim_end()
        );
    }
    if let Some(page) = read.stopped_before {
        let _ = write!(
            markdown,
            "\n\n[Pages {page} onward are left out. One read converts at most {} MiB of a PDF's text. {PDF_HINT}]",
            MAX_PDF_TEXT_BYTES / MEBIBYTE
        );
    }
    markdown
}

fn office_error(error: OfficeEngineError) -> DocumentExtractionError {
    let message = error.to_string();
    match error {
        OfficeEngineError::Office(OfficeError::PasswordProtected) => {
            DocumentExtractionError::PasswordProtected
        }
        OfficeEngineError::Office(
            OfficeError::TooLarge { .. }
            | OfficeError::TooManyEntries { .. }
            | OfficeError::PartTooLarge { .. }
            | OfficeError::UnpackedTooLarge { .. }
            | OfficeError::OutputTooLarge { .. },
        )
        | OfficeEngineError::TooLarge { .. } => DocumentExtractionError::TooLarge(message),
        OfficeEngineError::Office(
            OfficeError::NotOffice | OfficeError::Malformed(_) | OfficeError::TooDeep { .. },
        ) => DocumentExtractionError::Invalid(message),
        OfficeEngineError::TimeLimit(_)
        | OfficeEngineError::MemoryLimit(_)
        | OfficeEngineError::StackOverflow => DocumentExtractionError::Limit(message),
        OfficeEngineError::Cancelled => DocumentExtractionError::Cancelled,
        OfficeEngineError::EngineFailed(_)
        | OfficeEngineError::Busy
        | OfficeEngineError::Restart => DocumentExtractionError::Failed(message),
    }
}

fn pdf_error(error: PdfEngineError) -> DocumentExtractionError {
    let message = error.to_string();
    match error {
        PdfEngineError::Pdf(PdfError::PasswordProtected) => {
            DocumentExtractionError::PasswordProtected
        }
        PdfEngineError::Pdf(
            PdfError::TooLarge { .. }
            | PdfError::TooManyPages { .. }
            | PdfError::TooMuchText { .. }
            | PdfError::OutputTooLarge { .. },
        )
        | PdfEngineError::TooLarge { .. } => DocumentExtractionError::TooLarge(message),
        PdfEngineError::Pdf(
            PdfError::NotPdf
            | PdfError::Truncated
            | PdfError::Malformed
            | PdfError::UnsupportedEncryption,
        ) => DocumentExtractionError::Invalid(message),
        PdfEngineError::TimeLimit(_)
        | PdfEngineError::MemoryLimit(_)
        | PdfEngineError::StackOverflow => DocumentExtractionError::Limit(message),
        PdfEngineError::Cancelled => DocumentExtractionError::Cancelled,
        PdfEngineError::Pdf(_)
        | PdfEngineError::EngineFailed(_)
        | PdfEngineError::Busy
        | PdfEngineError::Restart => DocumentExtractionError::Failed(message),
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::{Duration, SystemTime};

    use caudra_agent::cancel::CancelToken;
    use caudra_agent::tools::ToolExecResult;
    use caudra_agent::types::ToolOutput;
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use test_case::test_case;
    use workcell::files::{CONVERTED_READ_NOTICE, DocumentExtractionError};

    use super::{OFFICE_HINT, PDF_HINT};
    use crate::tests::{context, host_and_registry};

    const REVIEW: &str = "caudra-office/fixtures/review.docx";
    const INSERTION: &str = "{++ INSERTEDSENTENCE Payment is due within thirty days.++}";
    const DELETION: &str = "{--DELETEDCLAUSE the vendor may terminate at will--}";
    const COMMENT: &str =
        "{>>Carol Counsel: COMMENTBODY Please confirm this amount with finance.<<}";
    const PDF: &str = "caudra-pdf/fixtures/multilingual-two-column.pdf";
    const ENCRYPTED_PDF: &str = "caudra-pdf/fixtures/encrypted-password.pdf";
    const ENCRYPTED_DOCX: &str = "caudra-office/fixtures/encrypted.docx";
    const FIRST_PAGE: &str = "## Page 1\n";
    const READ_ONLY: &str = "read-only here";
    const NAMED_AS_DOCUMENT: &str = "has the extension of";
    const PLAIN: &str = "plain text\n";

    fn fixture(relative: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join(relative)
    }

    /// Copies `relative` into `root` and runs `tool` with `input` there, its engines in this
    /// process.
    fn run(root: &TempDir, relative: &str, tool: &str, input: Value) -> (ToolExecResult, PathBuf) {
        caudra_agent::engine::run_in_process();
        let source = fixture(relative);
        let path = root.path().join(source.file_name().unwrap());
        std::fs::copy(&source, &path).unwrap();
        let (_host, registry) = host_and_registry(root.path());
        let ctx = context(root.path(), Arc::clone(&registry), CancelToken::none());
        let invocation = registry.get(tool).unwrap().tool.parse(&input).unwrap();
        smol::block_on(invocation.preflight(&ctx)).unwrap();
        let result = smol::block_on(invocation.execute(&ctx));
        let moved = SystemTime::now() + Duration::from_secs(10);
        if path.exists() {
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(moved)
                .unwrap();
        }
        assert!(
            ctx.file_tracker.check_before_edit(&path).is_ok(),
            "a converted read never counts as reading the file"
        );
        (result, path)
    }

    fn read(relative: &str, input: Value) -> (ToolExecResult, String) {
        let root = TempDir::new().unwrap();
        let name = Path::new(relative).file_name().unwrap().to_str().unwrap();
        let mut input = input;
        input["filePath"] = json!(name);
        let (result, _) = run(&root, relative, "file_read", input);
        assert!(!result.is_error, "{:?}", result.output.err());
        let model = result
            .model_output
            .clone()
            .expect("a converted read words its own body");
        (result, model)
    }

    #[test]
    fn a_docx_reads_with_its_tracked_changes_and_comments_in_place() {
        let (_, model) = read(REVIEW, json!({}));
        assert!(
            model.starts_with(&format!(
                "{CONVERTED_READ_NOTICE} {OFFICE_HINT}\n\n1: # Contract Draft"
            )),
            "{model}"
        );
        for markup in [INSERTION, DELETION, COMMENT] {
            assert!(model.contains(markup), "{markup} in {model}");
        }
    }

    #[test]
    fn a_converted_read_honors_offset_and_limit() {
        let (result, model) = read(REVIEW, json!({"offset": 3, "limit": 1}));
        let Ok(ToolOutput::ReadCode {
            start_line, lines, ..
        }) = result.output
        else {
            panic!("a converted read draws as code");
        };
        assert_eq!((start_line, lines.len()), (3, 1));
        assert!(lines[0].contains(INSERTION), "{lines:?}");
        assert!(model.contains("Use offset=4 to read further."), "{model}");
    }

    #[test_case("caudra-office/fixtures/rich.docx", "Quarterly Operations Report" ; "docx")]
    #[test_case("caudra-office/fixtures/rich.doc", "Quarterly Operations Report" ; "doc")]
    #[test_case("caudra-office/fixtures/deck.pptx", "## SLIDEONE Launch Plan" ; "pptx")]
    #[test_case("caudra-office/fixtures/poi-basic-test.ppt", "### This is a test title" ; "ppt")]
    #[test_case("caudra-office/fixtures/sheet.xlsx", "| Apples | 3 | 1.5 | 4.5 |" ; "xlsx")]
    #[test_case("caudra-office/fixtures/sheet.xls", "| Apples | 3 | 1.5 | 4.5 |" ; "xls")]
    fn each_office_format_reads_as_markdown(relative: &str, shown: &str) {
        let (_, model) = read(relative, json!({}));
        assert!(model.starts_with(CONVERTED_READ_NOTICE), "{model}");
        assert!(model.contains(shown), "{shown} in {model}");
    }

    #[test]
    fn a_pdf_reads_page_by_page() {
        let (_, model) = read(PDF, json!({}));
        assert!(
            model.starts_with(&format!(
                "{CONVERTED_READ_NOTICE} {PDF_HINT}\n\n1: {FIRST_PAGE}"
            )),
            "{model}"
        );
    }

    /// An encrypted DOCX file is a compound file, not a ZIP archive, and reads as locked rather
    /// than as binary.
    #[test_case(ENCRYPTED_PDF ; "pdf")]
    #[test_case(ENCRYPTED_DOCX ; "docx")]
    fn a_password_protected_document_says_so(relative: &str) {
        let root = TempDir::new().unwrap();
        let name = Path::new(relative).file_name().unwrap().to_str().unwrap();
        let (result, _) = run(&root, relative, "file_read", json!({"filePath": name}));
        let error = result.output.expect_err("a locked document does not read");
        assert!(
            error.ends_with(&DocumentExtractionError::PasswordProtected.to_string()),
            "{error}"
        );
    }

    #[test_case("file_edit", json!({"filePath": "review.docx", "oldString": "a", "newString": "b"}), READ_ONLY, OFFICE_HINT ; "edit_a_docx")]
    #[test_case("file_write", json!({"filePath": "notes.docx", "content": PLAIN}), NAMED_AS_DOCUMENT, OFFICE_HINT ; "write_a_new_docx")]
    #[test_case("file_write", json!({"filePath": "notes.pdf", "content": PLAIN}), NAMED_AS_DOCUMENT, PDF_HINT ; "write_a_new_pdf")]
    #[test_case("file_apply_patch", json!({"patchText": "*** Begin Patch\n*** Delete File: review.docx\n*** End Patch"}), READ_ONLY, OFFICE_HINT ; "patch_away_a_docx")]
    fn changes_to_documents_are_refused(tool: &str, input: Value, why: &str, hint: &str) {
        let root = TempDir::new().unwrap();
        let (_host, registry) = host_and_registry(root.path());
        let ctx = context(root.path(), Arc::clone(&registry), CancelToken::none());
        std::fs::copy(fixture(REVIEW), root.path().join("review.docx")).unwrap();
        let invocation = registry.get(tool).unwrap().tool.parse(&input).unwrap();
        let error = match smol::block_on(invocation.preflight(&ctx)) {
            Err(error) => error.to_string(),
            Ok(_) => smol::block_on(invocation.execute(&ctx))
                .output
                .expect_err("a document change is refused"),
        };
        assert!(error.contains(why) && error.ends_with(hint), "{error}");
        assert_eq!(
            std::fs::read(root.path().join("review.docx")).unwrap(),
            std::fs::read(fixture(REVIEW)).unwrap()
        );
    }
}
