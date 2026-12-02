//! Office documents and PDFs, which `file_read` shows as Markdown through a host's
//! [`DocumentExtractor`] and the mutation tools refuse to change. Without an extractor both are
//! files like any other: a binary one is refused as binary.

use std::{ffi::OsStr, fmt::Debug, path::Path};

use tokio::{fs, io::AsyncReadExt};
use tokio_util::sync::CancellationToken;

use crate::{
    FilesystemError,
    operations::FilesystemCore,
    text::{check_cancelled, read_bounded},
};

/// Opens a read that shows a converted document instead of the file's own text.
pub const CONVERTED_READ_NOTICE: &str = "[This is Markdown converted from the file, for reading only. Edits to this text cannot change the file.]";

const ZIP_MAGIC: &[u8] = b"PK\x03\x04";
const COMPOUND_FILE_MAGIC: &[u8] = b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1";
const PDF_MAGIC: &[u8] = b"%PDF-";
/// The entry that lists an Office archive's parts, which Office writes first.
const OFFICE_ARCHIVE_ENTRY: &[u8] = b"[Content_Types].xml";
/// How far into a file a PDF's header may start, as PDF readers allow.
const PDF_HEADER_WINDOW: usize = 1024;
const CONVERSION_WORKER_FAILED: &str = "Document conversion worker failed";
const READ_ONLY: &str = "read-only here";
const NAMED_AS_DOCUMENT: &str = "has the extension of";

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

    /// A converter for a `kind` document, once the host has room for one. Workcell asks before it
    /// reads the document, so that reads waiting for room hold none of its bytes, and drops the
    /// converter once its conversion ends.
    fn converter(
        &self,
        kind: DocumentKind,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Box<dyn DocumentConverter>, DocumentExtractionError>;

    /// What changes a `kind` document instead, which a converted read and a refused change add.
    fn edit_hint(&self, _kind: DocumentKind) -> Option<String> {
        None
    }
}

/// Converts one document, holding the host's room for it while it lives.
pub trait DocumentConverter: Send {
    /// `bytes`, from a file with `extension`, as Markdown.
    fn extract(
        &self,
        extension: &str,
        bytes: &[u8],
        cancelled: &dyn Fn() -> bool,
    ) -> Result<String, DocumentExtractionError>;
}

/// A file that holds a document.
pub(crate) struct DocumentFile {
    kind: DocumentKind,
    extension: String,
}

impl DocumentFile {
    /// The document `header`, the start of the file at `path`, holds. A ZIP archive is an Office
    /// document when its name says so or it starts with the entry every Office archive has, and
    /// a compound file when its name says so, which an encrypted DOCX, PPTX or XLSX file also is.
    /// A PDF is one whatever its name, so that a PDF named as text stays read-only.
    pub(crate) fn found(path: &Path, header: &[u8]) -> Option<Self> {
        let named = named(path);
        let kind = if header.starts_with(ZIP_MAGIC) {
            let office = matches!(named, Some((_, Container::Zip)))
                || contains(header, OFFICE_ARCHIVE_ENTRY);
            office.then_some(DocumentKind::Office)?
        } else if header.starts_with(COMPOUND_FILE_MAGIC) {
            let office = matches!(named, Some((_, Container::Zip | Container::CompoundFile)));
            office.then_some(DocumentKind::Office)?
        } else if contains(&header[..header.len().min(PDF_HEADER_WINDOW)], PDF_MAGIC) {
            DocumentKind::Pdf
        } else {
            return None;
        };
        let extension = named.map_or_else(
            || {
                path.extension()
                    .and_then(OsStr::to_str)
                    .unwrap_or_default()
                    .to_ascii_lowercase()
            },
            |(extension, _)| extension,
        );
        Some(Self { kind, extension })
    }
}

/// The document `path` names by its extension, whatever the file holds.
#[must_use]
pub fn document_kind(path: &Path) -> Option<DocumentKind> {
    named(path).map(|(_, container)| match container {
        Container::Pdf => DocumentKind::Pdf,
        Container::Zip | Container::CompoundFile => DocumentKind::Office,
    })
}

