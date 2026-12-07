use std::borrow::Cow;
use std::collections::HashMap;
use std::io::Read;
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError};

use axum::body::Bytes;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Router};
use caudra_browser::deck_export::{Asset, ENTRY, PrintAssets};
use flate2::read::GzDecoder;
use http::header::{
    ACCEPT_ENCODING, ALLOW, CACHE_CONTROL, CONTENT_ENCODING, CONTENT_LENGTH,
    CONTENT_SECURITY_POLICY, CONTENT_TYPE, VARY,
};
use http::{HeaderMap, HeaderValue, Method, StatusCode, Uri};
use include_dir::{Dir, File, include_dir};

use crate::auth::{random_token, request_host};
use crate::connect::OffersHttp3;
use crate::routes::ONLY_OWN_RESOURCES;
use crate::stamp::STAMP_FILE;

/// The web UI `build.rs` built with bun or took from `CAUDRA_WEB_UI_DIST`.
static WEB_UI: Dir<'static> = include_dir!("$CAUDRA_WEB_UI_EMBED");
/// Embedded on its own so a build without it fails to compile.
const INDEX_PAGE: &str = include_str!(concat!(env!("CAUDRA_WEB_UI_EMBED"), "/index.html"));
/// What `web/index.html` holds where each load's style nonce goes.
const NONCE_PLACEHOLDER: &str = "__CAUDRA_STYLE_NONCE__";
/// What `web/index.html` holds where the embedded build's stamp goes, which
/// the page compares with the one the server reports to notice a rebuild.
const BUILD_PLACEHOLDER: &str = "__CAUDRA_WEB_UI_BUILD__";
/// What `web/index.html` holds where [`HTTP3_OFFERED`] goes when the page
/// may open its sockets over WebTransport.
const HTTP3_PLACEHOLDER: &str = "__CAUDRA_HTTP3__";
const HTTP3_OFFERED: &str = "on";
const INDEX: &str = "index.html";
/// Vite names every file here after a hash of its contents.
const HASHED_DIR: &str = "assets/";
const SERVER_ROUTES: [&str; 7] = [
    "/api",
    "/apps",
    "/auth",
    "/f",
    "/link",
    "/mail",
    "/remote-media",
];
const HASHED: &str = "public, max-age=31536000, immutable";
const REVALIDATE: &str = "no-cache";
const READS: &str = "GET, HEAD";
const HTML: &str = "text/html; charset=utf-8";
const JAVASCRIPT: &str = "text/javascript; charset=utf-8";
const OCTET_STREAM: &str = "application/octet-stream";
const WEB_MANIFEST: &str = "application/manifest+json";
const GZIP: &str = "gzip";
const GZIP_SUFFIX: &str = ".gz";
const ENCODING_VARY: &str = "Accept-Encoding";
const WILDCARD: &str = "*";
const QUALITY: &str = "q";
const MAX_QUALITY_DECIMALS: usize = 3;
/// A gzip member ends with the length of what it holds, modulo 2^32, in
/// these many bytes: exact for every asset under 4 GiB.
const GZIP_SIZE_BYTES: usize = 4;
/// The page's own scripts, which may compile WebAssembly: xterm's image addon
/// decodes pictures with it, and the spreadsheet viewer runs IronCalc in it.
const PAGE_SCRIPTS: &str = "script-src 'self' 'wasm-unsafe-eval'";
/// Images and media the page made itself from bytes it fetched with its
/// token: a binary diff draws each side from a `blob:` URL, an SVG side from a
/// `data:` URL, and plays a revision's audio or video from a `blob:` URL. Only
/// the page's own script mints these, and neither runs script in an `<img>`.
const PAGE_IMAGES: &str = "img-src 'self' blob: data:";
const PAGE_MEDIA: &str = "media-src 'self' blob:";
const CONTENT_TYPES: [(&str, &str); 14] = [
    ("html", HTML),
    ("js", JAVASCRIPT),
    ("mjs", JAVASCRIPT),
    ("css", "text/css; charset=utf-8"),
    ("json", "application/json"),
    ("map", "application/json"),
    ("txt", "text/plain; charset=utf-8"),
    ("xml", "application/xml"),
    ("wasm", "application/wasm"),
    ("webmanifest", WEB_MANIFEST),
    ("svg", "image/svg+xml"),
    ("png", "image/png"),
    ("ico", "image/x-icon"),
    ("woff2", "font/woff2"),
];

/// Where one asset's inflated copy lands, once: `None` when it failed to
/// inflate.
type Inflated = Arc<OnceLock<Option<Bytes>>>;

