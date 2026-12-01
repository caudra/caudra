use workcell_pdf_text::hayro_interpret::hayro_syntax::Pdf;
use workcell_pdf_text::{OpenError, decode_text, document_text};

use crate::fetch::{MAX_PDF_RESPONSE_BYTES, MIB};

const MAX_PDF_INPUT_BYTES: usize = MAX_PDF_RESPONSE_BYTES;
const MAX_PDF_PAGES: usize = 200;
const MAX_PDF_OBJECTS: usize = 20_000;
const MAX_PDF_STRUCTURE_DEPTH: usize = 64;
const MAX_PDF_WORK_UNITS: usize = 2_000_000;
const MAX_TITLE_CHARS: usize = 200;
/// The most PDF text an extraction returns.
pub const MAX_EXTRACTED_TEXT_BYTES: usize = 2 * MIB;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PdfExtraction {
    pub text: String,
    pub title: Option<String>,
    pub page_count: usize,
    /// The text stopped at the extractor's size limit before the last page.
    pub truncated: bool,
}

#[derive(Clone, Debug, thiserror::Error, PartialEq, Eq)]
pub enum PdfExtractionError {
    #[error("PDF extraction failed")]
    Failed,
    #[error(transparent)]
    Unreadable(#[from] OpenError),
    #[error("the PDF is over the {} MiB limit", MAX_PDF_INPUT_BYTES / MIB)]
    TooLarge,
    #[error("the PDF holds more objects, or nests them deeper, than the reader allows")]
    TooComplex,
    #[error("the PDF has {0} pages, over the {MAX_PDF_PAGES}-page limit")]
    TooManyPages(usize),
}

/// Synchronous extraction interface. Callers always invoke it in a bounded
/// blocking worker and contain panics from third-party parsers.
pub trait PdfExtractor: Send + Sync {
    fn extract(&self, bytes: &[u8]) -> Result<PdfExtraction, PdfExtractionError>;

    /// Counts pages so a host attachment limit can be enforced before the PDF
    /// is attached. The default extracts the whole document to count them.
    fn page_count(&self, bytes: &[u8]) -> Result<usize, PdfExtractionError> {
        self.extract(bytes).map(|extraction| extraction.page_count)
    }
}

/// Pure-Rust native extractor selected for production: hayro reads each page's text in the order
/// the page draws it. An encrypted PDF reads when its user password is empty.
#[derive(Clone, Copy, Debug, Default)]
pub struct NativePdfExtractor;

impl PdfExtractor for NativePdfExtractor {
    fn extract(&self, bytes: &[u8]) -> Result<PdfExtraction, PdfExtractionError> {
        let OpenedPdf { pdf, object_count } = open(bytes)?;
        let page_count = pdf.pages().len();
        if page_count > MAX_PDF_PAGES {
            return Err(PdfExtractionError::TooManyPages(page_count));
        }
        if page_count.saturating_mul(object_count.max(1)) > MAX_PDF_WORK_UNITS {
            return Err(PdfExtractionError::TooComplex);
        }
        let title = pdf
            .metadata()
            .title
            .as_deref()
            .and_then(decode_text)
            .map(|title| title.chars().take(MAX_TITLE_CHARS).collect());
        let (text, truncated) = document_text(&pdf, MAX_EXTRACTED_TEXT_BYTES);
        Ok(PdfExtraction {
            text,
            title,
            page_count,
            truncated,
        })
    }

