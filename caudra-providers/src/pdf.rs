//! A PDF the user attaches to a prompt: checked to be one, named after the
//! URI it came from, and given a page count for the model's page budget.

use std::io::Read;
use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use flate2::read::ZlibDecoder;
use thiserror::Error;

use crate::DocumentSource;
use crate::model::Model;

const MIB: usize = 1024 * 1024;
/// What one prompt's PDFs may total, decoded, so a request that carries them
/// stays well inside what providers accept.
pub const MAX_PROMPT_PDF_BYTES: usize = 16 * MIB;
/// [`MAX_PROMPT_PDF_BYTES`] as the base64 a prompt carries.
pub const MAX_PROMPT_PDF_BASE64: usize = MAX_PROMPT_PDF_BYTES.div_ceil(3) * 4;
pub const PDFS_TOO_LARGE: &str = "this prompt's PDFs are too large to send";
pub const PDF_PAGES_OVER_BUDGET: &str =
    "this prompt's PDFs have more pages than the model reads in one request";
/// Readers find the header anywhere in a file's first kilobyte.
pub const PDF_HEADER_WINDOW: usize = 1024;
/// What a page is taken to weigh when the size alone estimates the count.
/// Text pages usually weigh less, so the estimate errs high.
const ESTIMATED_PAGE_BYTES: usize = 64 * 1024;
const MAX_ESTIMATED_PAGES: usize = 10_000;
const PDF_MAGIC: &[u8] = b"%PDF-";
/// Object stream bytes one estimate inflates at most.
const MAX_INFLATED_BYTES: u64 = 8 * 1024 * 1024;
const TYPE_KEY: &[u8] = b"/Type";
const PAGE_TYPE: &[u8] = b"/Page";
const OBJECT_STREAM_TYPE: &[u8] = b"/ObjStm";
const STREAM_KEYWORD: &[u8] = b"stream";
const ENDSTREAM_KEYWORD: &[u8] = b"endstream";
/// The line ends a `stream` keyword may take before the stream's bytes.
const STREAM_LINE_ENDS: [&[u8]; 2] = [b"\r\n", b"\n"];
const NAME_DELIMITERS: &[u8] = b"()<>[]{}/%";
const PERCENT_ESCAPE_DIGITS: usize = 2;
const HEX_RADIX: u32 = 16;
const UNNAMED_PDF: &str = "document.pdf";

#[derive(Debug, Error)]
pub enum AttachedPdfError {
    #[error("the PDF is not valid base64: {0}")]
    Base64(#[from] base64::DecodeError),
    #[error("the file has no PDF header, so it is not a PDF")]
    NotPdf,
}

impl DocumentSource {
    /// The PDF `data`, base64 as a prompt carries it, that the user attached
    /// from `uri`, named after the URI's last segment.
    pub fn attached(uri: &str, data: &str) -> Result<Self, AttachedPdfError> {
        let bytes = BASE64.decode(data)?;
        Self::checked(uri, &bytes, || Arc::from(data))
    }

    /// The PDF `bytes` the user attached from `uri`, as [`Self::attached`]
    /// takes one already encoded.
    pub fn attached_bytes(uri: &str, bytes: &[u8]) -> Result<Self, AttachedPdfError> {
        Self::checked(uri, bytes, || Arc::from(BASE64.encode(bytes)))
    }