/// Each gzip-only asset inflated at most once, for the clients that refuse
/// gzip, and kept: the copies never outgrow the embedded set, however many
/// requests ask. A slot of its own per asset lets one inflate while others
/// are served.
static INFLATED: LazyLock<Mutex<HashMap<&'static Path, Inflated>>> = LazyLock::new(Mutex::default);
#[cfg(test)]
static INFLATIONS: LazyLock<Mutex<HashMap<&'static Path, usize>>> = LazyLock::new(Mutex::default);

/// The web UI answers every path the server's own routes leave, so a deep
/// link such as `/sessions/<id>` loads the app, which routes it.
pub(crate) fn pages<S: Clone + Send + Sync + 'static>(router: Router<S>) -> Router<S> {
    router.fallback(serve)
}

async fn serve(
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    offers: Option<Extension<OffersHttp3>>,
) -> Response {
    let http3 = offers.is_some();
    let path = uri.path();
    if path.is_empty() || is_server_route(path) {
        return StatusCode::NOT_FOUND.into_response();
    }
    if method != Method::GET && method != Method::HEAD {
        return (StatusCode::METHOD_NOT_ALLOWED, [(ALLOW, READS)]).into_response();
    }
    let relative = path.trim_start_matches('/');
    // Compared as paths, the way `get_file` matches, so `index.html/.` is the
    // page too and never the file with its nonce placeholder.
    if [INDEX, STAMP_FILE]
        .map(Path::new)
        .contains(&Path::new(relative))
    {
        return index(&uri, &headers, http3);
    }
    asset(
        WEB_UI.get_file(relative),
        WEB_UI.get_file(format!("{relative}{GZIP_SUFFIX}")),
        relative,
        &method,
        &headers,
    )
    .unwrap_or_else(|| {
        if relative.starts_with(HASHED_DIR) {
            StatusCode::NOT_FOUND.into_response()
        } else {
            index(&uri, &headers, http3)
        }
    })
}

fn is_server_route(path: &str) -> bool {
    SERVER_ROUTES.iter().any(|route| {
        path.strip_prefix(route)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    })
}

fn accepts_gzip(headers: &HeaderMap) -> bool {
    let mut gzip = None;
    let mut wildcard = None;
    for value in headers.get_all(ACCEPT_ENCODING) {
        let Ok(value) = value.to_str() else { continue };
        for encoding in value.split(',') {
            let mut parts = encoding.split(';');
            let token = parts.next().unwrap_or_default().trim();
            let target = if token.eq_ignore_ascii_case(GZIP) {
                &mut gzip
            } else if token == WILDCARD {
                &mut wildcard
            } else {
                continue;
            };
            let allowed = match (parts.next(), parts.next()) {
                (None, None) => true,
                (Some(parameter), None) => {
                    parameter.split_once('=').is_some_and(|(name, value)| {
                        name.trim().eq_ignore_ascii_case(QUALITY) && positive_quality(value.trim())
                    })
                }
                _ => false,
            };
            *target = Some(target.unwrap_or(true) && allowed);
        }
    }
    gzip.or(wildcard).unwrap_or(false)
}

fn positive_quality(value: &str) -> bool {
    let (whole, fraction) = value.split_once('.').unwrap_or((value, ""));
    if fraction.len() > MAX_QUALITY_DECIMALS || !fraction.bytes().all(|byte| byte.is_ascii_digit())
    {
        return false;
    }
    match whole {
        "0" => fraction.bytes().any(|byte| byte != b'0'),
        "1" => fraction.bytes().all(|byte| byte == b'0'),
        _ => false,
    }
}

fn asset(
    raw: Option<&'static File<'static>>,
    gzip: Option<&'static File<'static>>,
    relative: &str,
    method: &Method,
    headers: &HeaderMap,
) -> Option<Response> {
    let encoded = accepts_gzip(headers);
    let (file, compressed) = match (raw, gzip) {
        (_, Some(file)) if encoded => (file, true),
        (Some(file), _) => (file, false),
        (None, Some(file)) => (file, true),
        (None, None) => return None,
    };
    let cache = if relative.starts_with(HASHED_DIR) {
        HASHED
    } else {
        REVALIDATE
    };
    let content_type = content_type(relative);
    let mut response = match (compressed && !encoded, *method == Method::HEAD) {
        (true, true) => [(CONTENT_LENGTH, inflated_length(file.contents()))].into_response(),
        (true, false) => match inflated(file) {
            Some(bytes) => bytes.into_response(),
            None => return Some(StatusCode::INTERNAL_SERVER_ERROR.into_response()),
        },
        (false, _) => file.contents().into_response(),
    };
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(CACHE_CONTROL, HeaderValue::from_static(cache));
    if gzip.is_some() {
        headers.insert(VARY, HeaderValue::from_static(ENCODING_VARY));
    }
    if compressed && encoded {
        headers.insert(CONTENT_ENCODING, HeaderValue::from_static(GZIP));
    }
    Some(response)
}