    fn page_count(&self, bytes: &[u8]) -> Result<usize, PdfExtractionError> {
        open(bytes).map(|opened| opened.pdf.pages().len())
    }
}

struct OpenedPdf {
    pdf: Pdf,
    object_count: usize,
}

/// Opens `bytes` within the input, object, and nesting limits. Opening comes before the object
/// count, so a file cut off before its end fails as truncated.
fn open(bytes: &[u8]) -> Result<OpenedPdf, PdfExtractionError> {
    if bytes.len() > MAX_PDF_INPUT_BYTES {
        return Err(PdfExtractionError::TooLarge);
    }
    let pdf = workcell_pdf_text::open(bytes.to_vec())?;
    let object_count = preflight_pdf(bytes)?;
    Ok(OpenedPdf { pdf, object_count })
}

/// Counts the objects in `bytes`, and refuses a file with more than [`MAX_PDF_OBJECTS`] or with
/// arrays and dictionaries nested deeper than [`MAX_PDF_STRUCTURE_DEPTH`].
fn preflight_pdf(bytes: &[u8]) -> Result<usize, PdfExtractionError> {
    let mut index = 0;
    let mut depth = 0_usize;
    let mut objects = 0_usize;
    while index < bytes.len() {
        match bytes[index] {
            b'%' => {
                index = bytes[index..]
                    .iter()
                    .position(|byte| matches!(byte, b'\r' | b'\n'))
                    .map_or(bytes.len(), |offset| index + offset + 1);
            }
            b'(' => skip_pdf_string(bytes, &mut index),
            b'<' if bytes.get(index + 1) != Some(&b'<') => skip_hex_string(bytes, &mut index),
            b'<' if bytes.get(index + 1) == Some(&b'<') => {
                depth = depth.saturating_add(1);
                index += 2;
            }
            b'>' if bytes.get(index + 1) == Some(&b'>') => {
                depth = depth.saturating_sub(1);
                index += 2;
            }
            b'[' => {
                depth = depth.saturating_add(1);
                index += 1;
            }
            b']' => {
                depth = depth.saturating_sub(1);
                index += 1;
            }
            _ if token_at(bytes, index, b"stream") => {
                index += b"stream".len();
                let Some(end) = find_bytes(&bytes[index..], b"endstream") else {
                    return Err(OpenError::Malformed.into());
                };
                index += end + b"endstream".len();
            }
            _ if token_at(bytes, index, b"obj") => {
                objects = objects.saturating_add(1);
                if objects > MAX_PDF_OBJECTS {
                    return Err(PdfExtractionError::TooComplex);
                }
                index += b"obj".len();
            }
            _ => index += 1,
        }
        if depth > MAX_PDF_STRUCTURE_DEPTH {
            return Err(PdfExtractionError::TooComplex);
        }
    }
    Ok(objects)
}

fn skip_pdf_string(bytes: &[u8], index: &mut usize) {
    let mut depth = 1_usize;
    *index += 1;
    while *index < bytes.len() && depth > 0 {
        match bytes[*index] {
            b'\\' => *index = (*index + 2).min(bytes.len()),
            b'(' => {
                depth += 1;
                *index += 1;
            }
            b')' => {
                depth -= 1;
                *index += 1;
            }
            _ => *index += 1,
        }
    }
}

fn skip_hex_string(bytes: &[u8], index: &mut usize) {
    *index += 1;
    while *index < bytes.len() && bytes[*index] != b'>' {
        *index += 1;
    }
    *index = (*index + 1).min(bytes.len());
}

fn token_at(bytes: &[u8], index: usize, token: &[u8]) -> bool {
    bytes.get(index..index + token.len()) == Some(token)
        && (index == 0 || is_pdf_delimiter(bytes[index - 1]))
        && bytes
            .get(index + token.len())
            .is_none_or(|byte| is_pdf_delimiter(*byte))
}

fn is_pdf_delimiter(byte: u8) -> bool {
    byte.is_ascii_whitespace()
        || matches!(
            byte,
            b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
        )
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preflight_rejects_excessive_object_count() {
        let mut bytes = b"%PDF-1.7\n".to_vec();
        for object in 0..=MAX_PDF_OBJECTS {
            bytes.extend_from_slice(format!("{object} 0 obj\nnull\nendobj\n").as_bytes());
        }
        assert_eq!(preflight_pdf(&bytes), Err(PdfExtractionError::TooComplex));
    }

    #[test]
    fn preflight_rejects_excessive_structure_depth() {
        let mut bytes = b"%PDF-1.7\n1 0 obj\n".to_vec();
        bytes.extend(std::iter::repeat_n(b'[', MAX_PDF_STRUCTURE_DEPTH + 1));
        bytes.extend(std::iter::repeat_n(b']', MAX_PDF_STRUCTURE_DEPTH + 1));
        bytes.extend_from_slice(b"\nendobj\n");
        assert_eq!(preflight_pdf(&bytes), Err(PdfExtractionError::TooComplex));
    }
}
