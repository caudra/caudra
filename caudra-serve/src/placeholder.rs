use axum::Router;
use axum::body::Bytes;
use axum::response::Html;
use axum::routing::get;
use caudra_browser::deck_export::PrintAssets;
use http::header::CONTENT_TYPE;

const PAGE_PATH: &str = "/";
pub(crate) const SCRIPT_PATH: &str = "/placeholder.js";
const STYLE_PATH: &str = "/placeholder.css";
const PAGE: &str = include_str!("placeholder/index.html");
const SCRIPT: &str = include_str!("placeholder/placeholder.js");
const STYLE: &str = include_str!("placeholder/placeholder.css");
const JAVASCRIPT: &str = "text/javascript; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";

/// A build without the web UI embeds no build to name.
pub(crate) fn web_ui_build() -> Option<&'static str> {
    None
}

/// A build without the web UI has no drawing print page to export decks with.
pub(crate) fn print_assets() -> Option<PrintAssets> {
    None
}

/// A build without the web UI embeds none of its files.
pub(crate) fn web_ui_file(_relative: &str) -> Option<Bytes> {
    None
}

/// The page a build without the `web-ui` feature serves in place of the web UI.
pub(crate) fn pages<S: Clone + Send + Sync + 'static>(router: Router<S>) -> Router<S> {
    router
        .route(PAGE_PATH, get(Html(PAGE)))
        .route(SCRIPT_PATH, get(([(CONTENT_TYPE, JAVASCRIPT)], SCRIPT)))
        .route(STYLE_PATH, get(([(CONTENT_TYPE, CSS)], STYLE)))
}
