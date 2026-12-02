//! Reads Word, PowerPoint and Excel documents, current (DOCX, PPTX, XLSX) and legacy (DOC, PPT,
//! XLS), with office_oxide: what a document holds ([`info`]) and its content as Markdown or plain
//! text ([`convert`]). A DOCX file's tracked changes and comments show where they are, in
//! the notation [`review`] describes; office_oxide alone would show insertions as plain text,
//! drop deletions, and list comments at the end.
//!
//! Every function is pure over the file's bytes, with no I/O, and holds its work to the named
//! limits below, refusing past them with an [`OfficeError`]. Untrusted files belong in an engine
//! process with a time and memory cap: a limit here bounds what a document may unpack to and what
//! a call may answer, not how long office_oxide takes or what it allocates on the way.

mod package;
pub mod review;

use std::io::Cursor;

use memchr::memmem;
use office_oxide::doc::DocError;
use office_oxide::ppt::PptError;
use office_oxide::xls::XlsError;
use office_oxide::{Document, DocumentFormat, OfficeError as ReaderError};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use review::Review;

const MEBIBYTE: u64 = 1024 * 1024;
/// The largest document read.
pub const MAX_INPUT_BYTES: u64 = 256 * MEBIBYTE;
/// The most entries the archive of a DOCX, PPTX or XLSX document may hold.
pub const MAX_ENTRIES: usize = 10_000;
/// The most bytes one entry of the archive may unpack to.
pub const MAX_PART_BYTES: u64 = 128 * MEBIBYTE;
/// The most bytes the entries of the archive may unpack to together.
pub const MAX_UNPACKED_BYTES: u64 = 512 * MEBIBYTE;
/// How deep the elements of an XML part this crate reads itself may nest.
pub const MAX_XML_DEPTH: usize = 256;
/// The most bytes one answer may carry.
pub const MAX_OUTPUT_BYTES: u64 = 64 * MEBIBYTE;
/// The most bytes each of a document's properties is given with; the rest is cut.
pub const MAX_METADATA_BYTES: usize = 1024;
const ZIP_MAGIC: &[u8] = b"PK\x03\x04";
const CFB_MAGIC: &[u8] = b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1";
/// The streams an encrypted DOCX, PPTX or XLSX file keeps in a compound file in place of its
/// archive.
const ENCRYPTION_STREAMS: [&str; 2] = ["EncryptionInfo", "EncryptedPackage"];
/// A compound file's directory entries: each starts at a multiple of this size in the file, its
/// name in UTF-16LE with a terminating NUL, the name's length in bytes with the NUL as a
/// little-endian `u16` at [`NAME_LENGTH_AT`], and its type at [`ENTRY_TYPE_AT`].
const DIRECTORY_ENTRY_BYTES: usize = 128;
const NAME_LENGTH_AT: usize = 64;
const ENTRY_TYPE_AT: usize = 66;
const STREAM_ENTRY: u8 = 2;
/// What a conversion of a DOCX file starts with when its comments and tracked changes could not be
/// read, before why, and what follows the note.
const UNREVIEWED: &str =
    "Comments and tracked changes are not shown in place, since they could not be read: ";
const NOTE_BREAK: &str = "\n\n";
/// Extensions as each application saves them: documents, templates, and macro-enabled files.
const EXTENSIONS: &[(&str, Format)] = &[
    ("docx", Format::Docx),
    ("docm", Format::Docx),
    ("dotx", Format::Docx),
    ("dotm", Format::Docx),
    ("doc", Format::Doc),
    ("dot", Format::Doc),
    ("pptx", Format::Pptx),
    ("pptm", Format::Pptx),
    ("potx", Format::Pptx),
    ("ppsx", Format::Pptx),
    ("ppt", Format::Ppt),
    ("pot", Format::Ppt),
    ("pps", Format::Ppt),
    ("xlsx", Format::Xlsx),
    ("xlsm", Format::Xlsx),
    ("xltx", Format::Xlsx),
    ("xltm", Format::Xlsx),
    ("xls", Format::Xls),
    ("xlt", Format::Xls),
];
/// The part each OOXML format's archive keeps its content in, and the stream each legacy format's
/// compound file does, in UTF-16LE.
const MARKERS: &[(Format, &str)] = &[
    (Format::Docx, "word/document.xml"),
    (Format::Pptx, "ppt/presentation.xml"),
    (Format::Xlsx, "xl/workbook.xml"),
    (Format::Doc, "WordDocument"),
    (Format::Ppt, "PowerPoint Document"),
    (Format::Xls, "Workbook"),
];

