//! Exports of a worktree's drawings as slide decks: a PDF, a PNG of one page, or a zip of PNGs.

use std::io::{Cursor, Write};
use std::path::Path as FilePath;
use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use caudra_browser::deck_export::{ExportFormat, ExportOptions, Exported};
use http::header::{CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS};
use http::{HeaderValue, StatusCode};
use serde::Deserialize;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use super::files::hash;
use super::{Access, ApiError, run};
use crate::browser::ExportError;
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
const PDF_TYPE: &str = "application/pdf";
const PNG_TYPE: &str = "image/png";
const ZIP_TYPE: &str = "application/zip";
const PDF_EXTENSION: &str = "pdf";
const ZIP_EXTENSION: &str = "zip";
const UNNAMED: &str = "drawing";
const NO_STORE: &str = "no-store";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ExportRequest {
    path: String,
    /// The hash of the file the client shows, which the export refuses once the file changed.
    #[serde(default)]
    hash: Option<String>,
    #[serde(default)]
    options: ExportOptions,
}

/// Exports the drawing at `path` as its slides, in the project's browser.
pub(super) async fn export(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Json(request): Json<ExportRequest>,
) -> Result<Response, ApiError> {
    let ExportRequest {
        path,
        hash: expected,
        options,
    } = request;
    let options = options.checked().map_err(ApiError::bad)?;
    let format = options.format;
    let stem = FilePath::new(&path)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(UNNAMED)
        .to_owned();
    let (drawing, project) = run(Arc::clone(&state), id, Access::Read, move |root, _| {
        let bytes = root.read_whole(&path)?;
        if expected.is_some_and(|expected| expected != hash(&bytes)) {
            return Err(ApiError::new(StatusCode::CONFLICT, CHANGED));
        }
        let drawing = String::from_utf8(bytes)
            .map_err(|_| ApiError::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, NOT_TEXT))?;
        let project = project_id(root.path())
            .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, NO_PROJECT))?;
        Ok((drawing, project))
    })
    .await?;
    let exported = state
        .projects
        .browsers()
        .export_drawing(&project, &drawing, options)
        .await
        .map_err(refused)?;
    let (content_type, name, bytes) = match format {
        ExportFormat::Pdf => (
            PDF_TYPE,
            format!("{stem}.{PDF_EXTENSION}"),
            decoded(exported.pdf.as_deref())?,
        ),
        ExportFormat::Png => match exported.pages.as_slice() {
            [page] => (PNG_TYPE, page.png_name(), decoded(page.png.as_deref())?),
            _ => (
                ZIP_TYPE,
                format!("{stem}.{ZIP_EXTENSION}"),
                zipped(&exported)?,
            ),
        },
    };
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

fn refused(error: ExportError) -> ApiError {
    match error {
        ExportError::Unavailable(message) => ApiError {
            reason: Some(EXPORT_UNAVAILABLE),
            ..ApiError::new(StatusCode::SERVICE_UNAVAILABLE, message)
        },
        ExportError::Failed(message) => ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, message),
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