    fn checked(
        uri: &str,
        bytes: &[u8],
        data: impl FnOnce() -> Arc<str>,
    ) -> Result<Self, AttachedPdfError> {
        if !has_pdf_header(bytes) {
            return Err(AttachedPdfError::NotPdf);
        }
        Ok(Self {
            url: uri.to_owned(),
            filename: Some(file_name(uri)),
            page_count: estimate_pages(bytes),
            stored: None,
            data: Some(data()),
        })
    }
}

/// Whether `bytes`, a whole file or at least its first
/// [`PDF_HEADER_WINDOW`] bytes, holds a PDF header.
pub fn has_pdf_header(bytes: &[u8]) -> bool {
    bytes[..bytes.len().min(PDF_HEADER_WINDOW)]
        .windows(PDF_MAGIC.len())
        .any(|window| window == PDF_MAGIC)
}

/// Why a prompt cannot send PDFs that total more than
/// [`MAX_PROMPT_PDF_BYTES`].
pub fn pdfs_too_large() -> String {
    format!(
        "{PDFS_TOO_LARGE}: together they may total {} MiB",
        MAX_PROMPT_PDF_BYTES / MIB
    )
}

/// Why `model` cannot take a prompt's PDFs of about `pages` pages in one
/// request, when it reads PDFs but fewer pages than that. A model that reads
/// no PDF gets a note for each instead, so it refuses none.
pub fn pdf_pages_over_budget(pages: usize, model: &Model) -> Option<String> {
    let budget = model.pdf_page_budget();
    (model.supports_pdf && pages > budget).then(|| {
        format!(
            "{PDF_PAGES_OVER_BUDGET}: about {pages} pages, and {} reads at most {budget}",
            model.id
        )
    })
}

/// The pages `pdf` is taken to hold, erring high so a PDF too long for the
/// model is refused rather than counted short. No PDF parser is in reach
/// here, so this is an estimate: the page objects the file declares, read
/// through object streams compressed with Flate too, which counts a page an
/// incremental update rewrote twice. When some object stream does not inflate
/// whole, or no page object turns up, the count may be short, so the size at
/// [`ESTIMATED_PAGE_BYTES`] a page sets a floor. The result lies between 1
/// and [`MAX_ESTIMATED_PAGES`].
fn estimate_pages(pdf: &[u8]) -> usize {
    let (stream_pages, streams_whole) = object_stream_pages(pdf);
    let counted = page_objects(pdf) + stream_pages;
    let estimate = if counted == 0 || !streams_whole {
        counted.max(pdf.len().div_ceil(ESTIMATED_PAGE_BYTES))
    } else {
        counted
    };
    estimate.clamp(1, MAX_ESTIMATED_PAGES)
}

/// Each `/Type /Page`, which `/Type /Pages` is not.
fn page_objects(bytes: &[u8]) -> usize {
    ends_of(bytes, TYPE_KEY)
        .filter(|&end| {
            let value = bytes[end..].trim_ascii_start();
            value
                .strip_prefix(PAGE_TYPE)
                .is_some_and(|rest| rest.first().is_none_or(|&byte| ends_name(byte)))
        })
        .count()
}

/// The page objects inside the object streams of `pdf`, inflating at most
/// [`MAX_INFLATED_BYTES`] in all, and whether every stream inflated whole.
fn object_stream_pages(pdf: &[u8]) -> (usize, bool) {
    let mut left = MAX_INFLATED_BYTES;
    let mut pages = 0;
    for marker in ends_of(pdf, OBJECT_STREAM_TYPE) {
        let Some(keyword) = ends_of(&pdf[marker..], STREAM_KEYWORD).next() else {
            return (pages, false);
        };
        let after = &pdf[marker + keyword..];
        let body = STREAM_LINE_ENDS
            .iter()
            .find_map(|line_end| after.strip_prefix(*line_end))
            .unwrap_or(after);
        let body = ends_of(body, ENDSTREAM_KEYWORD)
            .next()
            .map_or(body, |end| &body[..end - ENDSTREAM_KEYWORD.len()]);
        let mut inflated = Vec::new();
        let read = ZlibDecoder::new(body).take(left).read_to_end(&mut inflated);
        pages += page_objects(&inflated);
        left = left.saturating_sub(inflated.len() as u64);
        if read.is_err() || left == 0 {
            return (pages, false);
        }
    }
    (pages, true)
}

/// Where each occurrence of `needle` in `haystack` ends.
fn ends_of<'a>(haystack: &'a [u8], needle: &'a [u8]) -> impl Iterator<Item = usize> + 'a {
    haystack
        .windows(needle.len())
        .enumerate()
        .filter(move |(_, window)| *window == needle)
        .map(move |(start, _)| start + needle.len())
}

fn ends_name(byte: u8) -> bool {
    byte.is_ascii_whitespace() || NAME_DELIMITERS.contains(&byte)
}

/// The last segment of `uri`, percent-decoded.
fn file_name(uri: &str) -> String {
    let segment = uri.rsplit(['/', ':']).next().unwrap_or_default();
    let mut bytes = Vec::with_capacity(segment.len());
    let mut rest = segment.as_bytes();
    while let Some((&byte, tail)) = rest.split_first() {
        let escaped = (byte == b'%')
            .then(|| tail.get(..PERCENT_ESCAPE_DIGITS))
            .flatten()
            .and_then(|hex| u8::from_str_radix(str::from_utf8(hex).ok()?, HEX_RADIX).ok());
        match escaped {
            Some(decoded) => {
                bytes.push(decoded);
                rest = &tail[PERCENT_ESCAPE_DIGITS..];
            }
            None => {
                bytes.push(byte);
                rest = tail;
            }
        }
    }
    let name = String::from_utf8_lossy(&bytes).trim().to_owned();
    if name.is_empty() {
        UNNAMED_PDF.to_owned()
    } else {
        name
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use test_case::test_case;

    use super::*;

    const PAGE: &str = "<< /Type /Page /Parent 2 0 R >>";
    const COMPACT_PAGE: &str = "<</Type/Page/Parent 2 0 R>>";
    const PAGE_TREE: &str = "<< /Type /Pages /Kids [3 0 R] /Count 1 >>";

    fn pdf(objects: &[&str]) -> Vec<u8> {
        let mut pdf = b"%PDF-1.7\n".to_vec();
        for (number, object) in objects.iter().enumerate() {
            pdf.extend_from_slice(format!("{number} 0 obj\n{object}\nendobj\n").as_bytes());
        }
        pdf
    }

    fn object_stream(objects: &[&str]) -> Vec<u8> {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(objects.join("\n").as_bytes()).unwrap();
        stream_pdf(&encoder.finish().unwrap())
    }

    fn stream_pdf(body: &[u8]) -> Vec<u8> {
        let mut pdf =
            b"%PDF-1.7\n1 0 obj\n<< /Type /ObjStm /Filter /FlateDecode >>\nstream\n".to_vec();
        pdf.extend_from_slice(body);
        pdf.extend_from_slice(b"\nendstream\nendobj\n");
        pdf
    }

    fn padded(mut pdf: Vec<u8>, pages: usize) -> Vec<u8> {
        pdf.resize((pages - 1) * ESTIMATED_PAGE_BYTES + 1, b' ');
        pdf
    }

    #[test_case(&pdf(&[PAGE_TREE, PAGE, PAGE, COMPACT_PAGE]), 3 ; "plain_page_objects_but_not_the_tree")]
    #[test_case(&object_stream(&[PAGE_TREE, PAGE, COMPACT_PAGE, PAGE, PAGE]), 4 ; "pages_inside_a_compressed_object_stream")]
    #[test_case(&padded(pdf(&[PAGE]), 6), 1 ; "a_heavy_page_is_still_one")]
    #[test_case(&pdf(&[]), 1 ; "no_page_found_is_still_one")]
    fn page_objects_are_counted(pdf: &[u8], expected: usize) {
        assert_eq!(estimate_pages(pdf), expected);
    }

    #[test_case(padded(pdf(&[]), 6) ; "no_page_object")]
    #[test_case(padded(stream_pdf(b"not deflated"), 6) ; "an_object_stream_that_does_not_inflate")]
    fn an_unsure_count_takes_the_size_as_a_floor(pdf: Vec<u8>) {
        assert_eq!(estimate_pages(&pdf), 6);
    }

    #[test]
    fn the_estimate_is_clamped() {
        let pages = vec![PAGE; MAX_ESTIMATED_PAGES + 1];
        assert_eq!(estimate_pages(&pdf(&pages)), MAX_ESTIMATED_PAGES);
    }

    #[test_case("attachment:0c1d/Q3%20report.pdf", "Q3 report.pdf" ; "percent_encoded_segment")]
    #[test_case("attachment:report.pdf", "report.pdf" ; "after_the_scheme")]
    #[test_case("attachment:0c1d/", UNNAMED_PDF ; "no_name")]
    #[test_case("attachment:0c1d/100%25.pdf", "100%.pdf" ; "an_escaped_percent")]
    #[test_case("attachment:0c1d/50%.pdf", "50%.pdf" ; "a_bare_percent")]
    fn an_attached_pdf_is_named_after_its_uri(uri: &str, expected: &str) {
        let data = BASE64.encode(pdf(&[PAGE]));
        let document = DocumentSource::attached(uri, &data).unwrap();
        assert_eq!(document.filename.as_deref(), Some(expected));
        assert_eq!(document.url, uri);
        assert_eq!(document.page_count, 1);
        assert_eq!(document.data.as_deref(), Some(data.as_str()));
    }

    #[test_case("not base64!", false ; "invalid_base64")]
    #[test_case("aGVsbG8=", true ; "no_pdf_header")]
    fn what_is_not_a_pdf_is_refused(data: &str, decodes: bool) {
        let refused = DocumentSource::attached("attachment:x.pdf", data).unwrap_err();
        assert_eq!(matches!(refused, AttachedPdfError::NotPdf), decodes);
    }
}