/// Why a document could not be read as asked.
#[derive(Clone, Debug, Error, PartialEq, Serialize, Deserialize)]
pub enum OfficeError {
    #[error("the document is {size} bytes, over the {limit}-byte limit")]
    TooLarge { size: u64, limit: u64 },
    #[error("the file is not a Word, PowerPoint or Excel document")]
    NotOffice,
    #[error("the document is protected by a password")]
    PasswordProtected,
    #[error("the document's archive holds {entries} entries, over the {limit}-entry limit")]
    TooManyEntries { entries: usize, limit: usize },
    #[error("the document's part {part} unpacks to more than {limit} bytes")]
    PartTooLarge { part: String, limit: u64 },
    #[error("the document unpacks to more than {limit} bytes")]
    UnpackedTooLarge { limit: u64 },
    #[error("the document's part {part} nests elements more than {limit} deep")]
    TooDeep { part: String, limit: usize },
    #[error("the answer would be over the {limit}-byte limit")]
    OutputTooLarge { limit: u64 },
    #[error("the document is damaged and cannot be read: {0}")]
    Malformed(String),
}

/// A document format, by the application and its file format.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    Docx,
    Doc,
    Pptx,
    Ppt,
    Xlsx,
    Xls,
}

impl Format {
    /// The format a file's extension names, in any case.
    pub fn from_extension(extension: &str) -> Option<Self> {
        EXTENSIONS
            .iter()
            .find(|(known, _)| known.eq_ignore_ascii_case(extension))
            .map(|(_, format)| *format)
    }

    /// The format of `bytes`, by their first bytes and the entry or stream names they hold, with
    /// `extension` choosing among the formats of their container. It reads no part, so it is safe
    /// on any file. An encrypted DOCX, PPTX or XLSX file, a compound file that [`encrypted`]
    /// recognizes, is refused as [`OfficeError::PasswordProtected`] whatever its extension.
    pub fn detect(bytes: &[u8], extension: Option<&str>) -> Result<Self, OfficeError> {
        if encrypted(bytes) {
            return Err(OfficeError::PasswordProtected);
        }
        let named = extension.and_then(Self::from_extension);
        let ooxml = bytes.starts_with(ZIP_MAGIC);
        if !ooxml && !bytes.starts_with(CFB_MAGIC) {
            return Err(OfficeError::NotOffice);
        }
        if !ooxml && named.is_some_and(Self::is_ooxml) {
            return named.ok_or(OfficeError::NotOffice);
        }
        let holds = |format: Self| match format.is_ooxml() {
            true => memmem::find(bytes, format.marker().as_bytes()).is_some(),
            false => memmem::find(bytes, &utf16(format.marker())).is_some(),
        };
        let candidates = MARKERS
            .iter()
            .map(|(format, _)| *format)
            .filter(|format| format.is_ooxml() == ooxml);
        named
            .filter(|format| format.is_ooxml() == ooxml && holds(*format))
            .or_else(|| candidates.into_iter().find(|format| holds(*format)))
            .or(named.filter(|format| format.is_ooxml() == ooxml))
            .ok_or(OfficeError::NotOffice)
    }