fn content_type(relative: &str) -> &'static str {
    Path::new(relative)
        .extension()
        .and_then(|extension| extension.to_str())
        .and_then(|extension| CONTENT_TYPES.iter().find(|(known, _)| *known == extension))
        .map_or(OCTET_STREAM, |(_, content_type)| content_type)
}

/// The drawing print page and the built files it loads, inflated, for a deck export's tab; none
/// when the embedded build has no print page.
pub(crate) fn print_assets() -> Option<PrintAssets> {
    WEB_UI.get_file(ENTRY)?;
    Some(Arc::new(print_asset))
}

fn print_asset(relative: &str) -> Option<Asset> {
    let bytes = match WEB_UI.get_file(relative) {
        Some(file) => Cow::Borrowed(file.contents()),
        None => {
            Cow::Owned(inflated(WEB_UI.get_file(format!("{relative}{GZIP_SUFFIX}"))?)?.to_vec())
        }
    };
    Some(Asset {
        content_type: content_type(relative),
        bytes,
    })
}

/// The bytes of the embedded web UI's file at `relative`, inflated when only its gzip is
/// embedded.
pub(crate) fn web_ui_file(relative: &str) -> Option<Bytes> {
    match WEB_UI.get_file(relative) {
        Some(file) => Some(Bytes::from_static(file.contents())),
        None => inflated(WEB_UI.get_file(format!("{relative}{GZIP_SUFFIX}"))?),
    }
}

/// What `file` inflates to, from [`INFLATED`].
fn inflated(file: &'static File<'static>) -> Option<Bytes> {
    let slot = Arc::clone(
        INFLATED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(file.path())
            .or_default(),
    );
    slot.get_or_init(|| {
        #[cfg(test)]
        {
            *INFLATIONS
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(file.path())
                .or_default() += 1;
        }
        let mut bytes = Vec::new();
        match GzDecoder::new(file.contents()).read_to_end(&mut bytes) {
            Ok(_) => Some(Bytes::from(bytes)),
            Err(error) => {
                tracing::error!(%error, path = %file.path().display(), "could not decompress web UI asset");
                None
            }
        }
    })
    .clone()
}

/// The length `gzip` inflates to, from its trailer.
fn inflated_length(gzip: &[u8]) -> u32 {
    gzip.last_chunk::<GZIP_SIZE_BYTES>()
        .map_or(0, |size| u32::from_le_bytes(*size))
}

