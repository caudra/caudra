//! Exports of a worktree's drawings as slide decks: a PDF, a PNG of one page, or a zip of PNGs.

use std::io::{Cursor, Write};
use std::path::Path as FilePath;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use caudra_browser::deck_export::{self, ExportFormat, ExportOptions, Exported};
use http::header::{CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS};
use http::{HeaderValue, StatusCode};
use serde::Deserialize;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use super::files::hash;
use super::{Access, ApiError, run};
use crate::browser::{ExportError, export_drawing};
use crate::lifetime::Lifetime;
use crate::node::NodeState;
use crate::projects::project_id;
use crate::routes::{NO_SNIFF, attachment};

pub(super) const CHANGED: &str =
    "The drawing changed since it was read; reload it and export again";
pub(super) const NOT_TEXT: &str = "The drawing is not UTF-8 text";
pub(super) const NO_PROJECT: &str = "The drawing is in no project";
const NO_OUTPUT: &str = "The browser answered without the export";
/// What a client that falls back to printing in its own page reads from a 503.
pub(super) const EXPORT_UNAVAILABLE: &str = "export_unavailable";
/// What a client reads from a 429 while the project or the server exports already.
pub(super) const EXPORT_BUSY: &str = "export_busy";
const PDF_TYPE: &str = "application/pdf";
const PNG_TYPE: &str = "image/png";
const ZIP_TYPE: &str = "application/zip";
const PDF_EXTENSION: &str = "pdf";
const ZIP_EXTENSION: &str = "zip";
const UNNAMED: &str = "drawing";
const NO_STORE: &str = "no-store";
/// How long an export holds the connection open: past [`deck_export::EXPORT_DEADLINE`], so a cold
/// browser start and a long deck answer within the export's own deadline, and the reply reports it.
const EXPORT_LIFETIME: Duration = Duration::from_secs(95);
const _: () = assert!(EXPORT_LIFETIME.as_secs() > deck_export::EXPORT_DEADLINE.as_secs());

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ExportRequest {
    path: String,
    /// The hash of the file the client shows, which the export refuses once the file changed.
    #[serde(default)]
    hash: Option<String>,
    #[serde(default)]
    options: ExportOptions,
    /// Whether PNGs come in a zip however many pages they are, rather than one page as its PNG.
    #[serde(default)]
    zip: bool,
}

/// Exports the drawing at `path` as its slides, in the project's browser.
pub(super) async fn export(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Extension(lifetime): Extension<Lifetime>,
    Json(request): Json<ExportRequest>,
) -> Result<Response, ApiError> {
    let _hold = lifetime.hold(EXPORT_LIFETIME);
    let ExportRequest {
        path,
        hash: expected,
        options,
        zip,
    } = request;
    let options = options.checked().map_err(ApiError::bad)?;
    let format = options.format;
    let stem = FilePath::new(&path)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(UNNAMED)
        .to_owned();
    let (slot, drawing, project) = run(Arc::clone(&state), id, Access::Read, move |root, _| {
        let project = project_id(root.path())
            .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, NO_PROJECT))?;
        let slot = deck_export::admit(&project).map_err(|error| refused(error.into()))?;
        let bytes = root.read_whole(&path)?;
        if expected.is_some_and(|expected| expected != hash(&bytes)) {
            return Err(ApiError::new(StatusCode::CONFLICT, CHANGED));
        }
        let drawing = String::from_utf8(bytes)
            .map_err(|_| ApiError::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, NOT_TEXT))?;
        Ok((slot, drawing, project))
    })
    .await?;
    let browsers = state.projects.browsers();
    let exported = export_drawing(&slot, browsers.supervisor(&project), &drawing, options)
        .await
        .map_err(refused)?;
    let Download {
        content_type,
        name,
        bytes,
    } = download(&exported, format, zip, &stem)?;
    let disposition = attachment(&name).map_err(ApiError::bad)?;
    Ok((
        [
            (CONTENT_TYPE, HeaderValue::from_static(content_type)),
            (CONTENT_DISPOSITION, disposition),
            (CACHE_CONTROL, HeaderValue::from_static(NO_STORE)),
            (X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static(NO_SNIFF)),
        ],
        bytes,
    )
        .into_response())
}

/// What an export downloads as: its type, its file name, and its bytes.
struct Download {
    content_type: &'static str,
    name: String,
    bytes: Vec<u8>,
}