    fn is_ooxml(self) -> bool {
        matches!(self, Self::Docx | Self::Pptx | Self::Xlsx)
    }

    fn marker(self) -> &'static str {
        MARKERS
            .iter()
            .find(|(format, _)| *format == self)
            .map_or("", |(_, marker)| marker)
    }

    fn reader_format(self) -> DocumentFormat {
        match self {
            Self::Docx => DocumentFormat::Docx,
            Self::Doc => DocumentFormat::Doc,
            Self::Pptx => DocumentFormat::Pptx,
            Self::Ppt => DocumentFormat::Ppt,
            Self::Xlsx => DocumentFormat::Xlsx,
            Self::Xls => DocumentFormat::Xls,
        }
    }
}

/// What a document is given as.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Output {
    Markdown,
    Text,
}

/// What a document holds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Info {
    pub format: Format,
    /// The pages of a DOCX file as the application that saved it last counted them.
    pub pages: Option<u32>,
    pub slides: Option<usize>,
    pub sheets: Option<usize>,
    pub metadata: Metadata,
    /// The comments and tracked changes of a DOCX file.
    pub review: Option<Review>,
    /// Why the comments and tracked changes of a DOCX file could not be read, which leaves
    /// [`Self::review`] empty.
    pub review_unreadable: Option<String>,
}

/// The document's properties, with dates in ISO 8601. The title is the one the file declares, or
/// without one its first heading, slide title or sheet name. Each is cut to
/// [`MAX_METADATA_BYTES`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Metadata {
    pub title: Option<String>,
    pub author: Option<String>,
    pub created: Option<String>,
    pub modified: Option<String>,
}

/// `value` cut to at most [`MAX_METADATA_BYTES`] at a character boundary.
fn capped(value: Option<String>) -> Option<String> {
    value.map(|mut value| {
        value.truncate(value.floor_char_boundary(MAX_METADATA_BYTES));
        value
    })
}

/// What the document `bytes` in `format` holds.
pub fn info(bytes: Vec<u8>, format: Format) -> Result<Info, OfficeError> {
    admit(&bytes, format)?;
    let (review, review_unreadable) = match format {
        Format::Docx => match reviewed(&bytes)? {
            Ok(marked) => (Some(marked.review), None),
            Err(error) => (None, capped(Some(error.to_string()))),
        },
        _ => (None, None),
    };
    let document = open(bytes, format)?;
    let pages = document
        .as_docx()
        .and_then(|docx| docx.app_properties.as_ref()?.pages);
    let ir = document.to_ir();
    let sections = Some(ir.sections.len());
    let metadata = ir.metadata;
    Ok(Info {
        format,
        pages,
        slides: sections.filter(|_| matches!(format, Format::Pptx | Format::Ppt)),
        sheets: sections.filter(|_| matches!(format, Format::Xlsx | Format::Xls)),
        metadata: Metadata {
            title: capped(metadata.title),
            author: capped(metadata.author),
            created: capped(metadata.created),
            modified: capped(metadata.modified),
        },
        review,
        review_unreadable,
    })
}

/// The content of the document `bytes` in `format` as `output`.
pub fn convert(bytes: Vec<u8>, format: Format, output: Output) -> Result<String, OfficeError> {
    admit(&bytes, format)?;
    let (bytes, marks, unreviewed) = match format {
        Format::Docx => match reviewed(&bytes)? {
            Ok(marked) => match marked.package(&bytes)? {
                Some(package) => (package, Some(marked.marks), None),
                None => (bytes, None, None),
            },
            Err(error) => (bytes, None, capped(Some(error.to_string()))),
        },
        _ => (bytes, None, None),
    };
    let document = open(bytes, format)?;
    let converted = match output {
        Output::Markdown => document.to_markdown(),
        Output::Text => document.plain_text(),
    };
    let converted = match (marks, unreviewed) {
        (Some(marks), _) => marks.render(&converted, output),
        (None, Some(why)) => format!(
            "{UNREVIEWED}{}{NOTE_BREAK}{converted}",
            review::shown(&why, output)
        ),
        (None, None) => converted,
    };
    match converted.len() as u64 > MAX_OUTPUT_BYTES {
        true => Err(OfficeError::OutputTooLarge {
            limit: MAX_OUTPUT_BYTES,
        }),
        false => Ok(converted),
    }
}