/// Each load gets a fresh style nonce. Radix's scroll lock adds a `<style>`
/// element while a sheet is open, and the page hands the nonce from its
/// `csp-nonce` meta tag to it, so only those styles pass, never inline ones an
/// attacker could inject without the nonce.
fn index(uri: &Uri, headers: &HeaderMap, http3: bool) -> Response {
    let nonce = match random_token() {
        Ok(nonce) => nonce,
        Err(error) => {
            tracing::error!(%error, "no style nonce for the page");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    let host = request_host(uri, headers);
    let mut response = (
        [(CONTENT_TYPE, HTML), (CACHE_CONTROL, REVALIDATE)],
        page(&nonce, http3),
    )
        .into_response();
    if let Ok(policy) = HeaderValue::from_str(&page_policy(host, &nonce)) {
        response
            .headers_mut()
            .insert(CONTENT_SECURITY_POLICY, policy);
    }
    response
}

fn page(nonce: &str, http3: bool) -> String {
    INDEX_PAGE
        .replace(NONCE_PLACEHOLDER, nonce)
        .replace(BUILD_PLACEHOLDER, web_ui_build().unwrap_or_default())
        .replace(HTTP3_PLACEHOLDER, if http3 { HTTP3_OFFERED } else { "" })
}

/// The stamp of the embedded web UI, which names the sources and version it
/// was built from.
pub(crate) fn web_ui_build() -> Option<&'static str> {
    WEB_UI
        .get_file(STAMP_FILE)
        .and_then(File::contents_utf8)
        .map(str::trim)
}

/// The page may open a WebSocket back to the host it came from. `'self'`
/// covers that in current browsers, and the explicit sources cover older
/// ones. The host passed the loopback check before this handler ran.
fn page_policy(host: Option<&str>, nonce: &str) -> String {
    let mut policy = format!(
        "{ONLY_OWN_RESOURCES}; {PAGE_SCRIPTS}; {PAGE_IMAGES}; {PAGE_MEDIA}; style-src 'self' 'nonce-{nonce}'"
    );
    if let Some(host) = host {
        policy.push_str(&format!("; connect-src 'self' ws://{host} wss://{host}"));
    }
    policy
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Read;
    use std::path::Path;

    use axum::Extension;
    use axum::body::to_bytes;
    use flate2::read::GzDecoder;
    use http::header::{
        ACCEPT_ENCODING, ALLOW, CACHE_CONTROL, CONTENT_ENCODING, CONTENT_LENGTH,
        CONTENT_SECURITY_POLICY, CONTENT_TYPE, HOST, REFERRER_POLICY, VARY, X_CONTENT_TYPE_OPTIONS,
    };
    use http::{HeaderMap, HeaderValue, Method, StatusCode, Uri};
    use include_dir::{Dir, File};
    use test_case::test_case;
    use tokio::runtime::Builder;

    use super::{
        BUILD_PLACEHOLDER, ENCODING_VARY, GZIP, GZIP_SUFFIX, HASHED, HASHED_DIR, HTML,
        HTTP3_OFFERED, HTTP3_PLACEHOLDER, INDEX, INDEX_PAGE, INFLATIONS, JAVASCRIPT,
        NONCE_PLACEHOLDER, READS, REVALIDATE, WEB_MANIFEST, WEB_UI, accepts_gzip, asset,
        is_server_route, page, page_policy, serve, web_ui_build,
    };
    use crate::connect::OffersHttp3;
    use crate::stamp::STAMP_FILE;
    use crate::test_server::{PAGE_PATH, TestServer};

    const TEST_HOST: &str = "127.0.0.1:22838";
    const MISSING_ASSET: &str = "/assets/missing.js";
    const DEEP_LINK: &str = "/sessions/anything";
    const MANIFEST_PATH: &str = "/manifest.webmanifest";
    const WORKER_PATH: &str = "/sw.js";
    const NONCE_ATTRIBUTE: &str = "nonce=\"";
    const NONCE_SOURCE: &str = "'nonce-";
    const BUILD_META: &str = "<meta name=\"caudra-web-ui\" content=\"";
    const HTTP3_META: &str = "<meta name=\"caudra-http3\" content=\"";
    const TEST_NONCE: &str = "test-nonce";
    const MIN_GZIP_BYTES: usize = 1024;
    const SOURCE_DIST: &str = match option_env!("CAUDRA_WEB_UI_DIST") {
        Some(path) => path,
        None => concat!(env!("CARGO_MANIFEST_DIR"), "/web/dist"),
    };
    const CORRUPT_PATH: &str = "assets/corrupt.js";
    /// Paths no other test asks for, so each counts its own inflations.
    const HEAD_PROBE: &str = "assets/head-probe.js.gz";
    const GET_PROBE: &str = "assets/get-probe.js.gz";
    const REPEATS: usize = 3;
    static CORRUPT_GZIP: File<'static> = File::new("assets/corrupt.js.gz", b"not gzip");

    fn nonce(page: &str) -> &str {
        let (_, rest) = page.split_once(NONCE_ATTRIBUTE).unwrap();
        rest.split_once('"').unwrap().0
    }

    fn hashed_script() -> String {
        let script = WEB_UI
            .get_dir(HASHED_DIR.trim_end_matches('/'))
            .into_iter()
            .flat_map(Dir::files)
            .find(|file| {
                file.path()
                    .to_str()
                    .is_some_and(|path| path.ends_with(".js.gz"))
            })
            .unwrap();
        format!(
            "/{}",
            script
                .path()
                .to_str()
                .unwrap()
                .trim_end_matches(GZIP_SUFFIX)
        )
    }

    #[test_case("/api/no-such-route", true ; "api")]
    #[test_case("/auth", true ; "auth")]
    #[test_case("/f/elsewhere/media/abc/frame", true ; "node_frame")]
    #[test_case("/files", false ; "page_sharing_the_frame_prefix")]
    #[test_case("/link/gather", true ; "link")]
    #[test_case("/mail/send", true ; "mail")]
    #[test_case("/remote-media/ticket", true ; "remote_media")]
    #[test_case("/mailbox", false ; "page_sharing_a_prefix")]
    #[test_case("/sessions", false ; "page")]
    fn a_server_route_is_never_the_page(path: &str, server_route: bool) {
        assert_eq!(is_server_route(path), server_route);
    }

    #[test_case(None, false ; "missing")]
    #[test_case(Some("gzip"), true ; "gzip")]
    #[test_case(Some("GZIP"), true ; "case_insensitive")]
    #[test_case(Some("gzip;q=0"), false ; "refused")]
    #[test_case(Some("*"), true ; "wildcard")]
    #[test_case(Some("*;q=0"), false ; "wildcard_refused")]
    #[test_case(Some("identity"), false ; "identity")]
    #[test_case(Some("br, gzip;q=0.5"), true ; "weighted")]
    #[test_case(Some("deflate"), false ; "other_encoding")]
    #[test_case(Some("gzip;q=0, *;q=1"), false ; "explicit_refusal")]
    #[test_case(Some("*;q=0, gzip;q=0.001"), true ; "explicit_acceptance")]
    #[test_case(Some("gzip;q=0.000"), false ; "zero_fraction")]
    #[test_case(Some("gzip ; Q = 1.000"), true ; "whitespace")]
    #[test_case(Some("gzip;q=1.1"), false ; "too_large")]
    #[test_case(Some("gzip;q=-1"), false ; "negative")]
    #[test_case(Some("gzip;q=NaN"), false ; "invalid")]
    #[test_case(Some("gzip;q=0.0001"), false ; "too_precise")]
    #[test_case(Some("gzip;q=1;q=0"), false ; "duplicate_quality")]
    fn gzip_encoding_negotiation(value: Option<&'static str>, expected: bool) {
        let mut headers = HeaderMap::new();
        if let Some(value) = value {
            headers.insert(ACCEPT_ENCODING, HeaderValue::from_static(value));
        }
        assert_eq!(accepts_gzip(&headers), expected);
    }

    #[test_case("gzip;q=0", "*", false ; "explicit_refusal_across_lines")]
    #[test_case("br", "gzip", true ; "gzip_on_second_line")]
    fn gzip_encoding_multiple_header_lines(
        first: &'static str,
        second: &'static str,
        expected: bool,
    ) {
        let mut headers = HeaderMap::new();
        headers.append(ACCEPT_ENCODING, HeaderValue::from_static(first));
        headers.append(ACCEPT_ENCODING, HeaderValue::from_static(second));
        assert_eq!(accepts_gzip(&headers), expected);
    }

    #[test_case(WORKER_PATH ; "root_worker")]
    fn service_worker_is_revalidated_javascript(path: &str) {
        let runtime = Builder::new_current_thread().build().unwrap();
        let (parts, body) = runtime
            .block_on(serve(
                Method::GET,
                path.parse().unwrap(),
                HeaderMap::new(),
                None,
            ))
            .into_parts();
        let bytes = runtime.block_on(to_bytes(body, usize::MAX)).unwrap();
        assert_eq!(parts.status, StatusCode::OK);
        assert_eq!(parts.headers[CONTENT_TYPE], JAVASCRIPT);
        assert_eq!(parts.headers[CACHE_CONTROL], REVALIDATE);
        assert!(
            str::from_utf8(&bytes)
                .unwrap()
                .contains("notificationclick")
        );
    }

    #[test_case(true ; "gzip")]
    #[test_case(false ; "identity")]
    fn gzip_asset_matches_source(encoded: bool) {
        let path = hashed_script();
        let mut headers = HeaderMap::new();
        if encoded {
            headers.insert(ACCEPT_ENCODING, HeaderValue::from_static(GZIP));
        }
        let runtime = Builder::new_current_thread().build().unwrap();
        let (parts, body) = runtime
            .block_on(serve(Method::GET, path.parse().unwrap(), headers, None))
            .into_parts();
        let bytes = runtime.block_on(to_bytes(body, usize::MAX)).unwrap();
        assert_eq!(parts.status, StatusCode::OK);
        assert_eq!(parts.headers[VARY], ENCODING_VARY);
        assert_eq!(parts.headers[CONTENT_TYPE], JAVASCRIPT);
        assert_eq!(parts.headers[CACHE_CONTROL], HASHED);
        let source = fs::read(Path::new(SOURCE_DIST).join(path.trim_start_matches('/'))).unwrap();
        if encoded {
            assert_eq!(parts.headers[CONTENT_ENCODING], GZIP);
            let mut decoded = Vec::new();
            GzDecoder::new(bytes.as_ref())
                .read_to_end(&mut decoded)
                .unwrap();
            assert_eq!(decoded, source);
            assert_eq!(
                bytes.as_ref(),
                WEB_UI
                    .get_file(format!("{}{GZIP_SUFFIX}", path.trim_start_matches('/')))
                    .unwrap()
                    .contents()
            );
        } else {
            assert!(!parts.headers.contains_key(CONTENT_ENCODING));
            assert_eq!(bytes.as_ref(), source);
        }
    }

    #[test_case(true ; "gzip")]
    #[test_case(false ; "identity")]
    fn head_asset_keeps_encoding_headers_without_body(encoded: bool) {
        let server = TestServer::start();
        let script = hashed_script();
        let relative = script.trim_start_matches('/');
        let length = if encoded {
            WEB_UI
                .get_file(format!("{relative}{GZIP_SUFFIX}"))
                .unwrap()
                .contents()
                .len()
        } else {
            fs::read(Path::new(SOURCE_DIST).join(relative))
                .unwrap()
                .len()
        };
        let reply = server.send(Method::HEAD, &script, |request| {
            if encoded {
                request.header(ACCEPT_ENCODING, GZIP)
            } else {
                request
            }
        });
        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(reply.headers.contains_key(CONTENT_ENCODING), encoded);
        assert_eq!(reply.headers[VARY], ENCODING_VARY);
        assert_eq!(reply.headers[CONTENT_TYPE], JAVASCRIPT);
        assert_eq!(reply.headers[CONTENT_LENGTH], length.to_string());
        assert!(reply.body.is_empty());
    }

    /// A client that refuses gzip asks for one asset [`REPEATS`] times: HEAD
    /// reads the length off the gzip trailer, and GET inflates the asset
    /// once for all of them.
    #[test_case(Method::HEAD, HEAD_PROBE, 0 ; "head_never_inflates")]
    #[test_case(Method::GET, GET_PROBE, 1 ; "get_inflates_once")]
    fn identity_assets_inflate_at_most_once(
        method: Method,
        probe: &'static str,
        inflations: usize,
    ) {
        let script = hashed_script();
        let source = fs::read(Path::new(SOURCE_DIST).join(script.trim_start_matches('/'))).unwrap();
        let gzip = WEB_UI
            .get_file(format!("{}{GZIP_SUFFIX}", script.trim_start_matches('/')))
            .unwrap();
        let file: &'static File<'static> = Box::leak(Box::new(File::new(probe, gzip.contents())));
        let runtime = Builder::new_current_thread().build().unwrap();

        for _ in 0..REPEATS {
            let (parts, body) = asset(
                None,
                Some(file),
                probe.trim_end_matches(GZIP_SUFFIX),
                &method,
                &HeaderMap::new(),
            )
            .unwrap()
            .into_parts();
            let body = runtime.block_on(to_bytes(body, usize::MAX)).unwrap();
            assert!(!parts.headers.contains_key(CONTENT_ENCODING));
            if method == Method::HEAD {
                assert_eq!(parts.headers[CONTENT_LENGTH], source.len().to_string());
                assert!(body.is_empty());
            } else {
                assert_eq!(body.as_ref(), source);
            }
        }

        let counted = INFLATIONS.lock().unwrap().get(Path::new(probe)).copied();
        assert_eq!(counted.unwrap_or_default(), inflations);
    }

    #[test]
    fn corrupt_gzip_asset_returns_an_error() {
        let response = asset(
            None,
            Some(&CORRUPT_GZIP),
            CORRUPT_PATH,
            &Method::GET,
            &HeaderMap::new(),
        )
        .unwrap();
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[test_case(INDEX ; "index")]
    #[test_case(STAMP_FILE ; "stamp")]
    #[test_case("manifest.webmanifest" ; "small_file")]
    fn raw_asset_stays_uncompressed(path: &str) {
        let file = WEB_UI.get_file(path).unwrap();
        assert_eq!(
            file.contents(),
            fs::read(Path::new(SOURCE_DIST).join(path)).unwrap()
        );
        assert!(WEB_UI.get_file(format!("{path}{GZIP_SUFFIX}")).is_none());
        let response = asset(Some(file), None, path, &Method::GET, &HeaderMap::new()).unwrap();
        assert!(!response.headers().contains_key(CONTENT_ENCODING));
        assert!(!response.headers().contains_key(VARY));
    }

    fn embedded_files(dir: &'static Dir<'static>) -> impl Iterator<Item = &'static File<'static>> {
        dir.files().chain(dir.dirs().flat_map(|dir| {
            Box::new(embedded_files(dir)) as Box<dyn Iterator<Item = &File<'static>>>
        }))
    }

    #[test_case("png" ; "images")]
    #[test_case("woff2" ; "fonts")]
    fn binary_assets_stay_raw(extension: &str) {
        let files: Vec<_> = embedded_files(&WEB_UI)
            .filter(|file| file.path().extension().is_some_and(|ext| ext == extension))
            .collect();
        assert!(!files.is_empty());
        for file in files {
            assert_eq!(
                file.contents(),
                fs::read(Path::new(SOURCE_DIST).join(file.path())).unwrap()
            );
            assert!(
                WEB_UI
                    .get_file(format!("{}{GZIP_SUFFIX}", file.path().display()))
                    .is_none()
            );
        }
    }

    #[test]
    fn large_scripts_and_styles_embed_only_gzip() {
        let mut compressed = 0;
        for file in embedded_files(&WEB_UI) {
            let path = file.path().to_str().unwrap();
            if let Some(original) = path.strip_suffix(GZIP_SUFFIX) {
                assert!(WEB_UI.get_file(original).is_none());
                let decoder = GzDecoder::new(file.contents());
                assert_eq!(decoder.header().unwrap().mtime(), 0);
                assert!(decoder.header().unwrap().filename().is_none());
                compressed += 1;
            } else if path.ends_with(".js") || path.ends_with(".css") {
                assert!(file.contents().len() < MIN_GZIP_BYTES, "{path}");
            }
        }
        assert!(compressed > 0);
    }

    #[test]
    fn hashed_assets_are_cached_for_good() {
        let server = TestServer::start();

        let reply = server.send(Method::GET, &hashed_script(), |request| request);

        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(reply.headers[CACHE_CONTROL], HASHED);
        assert_eq!(reply.headers[CONTENT_TYPE], JAVASCRIPT);
        assert!(reply.headers.contains_key(X_CONTENT_TYPE_OPTIONS));
        assert!(reply.headers.contains_key(REFERRER_POLICY));
    }

    #[test]
    fn the_manifest_is_served_as_a_web_manifest() {
        let server = TestServer::start();

        let reply = server.send(Method::GET, MANIFEST_PATH, |request| request);

        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(reply.headers[CONTENT_TYPE], WEB_MANIFEST);
        assert_eq!(reply.headers[CACHE_CONTROL], REVALIDATE);
    }

    #[test_case(None, "" ; "no_host")]
    #[test_case(Some(TEST_HOST), "; connect-src 'self' ws://127.0.0.1:22838 wss://127.0.0.1:22838" ; "host")]
    fn the_page_policy_allows_only_its_own_resources_and_object_urls(
        host: Option<&str>,
        sockets: &str,
    ) {
        assert_eq!(
            page_policy(host, TEST_NONCE),
            format!(
                "default-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'; \
                 script-src 'self' 'wasm-unsafe-eval'; img-src 'self' blob: data:; \
                 media-src 'self' blob:; style-src 'self' 'nonce-{TEST_NONCE}'{sockets}"
            )
        );
    }

    #[test_case(PAGE_PATH ; "root")]
    #[test_case("/index.html" ; "index")]
    #[test_case(DEEP_LINK ; "deep_link")]
    fn app_paths_load_the_page_and_revalidate_it(path: &str) {
        let server = TestServer::start();
        let host = server.server.url().addr().to_string();

        let reply = server.send(Method::GET, path, |request| request);

        let nonce = nonce(&reply.body);
        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(reply.body, page(nonce, false));
        assert_eq!(reply.headers[CACHE_CONTROL], REVALIDATE);
        assert_eq!(
            reply.headers[CONTENT_SECURITY_POLICY],
            page_policy(Some(&host), nonce).as_str()
        );
    }

    /// Calls the handler directly, because a client normalises `/.` away
    /// before the request leaves it, and hyper keeps it.
    #[test_case("/index.html" ; "index")]
    #[test_case("/index.html/" ; "trailing_slash")]
    #[test_case("/index.html/." ; "current_dir")]
    fn every_spelling_of_the_index_gets_a_nonce(path: &'static str) {
        let headers = HeaderMap::from_iter([(HOST, HeaderValue::from_static(TEST_HOST))]);
        let runtime = Builder::new_current_thread().build().unwrap();

        let (parts, body) = runtime
            .block_on(serve(Method::GET, Uri::from_static(path), headers, None))
            .into_parts();
        let body = runtime.block_on(to_bytes(body, usize::MAX)).unwrap();

        let served = str::from_utf8(&body).unwrap();
        assert!(!served.contains(NONCE_PLACEHOLDER));
        assert_eq!(served, page(nonce(served), false));
        assert_eq!(
            parts.headers[CONTENT_SECURITY_POLICY],
            page_policy(Some(TEST_HOST), nonce(served)).as_str()
        );
    }

    #[test]
    fn the_stamp_is_not_served() {
        let server = TestServer::start();

        let reply = server.send(Method::GET, &format!("/{STAMP_FILE}"), |request| request);

        assert!(WEB_UI.get_file(STAMP_FILE).is_some());
        assert_eq!(reply.headers[CONTENT_TYPE], HTML);
        assert_eq!(page(nonce(&reply.body), false), reply.body);
    }

    #[test]
    fn the_page_names_the_web_ui_build_it_belongs_to() {
        let server = TestServer::start();

        let reply = server.send(Method::GET, PAGE_PATH, |request| request);

        let build = web_ui_build().unwrap();
        assert_eq!(INDEX_PAGE.matches(BUILD_PLACEHOLDER).count(), 1);
        assert!(!reply.body.contains(BUILD_PLACEHOLDER));
        assert!(reply.body.contains(&format!("{BUILD_META}{build}\"")));
        assert_eq!(
            build,
            fs::read_to_string(Path::new(SOURCE_DIST).join(STAMP_FILE))
                .unwrap()
                .trim()
        );
    }

    #[test_case(true, HTTP3_OFFERED ; "offered")]
    #[test_case(false, "" ; "not_offered")]
    fn the_page_says_whether_it_may_open_sockets_over_webtransport(offered: bool, content: &str) {
        let runtime = Builder::new_current_thread().build().unwrap();

        let response = runtime.block_on(serve(
            Method::GET,
            Uri::from_static(PAGE_PATH),
            HeaderMap::new(),
            offered.then_some(Extension(OffersHttp3)),
        ));
        let body = runtime
            .block_on(to_bytes(response.into_body(), usize::MAX))
            .unwrap();

        let served = str::from_utf8(&body).unwrap();
        assert_eq!(INDEX_PAGE.matches(HTTP3_PLACEHOLDER).count(), 1);
        assert!(served.contains(&format!("{HTTP3_META}{content}\"")));
    }

    #[test]
    fn every_load_gets_a_fresh_style_nonce() {
        let server = TestServer::start();
        let load = || server.send(Method::GET, PAGE_PATH, |request| request).body;

        let (first, second) = (load(), load());

        assert_eq!(INDEX_PAGE.matches(NONCE_PLACEHOLDER).count(), 1);
        assert_ne!(nonce(&first), nonce(&second));
        assert!(!first.contains(NONCE_PLACEHOLDER));
    }

    #[test_case(MISSING_ASSET ; "missing_asset")]
    #[test_case("/api" ; "api")]
    #[test_case("/api/missing" ; "unknown_api_route")]
    #[test_case("/auth/missing" ; "unknown_auth_route")]
    #[test_case("/link/missing" ; "unknown_link_route")]
    fn server_paths_never_fall_back_to_the_page(path: &str) {
        let server = TestServer::start();

        let reply = server.send(Method::GET, path, |request| request);

        assert_eq!(reply.status, StatusCode::NOT_FOUND);
        assert!(reply.body.is_empty());
    }

    /// An HTTP/2 `CONNECT` without `:protocol` names an authority and no
    /// path, so it names no page either.
    #[test]
    fn a_target_without_a_path_is_no_page() {
        let runtime = Builder::new_current_thread().build().unwrap();

        let response = runtime.block_on(serve(
            Method::CONNECT,
            Uri::from_static(TEST_HOST),
            HeaderMap::new(),
            None,
        ));

        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn page_paths_take_only_reads() {
        let server = TestServer::start();

        let reply = server.send(Method::POST, DEEP_LINK, |request| request);

        assert_eq!(reply.status, StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(reply.headers[ALLOW], READS);
    }

    #[test]
    fn head_keeps_the_page_headers_without_a_body() {
        let server = TestServer::start();

        let host = server.server.url().addr().to_string();

        let reply = server.send(Method::HEAD, DEEP_LINK, |request| request);

        let policy = reply.headers[CONTENT_SECURITY_POLICY].to_str().unwrap();
        let (_, rest) = policy.split_once(NONCE_SOURCE).unwrap();
        let nonce = rest.split_once('\'').unwrap().0;
        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(reply.headers[CONTENT_TYPE], HTML);
        assert_eq!(reply.headers[CACHE_CONTROL], REVALIDATE);
        assert_eq!(policy, page_policy(Some(&host), nonce));
        assert!(reply.body.is_empty());
    }
}
