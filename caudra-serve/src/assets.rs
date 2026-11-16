use std::path::Path;

use axum::Router;
use axum::response::{IntoResponse, Response};
use http::header::{ALLOW, CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE};
use http::{HeaderMap, HeaderValue, Method, StatusCode, Uri};
use include_dir::{Dir, File, include_dir};

use crate::auth::{random_token, request_host};
use crate::routes::ONLY_OWN_RESOURCES;
use crate::stamp::STAMP_FILE;

/// The web UI `build.rs` built with bun or took from `CAUDRA_WEB_UI_DIST`.
static WEB_UI: Dir<'static> = include_dir!("$CAUDRA_WEB_UI_EMBED");
/// Embedded on its own so a build without it fails to compile.
const INDEX_PAGE: &str = include_str!(concat!(env!("CAUDRA_WEB_UI_EMBED"), "/index.html"));
/// What `web/index.html` holds where each load's style nonce goes.
const NONCE_PLACEHOLDER: &str = "__CAUDRA_STYLE_NONCE__";
const INDEX: &str = "index.html";
/// Vite names every file here after a hash of its contents.
const HASHED_DIR: &str = "assets/";
const SERVER_ROUTES: [&str; 2] = ["/api", "/auth"];
const HASHED: &str = "public, max-age=31536000, immutable";
const REVALIDATE: &str = "no-cache";
const READS: &str = "GET, HEAD";
const HTML: &str = "text/html; charset=utf-8";
const JAVASCRIPT: &str = "text/javascript; charset=utf-8";
const OCTET_STREAM: &str = "application/octet-stream";
const WEB_MANIFEST: &str = "application/manifest+json";
/// The page's own scripts, which may compile WebAssembly: xterm's image addon
/// decodes pictures with it.
const PAGE_SCRIPTS: &str = "script-src 'self' 'wasm-unsafe-eval'";
/// Images and media the page made itself from bytes it fetched with its
/// token: a binary diff draws each side from a `blob:` URL, an SVG side from a
/// `data:` URL, and plays a revision's audio or video from a `blob:` URL. Only
/// the page's own script mints these, and neither runs script in an `<img>`.
const PAGE_IMAGES: &str = "img-src 'self' blob: data:";
const PAGE_MEDIA: &str = "media-src 'self' blob:";
const CONTENT_TYPES: [(&str, &str); 9] = [
    ("html", HTML),
    ("js", JAVASCRIPT),
    ("css", "text/css; charset=utf-8"),
    ("json", "application/json"),
    ("webmanifest", WEB_MANIFEST),
    ("svg", "image/svg+xml"),
    ("png", "image/png"),
    ("ico", "image/x-icon"),
    ("woff2", "font/woff2"),
];

/// The web UI answers every path the server's own routes leave, so a deep
/// link such as `/sessions/<id>` loads the app, which routes it.
pub(crate) fn pages<S: Clone + Send + Sync + 'static>(router: Router<S>) -> Router<S> {
    router.fallback(serve)
}

async fn serve(method: Method, uri: Uri, headers: HeaderMap) -> Response {
    let path = uri.path();
    if is_server_route(path) {
        return StatusCode::NOT_FOUND.into_response();
    }
    if method != Method::GET && method != Method::HEAD {
        return (StatusCode::METHOD_NOT_ALLOWED, [(ALLOW, READS)]).into_response();
    }
    let relative = path.trim_start_matches('/');
    // Compared as paths, the way `get_file` matches, so `index.html/.` is the
    // page too and never the file with its nonce placeholder.
    match WEB_UI.get_file(relative) {
        Some(file) if ![INDEX, STAMP_FILE].map(Path::new).contains(&file.path()) => {
            asset(file, relative)
        }
        None if relative.starts_with(HASHED_DIR) => StatusCode::NOT_FOUND.into_response(),
        _ => index(&uri, &headers),
    }
}

fn is_server_route(path: &str) -> bool {
    SERVER_ROUTES.iter().any(|route| {
        path.strip_prefix(route)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    })
}