/// What [`review::mark`] made of the DOCX file `bytes`, or why it could not read its comments and
/// tracked changes when the rest of the document may still read, as office_oxide reads a document
/// whose comments it cannot.
fn reviewed(bytes: &[u8]) -> Result<Result<review::Marked, OfficeError>, OfficeError> {
    match review::mark(bytes) {
        Err(error @ (OfficeError::Malformed(_) | OfficeError::TooDeep { .. })) => Ok(Err(error)),
        marked => marked.map(Ok),
    }
}

/// Whether `bytes` are an encrypted DOCX, PPTX or XLSX file: a compound file whose directory holds
/// a stream entry for each of [`ENCRYPTION_STREAMS`]. It reads no stream, so it is safe on any
/// file.
pub fn encrypted(bytes: &[u8]) -> bool {
    bytes.starts_with(CFB_MAGIC)
        && ENCRYPTION_STREAMS
            .iter()
            .all(|name| holds_stream(bytes, name))
}

/// Whether the compound file `bytes` has a directory entry for a stream named `name`.
fn holds_stream(bytes: &[u8], name: &str) -> bool {
    let mut entry = utf16(name);
    entry.extend([0, 0]);
    let length = (entry.len() as u16).to_le_bytes();
    memmem::find_iter(bytes, &entry).any(|at| {
        at % DIRECTORY_ENTRY_BYTES == 0
            && bytes.get(at + NAME_LENGTH_AT..at + ENTRY_TYPE_AT) == Some(&length[..])
            && bytes.get(at + ENTRY_TYPE_AT) == Some(&STREAM_ENTRY)
    })
}

/// Refuses `bytes` past the input limit, encrypted, or a compound file to be read as a DOCX, PPTX
/// or XLSX file, before anything reads them.
fn admit(bytes: &[u8], format: Format) -> Result<(), OfficeError> {
    let size = bytes.len() as u64;
    if size > MAX_INPUT_BYTES {
        return Err(OfficeError::TooLarge {
            size,
            limit: MAX_INPUT_BYTES,
        });
    }
    if encrypted(bytes) {
        return Err(OfficeError::PasswordProtected);
    }
    match format.is_ooxml() && bytes.starts_with(CFB_MAGIC) {
        true => Err(OfficeError::NotOffice),
        false => Ok(()),
    }
}

/// Opens `bytes` with office_oxide, its archive checked first against the limits, which
/// office_oxide's own are set to as well.
fn open(bytes: Vec<u8>, format: Format) -> Result<Document, OfficeError> {
    if format.is_ooxml() {
        package::Package::open(&bytes)?;
    }
    office_oxide::limits::set_max_package_entries(MAX_ENTRIES);
    office_oxide::limits::set_max_package_bytes(MAX_UNPACKED_BYTES);
    office_oxide::limits::set_max_text_chars(MAX_OUTPUT_BYTES as usize);
    Document::from_reader(Cursor::new(bytes), format.reader_format()).map_err(reader_error)
}

fn reader_error(error: ReaderError) -> OfficeError {
    match error {
        ReaderError::Doc(DocError::Encrypted)
        | ReaderError::Xls(XlsError::Encrypted)
        | ReaderError::Ppt(PptError::Encrypted) => OfficeError::PasswordProtected,
        error => OfficeError::Malformed(error.to_string()),
    }
}

/// `text` in UTF-16LE, as a compound file names its streams.
fn utf16(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

#[cfg(test)]
mod tests;