/// The document extension `path` has, lowercased, as given or as Windows opens it.
fn named(path: &Path) -> Option<(String, Container)> {
    let name = path.file_name()?.to_str()?;
    [name, windows_name(name)].into_iter().find_map(|name| {
        let extension = Path::new(name).extension()?.to_str()?.to_ascii_lowercase();
        EXTENSIONS
            .iter()
            .find_map(|(known, container)| (*known == extension).then_some(*container))
            .map(|container| (extension, container))
    })
}

/// The file Windows opens for `name`: what precedes a `:stream` suffix, without the trailing dots
/// and spaces it drops, so `report.docx.` and `report.docx::$DATA` name `report.docx`.
fn windows_name(name: &str) -> &str {
    name.split_once(':')
        .map_or(name, |(file, _)| file)
        .trim_end_matches(['.', ' '])
}

fn contains(bytes: &[u8], needle: &[u8]) -> bool {
    bytes.windows(needle.len()).any(|window| window == needle)
}

/// A converted read's notice, and the text it shows.
pub(crate) struct Converted {
    pub(crate) notice: String,
    pub(crate) text: String,
}

impl FilesystemCore {
    /// The file at `path` as Markdown, when it holds a document and the host converts documents.
    /// The file is read only once the host has room to convert it.
    pub(crate) async fn converted(
        &self,
        path: &Path,
        token: &CancellationToken,
    ) -> Result<Option<Converted>, FilesystemError> {
        let Some(extractor) = self.documents.clone() else {
            return Ok(None);
        };
        let Some(file) = DocumentFile::found(path, &header(path).await) else {
            return Ok(None);
        };
        let notice = with_hint(
            CONVERTED_READ_NOTICE.to_owned(),
            extractor.edit_hint(file.kind),
        );
        let maximum = extractor.max_input_bytes().max(self.limits.max_file_bytes);
        let cancelled = token.clone();
        let converter =
            blocking(move || extractor.converter(file.kind, &|| cancelled.is_cancelled())).await?;
        check_cancelled(token)?;
        let converter = converter.map_err(|error| conversion_error(path, error))?;
        let bytes = read_bounded(path, maximum, token).await?;
        let cancelled = token.clone();
        let extracted = blocking(move || {
            converter.extract(&file.extension, &bytes, &|| cancelled.is_cancelled())
        })
        .await?;
        check_cancelled(token)?;
        let text = extracted.map_err(|error| conversion_error(path, error))?;
        Ok(Some(Converted { notice, text }))
    }

    /// Refuses to change `path` when this host converts documents and the file there holds one,
    /// or, unless `existing` says the change keeps the file, when its name has a document's
    /// extension, as for a file a write creates or replaces.
    pub(crate) async fn refuse_document(
        &self,
        path: &Path,
        existing: bool,
    ) -> Result<(), FilesystemError> {
        let Some(extractor) = &self.documents else {
            return Ok(());
        };
        let path_text = path.to_string_lossy();
        let message = match DocumentFile::found(path, &header(path).await) {
            Some(file) => with_hint(
                format!(
                    "{path_text} is {}, {READ_ONLY}. file_write, file_edit and file_apply_patch cannot change it.",
                    file.kind.described()
                ),
                extractor.edit_hint(file.kind),
            ),
            None => match document_kind(path).filter(|_| !existing) {
                Some(kind) => with_hint(
                    format!(
                        "{path_text} {NAMED_AS_DOCUMENT} {}, so file_write and file_apply_patch cannot create or replace it, even with text. Choose another name for a text file.",
                        kind.described()
                    ),
                    extractor.edit_hint(kind),
                ),
                None => return Ok(()),
            },
        };
        Err(FilesystemError::invalid(message))
    }
}