fn asset(file: &'static File<'static>, relative: &str) -> Response {
    let cache = if relative.starts_with(HASHED_DIR) {
        HASHED
    } else {
        REVALIDATE
    };
    let content_type = file
        .path()
        .extension()
        .and_then(|extension| extension.to_str())
        .and_then(|extension| CONTENT_TYPES.iter().find(|(known, _)| *known == extension))
        .map_or(OCTET_STREAM, |(_, content_type)| content_type);
    (
        [(CONTENT_TYPE, content_type), (CACHE_CONTROL, cache)],
        file.contents(),
    )
        .into_response()
}

/// Each load gets a fresh style nonce. Radix's scroll lock adds a `<style>`
/// element while a sheet is open, and the page hands the nonce from its
/// `csp-nonce` meta tag to it, so only those styles pass, never inline ones an
/// attacker could inject without the nonce.
fn index(uri: &Uri, headers: &HeaderMap) -> Response {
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
        INDEX_PAGE.replace(NONCE_PLACEHOLDER, &nonce),
    )
        .into_response();
    if let Ok(policy) = HeaderValue::from_str(&page_policy(host, &nonce)) {
        response
            .headers_mut()
            .insert(CONTENT_SECURITY_POLICY, policy);
    }
    response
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
    use axum::body::to_bytes;
    use http::header::{HOST, REFERRER_POLICY, X_CONTENT_TYPE_OPTIONS};
    use test_case::test_case;
    use tokio::runtime::Builder;

    use super::*;
    use crate::test_server::{PAGE_PATH, TestServer};

    const TEST_HOST: &str = "127.0.0.1:22838";
    const MISSING_ASSET: &str = "/assets/missing.js";
    const DEEP_LINK: &str = "/sessions/anything";
    const MANIFEST_PATH: &str = "/manifest.webmanifest";
    const NONCE_ATTRIBUTE: &str = "nonce=\"";
    const NONCE_SOURCE: &str = "'nonce-";
    const TEST_NONCE: &str = "test-nonce";

    fn nonce(page: &str) -> &str {
        let (_, rest) = page.split_once(NONCE_ATTRIBUTE).unwrap();
        rest.split_once('"').unwrap().0
    }

    fn hashed_script() -> String {
        let script = WEB_UI
            .get_dir(HASHED_DIR.trim_end_matches('/'))
            .into_iter()
            .flat_map(Dir::files)
            .find(|file| file.path().extension().is_some_and(|ext| ext == "js"))
            .unwrap();
        format!("/{}", script.path().display())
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
        assert_eq!(reply.body, INDEX_PAGE.replace(NONCE_PLACEHOLDER, nonce));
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
            .block_on(serve(Method::GET, Uri::from_static(path), headers))
            .into_parts();
        let body = runtime.block_on(to_bytes(body, usize::MAX)).unwrap();

        let page = str::from_utf8(&body).unwrap();
        assert!(!page.contains(NONCE_PLACEHOLDER));
        assert_eq!(
            parts.headers[CONTENT_SECURITY_POLICY],
            page_policy(Some(TEST_HOST), nonce(page)).as_str()
        );
    }

    #[test]
    fn the_stamp_is_not_served() {
        let server = TestServer::start();

        let reply = server.send(Method::GET, &format!("/{STAMP_FILE}"), |request| request);

        assert!(WEB_UI.get_file(STAMP_FILE).is_some());
        assert_eq!(reply.headers[CONTENT_TYPE], HTML);
        assert_eq!(
            INDEX_PAGE.replace(NONCE_PLACEHOLDER, nonce(&reply.body)),
            reply.body
        );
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
    fn server_paths_never_fall_back_to_the_page(path: &str) {
        let server = TestServer::start();

        let reply = server.send(Method::GET, path, |request| request);

        assert_eq!(reply.status, StatusCode::NOT_FOUND);
        assert!(reply.body.is_empty());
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