/// The file `exported` downloads as in `format`, named after the drawing's `stem`: a PDF, the PNG
/// of its one page unless `zip` asks for a zip, or a zip of every page's PNG.
fn download(
    exported: &Exported,
    format: ExportFormat,
    zip: bool,
    stem: &str,
) -> Result<Download, ApiError> {
    let (content_type, name, bytes) = match format {
        ExportFormat::Pdf => (
            PDF_TYPE,
            format!("{stem}.{PDF_EXTENSION}"),
            decoded(exported.pdf.as_deref())?,
        ),
        ExportFormat::Png => match exported.pages.as_slice() {
            [page] if !zip => (PNG_TYPE, page.png_name(), decoded(page.png.as_deref())?),
            _ => (
                ZIP_TYPE,
                format!("{stem}.{ZIP_EXTENSION}"),
                zipped(exported)?,
            ),
        },
    };
    Ok(Download {
        content_type,
        name,
        bytes,
    })
}

fn refused(error: ExportError) -> ApiError {
    match error {
        ExportError::Unavailable(message) => ApiError {
            reason: Some(EXPORT_UNAVAILABLE),
            ..ApiError::new(StatusCode::SERVICE_UNAVAILABLE, message)
        },
        ExportError::Failed(message) => ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, message),
        ExportError::Busy(message) => ApiError {
            reason: Some(EXPORT_BUSY),
            ..ApiError::new(StatusCode::TOO_MANY_REQUESTS, message)
        },
    }
}

fn decoded(encoded: Option<&str>) -> Result<Vec<u8>, ApiError> {
    let encoded = encoded.ok_or_else(|| ApiError::new(StatusCode::BAD_GATEWAY, NO_OUTPUT))?;
    STANDARD
        .decode(encoded)
        .map_err(|error| ApiError::new(StatusCode::BAD_GATEWAY, error))
}

/// Each page's PNG, stored as it is, under the page's PNG name.
fn zipped(exported: &Exported) -> Result<Vec<u8>, ApiError> {
    let failed =
        |error: zip::result::ZipError| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error);
    let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for page in &exported.pages {
        zip.start_file(page.png_name(), stored).map_err(failed)?;
        zip.write_all(&decoded(page.png.as_deref())?)
            .map_err(|error| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    }
    Ok(zip.finish().map_err(failed)?.into_inner())
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Read};

    use caudra_browser::deck_export::ExportedPage;
    use test_case::test_case;
    use zip::ZipArchive;

    use super::*;

    const STEM: &str = "talk";
    const FIRST: &[u8] = b"first png";
    const SECOND: &[u8] = b"second png";
    const PDF: &[u8] = b"%PDF-";

    fn exported(pngs: &[&[u8]]) -> Exported {
        Exported {
            pages: pngs
                .iter()
                .zip(1..)
                .map(|(png, number)| ExportedPage {
                    number,
                    title: format!("Slide {number}"),
                    step: None,
                    width: 1,
                    height: 1,
                    png: Some(STANDARD.encode(png)),
                    left_out: Vec::new(),
                })
                .collect(),
            pdf: Some(STANDARD.encode(PDF)),
        }
    }

    fn entries(zip: &[u8]) -> Vec<(String, Vec<u8>)> {
        let mut archive = ZipArchive::new(Cursor::new(zip)).unwrap();
        (0..archive.len())
            .map(|index| {
                let mut entry = archive.by_index(index).unwrap();
                let mut bytes = Vec::new();
                entry.read_to_end(&mut bytes).unwrap();
                (entry.name().unwrap().into_owned(), bytes)
            })
            .collect()
    }

    #[test]
    fn a_pdf_downloads_named_after_the_drawing() {
        let download = download(&exported(&[FIRST]), ExportFormat::Pdf, true, STEM).unwrap();

        assert_eq!(
            (download.content_type, download.name, download.bytes),
            (PDF_TYPE, format!("{STEM}.{PDF_EXTENSION}"), PDF.to_vec())
        );
    }

    #[test]
    fn one_png_downloads_as_itself_named_as_its_page() {
        let exported = exported(&[FIRST]);

        let download = download(&exported, ExportFormat::Png, false, STEM).unwrap();

        assert_eq!(
            (download.content_type, download.name, download.bytes),
            (PNG_TYPE, exported.pages[0].png_name(), FIRST.to_vec())
        );
    }

    #[test_case(&[FIRST], true ; "one_png_asked_for_in_a_zip")]
    #[test_case(&[FIRST, SECOND], false ; "pngs_of_several_pages")]
    fn pngs_download_in_a_zip_each_named_as_its_page(pngs: &[&[u8]], zip: bool) {
        let exported = exported(pngs);

        let download = download(&exported, ExportFormat::Png, zip, STEM).unwrap();

        assert_eq!(
            (download.content_type, download.name),
            (ZIP_TYPE, format!("{STEM}.{ZIP_EXTENSION}"))
        );
        let expected: Vec<(String, Vec<u8>)> = exported
            .pages
            .iter()
            .zip(pngs)
            .map(|(page, png)| (page.png_name(), png.to_vec()))
            .collect();
        assert_eq!(entries(&download.bytes), expected);
    }
}