/// Runs `work` on the blocking pool.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, FilesystemError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| FilesystemError::message(CONVERSION_WORKER_FAILED))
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
    use std::{
        fs,
        path::{Path, PathBuf},
        sync::Arc,
    };

    use tempfile::TempDir;
    use test_case::test_case;
    use tokio_util::sync::CancellationToken;

    use super::{
        CONVERTED_READ_NOTICE, DocumentConverter, DocumentExtractionError, DocumentExtractor,
        DocumentKind, NAMED_AS_DOCUMENT, PDF_HEADER_WINDOW, READ_ONLY, document_kind,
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
    const OFFICE_ARCHIVE: &[u8] = b"PK\x03\x04\x14\0\x06\0[Content_Types].xml";
    const ZIP: &[u8] = b"PK\x03\x04\x14\0\0\0notes.txt";
    const COMPOUND_FILE: &[u8] = b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1EncryptedPackage";
    const PDF: &[u8] = b"%PDF-1.7\n1 0 obj\n";
    /// A PDF whose header follows a line of text, which no binary check takes for binary.
    const LATE_PDF: &[u8] = b"text first\n%PDF-1.4\n1 0 obj\n";
    const PLAIN: &str = "plain text\n";
    const BINARY: &str = "Cannot operate on binary file";
    const MAX_FILE_BYTES: usize = 64;

    /// Converts every document to [`MARKDOWN`] and the kind and extension it was given. Asked for
    /// a converter, it first writes `rewrite`'s bytes to its path, as a file can change while a
    /// read waits.
    #[derive(Debug, Default)]
    struct Fake {
        rewrite: Option<(PathBuf, Vec<u8>)>,
    }

    impl DocumentExtractor for Fake {
        fn max_input_bytes(&self) -> usize {
            MAX_FILE_BYTES * 4
        }

        fn converter(
            &self,
            kind: DocumentKind,
            _cancelled: &dyn Fn() -> bool,
        ) -> Result<Box<dyn DocumentConverter>, DocumentExtractionError> {
            if let Some((path, bytes)) = &self.rewrite {
                fs::write(path, bytes).unwrap();
            }
            Ok(Box::new(FakeConverter(kind)))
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

    struct FakeConverter(DocumentKind);

    impl DocumentConverter for FakeConverter {
        fn extract(
            &self,
            extension: &str,
            bytes: &[u8],
            _cancelled: &dyn Fn() -> bool,
        ) -> Result<String, DocumentExtractionError> {
            if bytes.ends_with(PASSWORD.as_bytes()) {
                return Err(DocumentExtractionError::PasswordProtected);
            }
            Ok(format!("{MARKDOWN}\n{:?} {extension}", self.0))
        }
    }

    async fn group(root: &TempDir, extractor: bool) -> FileToolGroup {
        let files = bare_group(root).await;
        match extractor {
            true => files.with_document_extractor(Arc::new(Fake::default())),
            false => files,
        }
    }

    async fn bare_group(root: &TempDir) -> FileToolGroup {
        let limits = FilesystemLimits {
            max_file_bytes: MAX_FILE_BYTES,
            ..FilesystemLimits::default()
        };
        FileToolGroup::new(root.path(), true, Some(limits))
            .await
            .unwrap()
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

    /// The kind and extension the extractor was given for `name`, the last line it wrote.
    async fn converted_as(files: &FileToolGroup, name: &str) -> String {
        let FileReadOutput::File {
            text,
            read_only_notice,
            ..
        } = read(files, name, None, None).await.unwrap()
        else {
            panic!("a document reads as a file");
        };
        assert!(read_only_notice.is_some(), "{name} converts");
        text.lines().last().unwrap().to_owned()
    }

    async fn edit(files: &FileToolGroup, name: &str, old: &str) -> Result<(), FilesystemError> {
        files
            .file_edit(
                FileEditInput {
                    file_path: name.into(),
                    old_string: old.into(),
                    new_string: "edited".into(),
                    replace_all: None,
                },
                &CancellationToken::new(),
            )
            .await
            .map(drop)
    }

    /// What a file holds decides what it is, so that renaming a document to text neither shows its
    /// raw bytes nor lets an edit corrupt it.
    #[test_case("paper.pdf", "Pdf pdf" ; "named_as_a_pdf")]
    #[test_case("paper.txt", "Pdf txt" ; "named_as_text")]
    #[test_case("paper", "Pdf " ; "without_an_extension")]
    #[tokio::test]
    async fn a_pdf_is_a_document_whatever_its_name(name: &str, converted: &str) {
        let root = TempDir::new().unwrap();
        write(&root, name, LATE_PDF);
        let files = group(&root, true).await;
        assert_eq!(converted_as(&files, name).await, converted);
        let refused = edit(&files, name, "text first").await.unwrap_err();
        assert!(refused.to_string().contains(READ_ONLY), "{refused}");
        assert_eq!(fs::read(root.path().join(name)).unwrap(), LATE_PDF);
    }

    /// An archive that lists Office parts is an Office document under any name, and a compound
    /// file is one under an Office name, which an encrypted DOCX file is.
    #[test_case("report.bin", OFFICE_ARCHIVE, "Office bin" ; "office_archive_named_otherwise")]
    #[test_case("locked.docx", COMPOUND_FILE, "Office docx" ; "encrypted_docx")]
    #[test_case("legacy.xls", COMPOUND_FILE, "Office xls" ; "legacy_workbook")]
    #[tokio::test]
    async fn office_files_are_found_by_what_they_hold(name: &str, bytes: &[u8], converted: &str) {
        let root = TempDir::new().unwrap();
        write(&root, name, bytes);
        let files = group(&root, true).await;
        assert_eq!(converted_as(&files, name).await, converted);
    }

    /// A ZIP archive that lists no Office parts, or a compound file under another name, is any
    /// binary file.
    #[test_case("archive.zip", ZIP ; "archive")]
    #[test_case("mail.msg", COMPOUND_FILE ; "compound_file")]
    #[tokio::test]
    async fn other_containers_stay_binary(name: &str, bytes: &[u8]) {
        let root = TempDir::new().unwrap();
        write(&root, name, bytes);
        let files = group(&root, true).await;
        let error = read(&files, name, None, None).await.unwrap_err();
        assert!(error.to_string().starts_with(BINARY), "{error}");
    }

    /// The document is read only once the host has room to convert it, so a read waiting for
    /// room holds none of its bytes: here the file changes while the read waits, and the
    /// conversion sees the change.
    #[tokio::test]
    async fn a_document_is_read_once_the_host_has_room_for_it() {
        let root = TempDir::new().unwrap();
        write(&root, "report.docx", DOCX);
        let rewrite = [DOCX, PASSWORD.as_bytes()].concat();
        let fake = Fake {
            rewrite: Some((root.path().join("report.docx"), rewrite)),
        };
        let files = bare_group(&root)
            .await
            .with_document_extractor(Arc::new(fake));
        let error = read(&files, "report.docx", None, None).await.unwrap_err();
        assert!(
            error
                .to_string()
                .ends_with(&DocumentExtractionError::PasswordProtected.to_string()),
            "{error}"
        );
    }

    /// Windows opens `report.docx` for each of these names, so each has a document's name.
    #[test_case("report.docx." ; "trailing_dot")]
    #[test_case("report.docx  " ; "trailing_spaces")]
    #[test_case("report.docx::$DATA" ; "data_stream")]
    #[test_case("report.docx:notes" ; "named_stream")]
    fn windows_aliases_of_a_document_name_name_it(name: &str) {
        assert_eq!(document_kind(Path::new(name)), Some(DocumentKind::Office));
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
        let expected = [
            (NAMED_AS_DOCUMENT, OFFICE_HINT),
            (READ_ONLY, OFFICE_HINT),
            (NAMED_AS_DOCUMENT, OFFICE_HINT),
            (READ_ONLY, PDF_HINT),
            (NAMED_AS_DOCUMENT, OFFICE_HINT),
        ];
        for (refusal, (why, hint)) in refusals.into_iter().zip(expected) {
            let error = refusal.expect_err("a document change is refused");
            let message = error.to_string();
            assert_eq!(error.code(), "invalid_input");
            assert!(
                message.contains(why) && message.ends_with(hint),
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
