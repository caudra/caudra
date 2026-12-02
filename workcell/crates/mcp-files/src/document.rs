//! Office documents and PDFs, which `file_read` shows as Markdown through a host's
//! [`DocumentExtractor`] and the mutation tools refuse to change. Without an extractor both are
//! files like any other: a binary one is refused as binary.

use std::{fmt::Debug, path::Path, sync::Arc};

use tokio::{fs, io::AsyncReadExt};
use tokio_util::sync::CancellationToken;

use crate::{FilesystemError, operations::FilesystemCore, text::check_cancelled};

/// Opens a read that shows a converted document instead of the file's own text.
pub const CONVERTED_READ_NOTICE: &str = "[This is Markdown converted from the file, for reading only. Edits to this text cannot change the file.]";

const ZIP_MAGIC: &[u8] = b"PK\x03\x04";
const COMPOUND_FILE_MAGIC: &[u8] = b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1";
const PDF_MAGIC: &[u8] = b"%PDF-";
/// How far into a file a PDF's header may start, as PDF readers allow.
const PDF_HEADER_WINDOW: usize = 1024;
const CONVERSION_WORKER_FAILED: &str = "Document conversion worker failed";

/// Extensions as each application saves them: documents, templates, and macro-enabled files.
const EXTENSIONS: &[(&str, Container)] = &[
    ("docx", Container::Zip),
    ("docm", Container::Zip),
    ("dotx", Container::Zip),
    ("dotm", Container::Zip),
    ("pptx", Container::Zip),
    ("pptm", Container::Zip),
    ("potx", Container::Zip),
    ("ppsx", Container::Zip),
    ("xlsx", Container::Zip),
    ("xlsm", Container::Zip),
    ("xltx", Container::Zip),
    ("xltm", Container::Zip),
    ("doc", Container::CompoundFile),
    ("dot", Container::CompoundFile),
    ("ppt", Container::CompoundFile),
    ("pot", Container::CompoundFile),
    ("pps", Container::CompoundFile),
    ("xls", Container::CompoundFile),
    ("xlt", Container::CompoundFile),
    ("pdf", Container::Pdf),
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DocumentKind {
    /// A Word, PowerPoint or Excel file, current or legacy.
    Office,
    Pdf,
}

impl DocumentKind {
    fn described(self) -> &'static str {
        match self {
            Self::Office => "an Office document",
            Self::Pdf => "a PDF",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Container {
    Zip,
    CompoundFile,
    Pdf,
}

/// Why a document gave no text.
#[derive(Clone, Debug, thiserror::Error, PartialEq, Eq)]
pub enum DocumentExtractionError {
    #[error("the document is protected by a password")]
    PasswordProtected,
    #[error("{0}")]
    TooLarge(String),
    /// Conversion ran past a time or memory limit.
    #[error("{0}")]
    Limit(String),
    /// The file is not a valid document of its kind.
    #[error("{0}")]
    Invalid(String),
    #[error("document conversion was cancelled")]
    Cancelled,
    #[error("{0}")]
    Failed(String),
}

/// Turns the Office documents and PDFs `file_read` opens into Markdown. Synchronous: Workcell calls
/// it on the blocking pool and contains a panic, and `cancelled` answers true once the call was
/// cancelled or ran past its deadline.
pub trait DocumentExtractor: Debug + Send + Sync {
    /// The largest document read for conversion, which may be over `maxFileBytes`.
    fn max_input_bytes(&self) -> usize;

    /// `bytes`, from a file with `extension`, as Markdown.
    fn extract(
        &self,
        kind: DocumentKind,
        extension: &str,
        bytes: &[u8],
        cancelled: &dyn Fn() -> bool,
    ) -> Result<String, DocumentExtractionError>;

    /// What changes a `kind` document instead, which a converted read and a refused change add.
    fn edit_hint(&self, _kind: DocumentKind) -> Option<String> {
        None
    }
}

/// A file whose extension names a document format.
pub(crate) struct DocumentFile {
    kind: DocumentKind,
    container: Container,
    extension: String,
}

impl DocumentFile {
    fn named(path: &Path) -> Option<Self> {
        let extension = path.extension()?.to_str()?.to_ascii_lowercase();
        let container = EXTENSIONS
            .iter()
            .find_map(|(known, container)| (*known == extension).then_some(*container))?;
        let kind = match container {
            Container::Pdf => DocumentKind::Pdf,
            Container::Zip | Container::CompoundFile => DocumentKind::Office,
        };
        Some(Self {
            kind,
            container,
            extension,
        })
    }

    /// Whether `bytes` start as this format's files do, so that a text file with a document's name
    /// stays text.
    pub(crate) fn holds(&self, bytes: &[u8]) -> bool {
        match self.container {
            Container::Zip => bytes.starts_with(ZIP_MAGIC),
            Container::CompoundFile => bytes.starts_with(COMPOUND_FILE_MAGIC),
            Container::Pdf => bytes[..bytes.len().min(PDF_HEADER_WINDOW)]
                .windows(PDF_MAGIC.len())
                .any(|window| window == PDF_MAGIC),
        }
    }
}

/// The document `path` names by its extension, whatever the file holds.
#[must_use]
pub fn document_kind(path: &Path) -> Option<DocumentKind> {
    DocumentFile::named(path).map(|file| file.kind)
}

/// A converted read's notice, and the text it shows.
pub(crate) struct Converted {
    pub(crate) notice: String,
    pub(crate) text: String,
}

impl FilesystemCore {
    /// The extractor and the document `path` names, when the host converts documents.
    pub(crate) fn document(
        &self,
        path: &Path,
    ) -> Option<(Arc<dyn DocumentExtractor>, DocumentFile)> {
        self.documents.clone().zip(DocumentFile::named(path))
    }

    /// The most bytes a read of `path` takes in: a document's own bound, else `maxFileBytes`.
    pub(crate) fn read_maximum(
        &self,
        document: Option<&(Arc<dyn DocumentExtractor>, DocumentFile)>,
    ) -> usize {
        document.map_or(self.limits.max_file_bytes, |(extractor, _)| {
            extractor.max_input_bytes().max(self.limits.max_file_bytes)
        })
    }

    pub(crate) async fn convert(
        &self,
        (extractor, file): (Arc<dyn DocumentExtractor>, DocumentFile),
        bytes: Vec<u8>,
        path: &Path,
        token: &CancellationToken,
    ) -> Result<Converted, FilesystemError> {
        let cancelled = token.clone();
        let notice = with_hint(
            CONVERTED_READ_NOTICE.to_owned(),
            extractor.edit_hint(file.kind),
        );
        let extracted = tokio::task::spawn_blocking(move || {
            extractor.extract(file.kind, &file.extension, &bytes, &|| {
                cancelled.is_cancelled()
            })
        })
        .await
        .map_err(|_| FilesystemError::message(CONVERSION_WORKER_FAILED))?;
        check_cancelled(token)?;
        let text = extracted.map_err(|error| conversion_error(path, error))?;
        Ok(Converted { notice, text })
    }

    /// Refuses to change `path` when it names a document this host converts: by its name alone
    /// when `existing` is false, as for a file a write creates or replaces, else when the file
    /// there starts as such a document does.
    pub(crate) async fn refuse_document(
        &self,
        path: &Path,
        existing: bool,
    ) -> Result<(), FilesystemError> {
        let Some((extractor, file)) = self.document(path) else {
            return Ok(());
        };
        if existing && !file.holds(&header(path).await) {
            return Ok(());
        }
        Err(FilesystemError::invalid(with_hint(
            format!(
                "{} is {}, read-only here. file_write, file_edit and file_apply_patch cannot change it.",
                path.to_string_lossy(),
                file.kind.described()
            ),
            extractor.edit_hint(file.kind),
        )))
    }
}

fn with_hint(mut message: String, hint: Option<String>) -> String {
    if let Some(hint) = hint {
        message.push(' ');
        message.push_str(&hint);
    }
    message
}

fn conversion_error(path: &Path, error: DocumentExtractionError) -> FilesystemError {
    let message = format!("Cannot convert {}: {error}", path.to_string_lossy());
    match error {
        DocumentExtractionError::Cancelled => FilesystemError::Aborted,
        DocumentExtractionError::PasswordProtected
        | DocumentExtractionError::TooLarge(_)
        | DocumentExtractionError::Invalid(_) => FilesystemError::invalid(message),
        DocumentExtractionError::Limit(_) | DocumentExtractionError::Failed(_) => {
            FilesystemError::message(message)
        }
    }
}

/// The start of the file at `path`, empty when it cannot be read: the change that follows reports
/// why.
async fn header(path: &Path) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(PDF_HEADER_WINDOW);
    if let Ok(file) = fs::File::open(path).await {
        let _ = file
            .take(PDF_HEADER_WINDOW as u64)
            .read_to_end(&mut bytes)
            .await;
    }
    bytes
}

#[cfg(test)]
mod tests {
    use std::{fs, sync::Arc};

    use tempfile::TempDir;
    use tokio_util::sync::CancellationToken;

    use super::{
        CONVERTED_READ_NOTICE, DocumentExtractionError, DocumentExtractor, DocumentKind,
        PDF_HEADER_WINDOW,
    };
    use crate::{
        FileApplyPatchInput, FileEditInput, FileReadInput, FileReadOutput, FileToolGroup,
        FileWriteInput, FilesystemError, FilesystemLimits, ModelText,
    };

    const MARKDOWN: &str = "# Report\nalpha\nbeta\ngamma";
    const OFFICE_HINT: &str = "Change it with the office tool.";
    const PDF_HINT: &str = "Change it with the pdf tool.";
    const PASSWORD: &str = "locked";
    const DOCX: &[u8] = b"PK\x03\x04word/document.xml";
    const PDF: &[u8] = b"%PDF-1.7\n1 0 obj\n";
    const PLAIN: &str = "plain text\n";
    const READ_ONLY: &str = "read-only here";
    const BINARY: &str = "Cannot operate on binary file";
    const MAX_FILE_BYTES: usize = 64;

    #[derive(Debug)]
    struct Fake;

    impl DocumentExtractor for Fake {
        fn max_input_bytes(&self) -> usize {
            MAX_FILE_BYTES * 4
        }

        fn extract(
            &self,
            kind: DocumentKind,
            extension: &str,
            bytes: &[u8],
            _cancelled: &dyn Fn() -> bool,
        ) -> Result<String, DocumentExtractionError> {
            if bytes.ends_with(PASSWORD.as_bytes()) {
                return Err(DocumentExtractionError::PasswordProtected);
            }
            Ok(format!("{MARKDOWN}\n{kind:?} {extension}"))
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

    async fn group(root: &TempDir, extractor: bool) -> FileToolGroup {
        let limits = FilesystemLimits {
            max_file_bytes: MAX_FILE_BYTES,
            ..FilesystemLimits::default()
        };
        let group = FileToolGroup::new(root.path(), true, Some(limits))
            .await
            .unwrap();
        if extractor {
            group.with_document_extractor(Arc::new(Fake))
        } else {
            group
        }
    }

    async fn read(
        files: &FileToolGroup,
        path: &str,
        offset: Option<usize>,
        limit: Option<usize>,
    ) -> Result<FileReadOutput, FilesystemError> {
        files
            .file_read(
                FileReadInput {
                    file_path: path.into(),
                    offset,
                    limit,
                },
                &CancellationToken::new(),
            )
            .await
    }

    fn write(root: &TempDir, name: &str, bytes: &[u8]) {
        fs::write(root.path().join(name), bytes).unwrap();
    }

    #[tokio::test]
    async fn converted_read_is_numbered_markdown_within_offset_and_limit() {
        let root = TempDir::new().unwrap();
        write(&root, "report.docx", DOCX);
        let files = group(&root, true).await;
        let output = read(&files, "report.docx", Some(2), Some(2)).await.unwrap();
        let model = output.model_text().into_owned();
        let FileReadOutput::File {
            text,
            line_start,
            line_end,
            total_lines,
            truncated,
            read_only_notice,
            ..
        } = output
        else {
            panic!("a document reads as a file");
        };
        assert_eq!(text, "alpha\nbeta");
        assert_eq!((line_start, line_end, total_lines), (2, 3, 5));
        assert!(truncated);
        let notice = read_only_notice.expect("a converted read carries its notice");
        assert_eq!(notice, format!("{CONVERTED_READ_NOTICE} {OFFICE_HINT}"));
        assert!(
            model.starts_with(&format!("{notice}\n\n2: alpha\n3: beta")),
            "{model}"
        );
    }

    #[tokio::test]
    async fn pdf_header_after_leading_bytes_converts_and_larger_documents_read() {
        let root = TempDir::new().unwrap();
        let mut pdf = vec![b' '; MAX_FILE_BYTES];
        pdf.extend_from_slice(PDF);
        assert!(pdf.len() > MAX_FILE_BYTES && pdf.len() < PDF_HEADER_WINDOW);
        write(&root, "paper.PDF", &pdf);
        let files = group(&root, true).await;
        let FileReadOutput::File {
            text,
            read_only_notice,
            ..
        } = read(&files, "paper.PDF", None, None).await.unwrap()
        else {
            panic!("a document reads as a file");
        };
        assert!(text.ends_with("Pdf pdf"), "{text}");
        assert!(read_only_notice.unwrap().ends_with(PDF_HINT));
    }

    #[tokio::test]
    async fn text_named_as_a_document_stays_text() {
        let root = TempDir::new().unwrap();
        write(&root, "notes.docx", PLAIN.as_bytes());
        let files = group(&root, true).await;
        let FileReadOutput::File {
            text,
            read_only_notice,
            ..
        } = read(&files, "notes.docx", None, None).await.unwrap()
        else {
            panic!("a text file reads as a file");
        };
        assert_eq!(text, "plain text\n");
        assert_eq!(read_only_notice, None);
        files
            .file_edit(
                FileEditInput {
                    file_path: "notes.docx".into(),
                    old_string: "plain".into(),
                    new_string: "edited".into(),
                    replace_all: None,
                },
                &CancellationToken::new(),
            )
            .await
            .expect("a text file named as a document stays editable");
    }

    #[tokio::test]
    async fn without_an_extractor_a_document_is_a_binary_file() {
        let root = TempDir::new().unwrap();
        write(&root, "report.docx", DOCX);
        let files = group(&root, false).await;
        let error = read(&files, "report.docx", None, None).await.unwrap_err();
        assert!(error.to_string().starts_with(BINARY), "{error}");
        files
            .file_write(
                FileWriteInput {
                    file_path: "notes.docx".into(),
                    content: PLAIN.into(),
                },
                &CancellationToken::new(),
            )
            .await
            .expect("a host without an extractor writes any name");
    }

    #[tokio::test]
    async fn an_extraction_error_names_the_file_and_its_cause() {
        let root = TempDir::new().unwrap();
        write(&root, "locked.xlsx", &[DOCX, PASSWORD.as_bytes()].concat());
        let files = group(&root, true).await;
        let error = read(&files, "locked.xlsx", None, None).await.unwrap_err();
        assert_eq!(error.code(), "invalid_input");
        assert!(
            error
                .to_string()
                .ends_with(&DocumentExtractionError::PasswordProtected.to_string()),
            "{error}"
        );
    }

    #[tokio::test]
    async fn changes_to_documents_are_refused_with_the_hosts_hint() {
        let root = TempDir::new().unwrap();
        write(&root, "report.docx", DOCX);
        write(&root, "paper.pdf", PDF);
        write(&root, "a.txt", PLAIN.as_bytes());
        let files = group(&root, true).await;
        let token = CancellationToken::new();
        let patch = |body: &str| FileApplyPatchInput {
            patch_text: format!("*** Begin Patch\n{body}\n*** End Patch"),
        };
        let refusals = [
            files
                .file_write(
                    FileWriteInput {
                        file_path: "new.docx".into(),
                        content: PLAIN.into(),
                    },
                    &token,
                )
                .await
                .map(drop),
            files
                .file_edit(
                    FileEditInput {
                        file_path: "report.docx".into(),
                        old_string: "word".into(),
                        new_string: "text".into(),
                        replace_all: None,
                    },
                    &token,
                )
                .await
                .map(drop),
            files
                .file_apply_patch(patch("*** Add File: deck.pptx\n+slide"), &token)
                .await
                .map(drop),
            files
                .file_apply_patch(patch("*** Delete File: paper.pdf"), &token)
                .await
                .map(drop),
            files
                .file_apply_patch(
                    patch("*** Update File: a.txt\n*** Move to: a.xls\n@@\n-plain text\n+moved"),
                    &token,
                )
                .await
                .map(drop),
        ];
        for (refusal, hint) in
            refusals
                .into_iter()
                .zip([OFFICE_HINT, OFFICE_HINT, OFFICE_HINT, PDF_HINT, OFFICE_HINT])
        {
            let error = refusal.expect_err("a document change is refused");
            let message = error.to_string();
            assert_eq!(error.code(), "invalid_input");
            assert!(
                message.contains(READ_ONLY) && message.ends_with(hint),
                "{message}"
            );
        }
        assert!(!root.path().join("new.docx").exists());
        assert!(!root.path().join("deck.pptx").exists());
        assert_eq!(fs::read(root.path().join("paper.pdf")).unwrap(), PDF);
        assert_eq!(
            fs::read_to_string(root.path().join("a.txt")).unwrap(),
            PLAIN
        );
    }
}
