use std::fmt::Write as _;
use std::num::NonZeroUsize;
use std::path::Path as FilePath;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Extension, Json, Router};
use caudra_files::fs::confined::{self, Root};
use caudra_storage::remote_content;
use caudra_storage::sessions::SessionDatabase;
use http::header::{
    ACCESS_CONTROL_ALLOW_ORIGIN, CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE,
    REFERRER_POLICY, X_CONTENT_TYPE_OPTIONS,
};
use http::{HeaderMap, HeaderValue, StatusCode, Uri};
use lru::LruCache;
use serde::{Deserialize, Serialize};

use super::files::FileQuery;
use super::git::BlobQuery;
use super::{Access, ApiError, TEXT_BODY_LIMIT, run, run_while_asked};
use crate::auth::{Auth, Principal, random_token, request_host};
use crate::browser::{ANY_ORIGIN, CROSS_ORIGIN_RESOURCE_POLICY, RESOURCE_CSP};
use crate::link::Selection;
use crate::node::NodeState;
use crate::routes::{NO_REFERRER, NO_SNIFF, NO_STORE};

const MAX_PAGES: NonZeroUsize = NonZeroUsize::new(128).unwrap();
const IDLE_TTL: Duration = Duration::from_secs(15 * 60);
const NO_INSTANCE: &str = "_";
const PAGES_ROUTE: &str = "/worktrees/{id}/pages";
const PAGE_ROUTE: &str = "/worktrees/{id}/pages/{cap}";
const DRAFT_ROUTE: &str = "/worktrees/{id}/pages/{cap}/draft";
const TRUST_ROUTE: &str = "/worktrees/{id}/remote-content";
const FRAME_ROUTE: &str = "/worktrees/{id}/page/{cap}/{instance}/{*path}";
const HELPER_ROUTE: &str = "/worktrees/{id}/page-helper/{instance}/page-helper.js";
const HELPER: &str = include_str!("page-helper.js");
const HTML: &str = "text/html";
const UTF8_HTML: &str = "text/html; charset=utf-8";
const JS: &str = "text/javascript";
const BINARY: &str = "application/octet-stream";
const EXTENSIONS: &[(&str, &str)] = &[
    ("htm", HTML),
    ("html", HTML),
    ("css", "text/css"),
    ("js", JS),
    ("mjs", JS),
    ("json", "application/json"),
    ("svg", "image/svg+xml"),
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("gif", "image/gif"),
    ("webp", "image/webp"),
    ("avif", "image/avif"),
    ("ico", "image/x-icon"),
    ("bmp", "image/bmp"),
    ("woff", "font/woff"),
    ("woff2", "font/woff2"),
    ("ttf", "font/ttf"),
    ("otf", "font/otf"),
    ("mp3", "audio/mpeg"),
    ("wav", "audio/wav"),
    ("ogg", "audio/ogg"),
    ("mp4", "video/mp4"),
    ("webm", "video/webm"),
    ("txt", "text/plain"),
    ("md", "text/markdown"),
    ("wasm", "application/wasm"),
    ("xml", "application/xml"),
];
const BOM: &[u8] = b"\xef\xbb\xbf";
const DOCTYPE: &[u8] = b"<!doctype";

pub(crate) struct Pages(Mutex<LruCache<String, Entry>>);

impl Default for Pages {
    fn default() -> Self {
        Self(Mutex::new(LruCache::new(MAX_PAGES)))
    }
}

struct Entry {
    id: String,
    instance: String,
    holder: Principal,
    generation: u64,
    last_use: Instant,
    page: Page,
}

#[derive(Clone)]
struct Page {
    path: String,
    revision: Option<BlobQuery>,
    draft: Option<Bytes>,
    remote: bool,
}

impl Pages {
    fn insert(&self, cap: String, entry: Entry) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .put(cap, entry);
    }

    fn access<T>(
        &self,
        cap: &str,
        scope: (&str, &str, Option<&Principal>),
        auth: &Auth,
        now: Instant,
        work: impl FnOnce(&mut Page) -> Result<T, ApiError>,
    ) -> Result<T, ApiError> {
        let mut pages = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let entry = pages.peek(cap).ok_or(StatusCode::NOT_FOUND)?;
        if now.duration_since(entry.last_use) >= IDLE_TTL
            || entry.generation != auth.sign_out_generation()
            || auth.closer(&entry.holder).is_none()
        {
            pages.pop(cap);
            return Err(StatusCode::NOT_FOUND.into());
        }
        if entry.id != scope.0
            || entry.instance != scope.1
            || scope.2.is_some_and(|p| p != &entry.holder)
        {
            return Err(StatusCode::NOT_FOUND.into());
        }
        let entry = pages.get_mut(cap).ok_or(StatusCode::NOT_FOUND)?;
        entry.last_use = now;
        work(&mut entry.page)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Remote {
    Default,
    Once,
}

#[derive(Deserialize)]
struct Create {
    path: String,
    revision: Option<BlobQuery>,
    draft: Option<String>,
    remote: Remote,
}

#[derive(Serialize)]
struct RemoteState {
    allowed: bool,
    remembered: bool,
}

#[derive(Serialize)]
struct Reply {
    url: String,
    capability: String,
    remote: RemoteState,
}

#[derive(Serialize)]
struct Remembered {
    remembered: bool,
}

pub(super) fn routes() -> Router<Arc<NodeState>> {
    Router::new()
        .route(
            PAGES_ROUTE,
            post(create).layer(DefaultBodyLimit::max(TEXT_BODY_LIMIT)),
        )
        .route(DRAFT_ROUTE, put(draft))
        .route(PAGE_ROUTE, delete(remove))
        .route(TRUST_ROUTE, get(remembered).put(remember).delete(forget))
}

pub(super) fn frame_routes() -> Router<Arc<NodeState>> {
    Router::new().route(FRAME_ROUTE, get(frame)).route(
        HELPER_ROUTE,
        get(async || resource(Bytes::from_static(HELPER.as_bytes()), JS)),
    )
}

fn check_path(path: &str) -> Result<(), ApiError> {
    if path.is_empty() || path.split('/').any(|p| p.starts_with('.')) {
        return Err(StatusCode::NOT_FOUND.into());
    }
    Ok(confined::validate(path)?)
}

fn encoded(path: &str) -> String {
    let mut result = String::with_capacity(path.len());
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            result.push(char::from(b));
        } else {
            write!(result, "%{b:02X}").expect("writing to String");
        }
    }
    result
}

fn served(prefix: &str, id: &str, cap: &str, instance: &str) -> String {
    format!(
        "{prefix}/worktrees/{}/page/{cap}/{}/",
        encoded(id),
        encoded(instance)
    )
}

fn reply(prefix: &str, cap: String, entry: &Entry, remembered: bool) -> Reply {
    let base = served(prefix, &entry.id, &cap, &entry.instance);
    let path = entry
        .page
        .path
        .split('/')
        .map(encoded)
        .collect::<Vec<_>>()
        .join("/");
    Reply {
        url: format!("{base}{path}"),
        capability: cap,
        remote: RemoteState {
            allowed: entry.page.remote,
            remembered,
        },
    }
}

async fn create(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Extension(holder): Extension<Principal>,
    Query(selection): Query<Selection>,
    Json(request): Json<Create>,
) -> Result<Json<Reply>, ApiError> {
    check_path(&request.path)?;
    if content_type(&request.path) != HTML {
        return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE.into());
    }
    if let Some(from) = request.revision.as_ref().and_then(BlobQuery::rename_source) {
        check_path(from)?;
    }
    if let Some(ref draft) = request.draft {
        check_size(&request.path, draft.len())?;
    }
    let generation = state.auth.sign_out_generation();
    let remembered = trust(&state, id.clone(), request.path.clone(), Trust::Read).await?;
    let cap = random_token().map_err(internal)?;
    let entry = Entry {
        id,
        instance: selection.instance.unwrap_or_else(|| NO_INSTANCE.into()),
        holder,
        generation,
        last_use: Instant::now(),
        page: Page {
            path: request.path,
            revision: request.revision,
            draft: request.draft.map(Bytes::from),
            remote: remembered || matches!(request.remote, Remote::Once),
        },
    };
    let response = reply(&state.frame_prefix, cap.clone(), &entry, remembered);
    state.pages.insert(cap, entry);
    Ok(Json(response))
}

fn check_size(path: &str, size: usize) -> Result<(), ApiError> {
    if size as u64 > confined::file_limit(path) {
        return Err(confined::too_large(path).into());
    }
    Ok(())
}

async fn draft(
    State(state): State<Arc<NodeState>>,
    Path((id, cap)): Path<(String, String)>,
    Extension(holder): Extension<Principal>,
    Query(selection): Query<Selection>,
    bytes: Bytes,
) -> Result<StatusCode, ApiError> {
    let scope = (
        id.as_str(),
        selection.instance.as_deref().unwrap_or(NO_INSTANCE),
        Some(&holder),
    );
    state
        .pages
        .access(&cap, scope, &state.auth, Instant::now(), |page| {
            check_size(&page.path, bytes.len())?;
            page.draft = Some(bytes);
            Ok(StatusCode::NO_CONTENT)
        })
}

async fn remove(
    State(state): State<Arc<NodeState>>,
    Path((id, cap)): Path<(String, String)>,
    Extension(holder): Extension<Principal>,
    Query(selection): Query<Selection>,
) -> StatusCode {
    let mut pages = state.pages.0.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(entry) = pages.peek(&cap) {
        if entry.id != id
            || entry.instance != selection.instance.as_deref().unwrap_or(NO_INSTANCE)
            || entry.holder != holder
        {
            return StatusCode::NOT_FOUND;
        }
        pages.pop(&cap);
    }
    StatusCode::NO_CONTENT
}

fn internal(error: impl ToString) -> ApiError {
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error)
}

enum Trust {
    Read,
    Remember,
    Forget,
}

async fn trust(
    state: &Arc<NodeState>,
    id: String,
    path: String,
    action: Trust,
) -> Result<bool, ApiError> {
    check_path(&path)?;
    let directory = state.state_dir.clone();
    run(Arc::clone(state), id, Access::Read, move |root, _| {
        let key = root.resolve(&path)?;
        let key = key.to_str().ok_or(confined::Error::Path)?;
        let db = SessionDatabase::open_state(&directory).map_err(internal)?;
        match action {
            Trust::Read => remote_content::remembers(&db, key),
            Trust::Remember => remote_content::remember(&db, key).map(|()| true),
            Trust::Forget => remote_content::forget(&db, key).map(|()| false),
        }
        .map_err(internal)
    })
    .await
}

async fn remembered(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Query(file): Query<FileQuery>,
) -> Result<Json<Remembered>, ApiError> {
    Ok(Json(Remembered {
        remembered: trust(&state, id, file.path, Trust::Read).await?,
    }))
}
async fn remember(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Json(file): Json<FileQuery>,
) -> Result<StatusCode, ApiError> {
    trust(&state, id, file.path, Trust::Remember).await?;
    Ok(StatusCode::NO_CONTENT)
}
async fn forget(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Json(file): Json<FileQuery>,
) -> Result<StatusCode, ApiError> {
    trust(&state, id, file.path, Trust::Forget).await?;
    Ok(StatusCode::NO_CONTENT)
}

fn content_type(path: &str) -> &'static str {
    FilePath::new(path)
        .extension()
        .and_then(|ext| ext.to_str())
        .and_then(|ext| {
            EXTENSIONS
                .iter()
                .find(|(key, _)| ext.eq_ignore_ascii_case(key))
        })
        .map_or(BINARY, |(_, kind)| kind)
}

fn page_policy(served: &str, helper: &str, remote: bool) -> String {
    let https = if remote { " https:" } else { "" };
    format!(
        "sandbox allow-scripts allow-popups allow-popups-to-escape-sandbox; default-src 'none'; script-src {served} {helper} 'unsafe-inline' 'unsafe-eval'{https}; style-src {served} 'unsafe-inline'{https}; img-src {served} data: blob:{https}; font-src {served} data:{https}; media-src {served} data: blob:{https}; frame-src {served}{https}; connect-src 'none'; worker-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'self'"
    )
}

fn inject_helper(bytes: &[u8], tag: &str) -> Vec<u8> {
    let mut rest = bytes.strip_prefix(BOM).unwrap_or(bytes);
    loop {
        rest = rest.trim_ascii_start();
        if let Some(comment) = rest.strip_prefix(b"<!--")
            && let Some(end) = memchr::memmem::find(comment, b"-->")
        {
            rest = &comment[end + 3..];
        } else {
            break;
        }
    }
    if rest
        .get(..DOCTYPE.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(DOCTYPE))
        && let Some(end) = rest.iter().position(|&b| b == b'>')
    {
        rest = &rest[end + 1..];
    }
    let mut result = Vec::with_capacity(bytes.len() + tag.len());
    result.extend_from_slice(&bytes[..bytes.len() - rest.len()]);
    result.extend_from_slice(tag.as_bytes());
    result.extend_from_slice(rest);
    result
}

fn resource(bytes: Bytes, kind: &'static str) -> Response {
    let mut response = (
        [
            (CONTENT_TYPE, kind),
            (CONTENT_SECURITY_POLICY, RESOURCE_CSP),
            (CROSS_ORIGIN_RESOURCE_POLICY, "cross-origin"),
            (X_CONTENT_TYPE_OPTIONS, NO_SNIFF),
            (REFERRER_POLICY, NO_REFERRER),
            (CACHE_CONTROL, NO_STORE),
        ],
        bytes,
    )
        .into_response();
    if kind.starts_with("font/") {
        response.headers_mut().insert(
            ACCESS_CONTROL_ALLOW_ORIGIN,
            HeaderValue::from_static(ANY_ORIGIN),
        );
    }
    response
}

fn document(bytes: &[u8], helper: &str, policy: String) -> Response {
    let kind = if str::from_utf8(bytes).is_ok() {
        UTF8_HTML
    } else {
        HTML
    };
    (
        [
            (CONTENT_TYPE, kind),
            (CONTENT_SECURITY_POLICY, policy.as_str()),
            (X_CONTENT_TYPE_OPTIONS, NO_SNIFF),
            (REFERRER_POLICY, NO_REFERRER),
            (CACHE_CONTROL, NO_STORE),
        ],
        inject_helper(bytes, &format!("<script src=\"{helper}\"></script>")),
    )
        .into_response()
}

impl Page {
    fn read(self, root: &Root, path: String, stop: &dyn Fn() -> bool) -> Result<Bytes, ApiError> {
        let document = path == self.path;
        if document && let Some(draft) = self.draft {
            return Ok(draft);
        }
        Ok(match self.revision {
            Some(revision) => revision.at(path, document).bytes(root, stop)?,
            None => root.read(&path)?,
        }
        .into())
    }
}

async fn frame(
    State(state): State<Arc<NodeState>>,
    Path((id, cap, instance, path)): Path<(String, String, String, String)>,
    uri: Uri,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    check_path(&path)?;
    let page = state.pages.access(
        &cap,
        (&id, &instance, None),
        &state.auth,
        Instant::now(),
        |page| Ok(page.clone()),
    )?;
    let kind = content_type(&path);
    let remote = page.remote;
    let base = served(&state.frame_prefix, &id, &cap, &instance);
    let helper = format!(
        "{}/worktrees/{}/page-helper/{}/page-helper.js",
        state.frame_prefix,
        encoded(&id),
        encoded(&instance)
    );
    let bytes = run_while_asked(state, id, move |root, stop| page.read(root, path, stop)).await?;
    if kind != HTML {
        return Ok(resource(bytes, kind));
    }
    let host = request_host(&uri, &headers).ok_or(StatusCode::BAD_REQUEST)?;
    Ok(document(
        &bytes,
        &helper,
        page_policy(&format!("{host}{base}"), &format!("{host}{helper}"), remote),
    ))
}

#[cfg(test)]
mod tests {
    use std::{env, fs, path::Path, time::Instant};

    use http::StatusCode;
    use test_case::test_case;

    use super::{
        Entry, IDLE_TTL, MAX_PAGES, NO_INSTANCE, Page, Pages, inject_helper, page_policy, reply,
    };
    use crate::auth::{Principal, tests::auth};
    use crate::node::SELF_FRAME_PREFIX;

    const ID: &str = "tree";
    const CAP: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    const PATH: &str = "docs/Hello world.html";
    const FIXTURE: &str = "web/client/src/media/page-reply.json";
    const OFF: &str = "sandbox allow-scripts allow-popups allow-popups-to-escape-sandbox; default-src 'none'; script-src root/ helper 'unsafe-inline' 'unsafe-eval'; style-src root/ 'unsafe-inline'; img-src root/ data: blob:; font-src root/ data:; media-src root/ data: blob:; frame-src root/; connect-src 'none'; worker-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'self'";
    const ON: &str = "sandbox allow-scripts allow-popups allow-popups-to-escape-sandbox; default-src 'none'; script-src root/ helper 'unsafe-inline' 'unsafe-eval' https:; style-src root/ 'unsafe-inline' https:; img-src root/ data: blob: https:; font-src root/ data: https:; media-src root/ data: blob: https:; frame-src root/ https:; connect-src 'none'; worker-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'self'";

    fn entry(now: Instant) -> Entry {
        Entry {
            id: ID.into(),
            instance: NO_INSTANCE.into(),
            holder: Principal::Cli,
            generation: 0,
            last_use: now,
            page: Page {
                path: PATH.into(),
                revision: None,
                draft: None,
                remote: false,
            },
        }
    }

    #[test_case(true, ON; "remote_allowed")]
    #[test_case(false, OFF; "remote_blocked")]
    fn page_csp(remote: bool, expected: &str) {
        assert_eq!(page_policy("root/", "helper", remote), expected);
    }

    #[test_case(""; "no_doctype")]
    #[test_case("\u{feff}"; "bom")]
    #[test_case("   \n"; "leading_whitespace")]
    #[test_case("<!--a--> <!--b-->\n"; "comments")]
    #[test_case("\u{feff} \n<!--a--> <!DoCtYpE html>"; "doctype_after_trivia")]
    fn page_helper_follows_prologue(prologue: &str) {
        assert_eq!(
            inject_helper(format!("{prologue}<p>hi").as_bytes(), "tag"),
            format!("{prologue}tag<p>hi").as_bytes()
        );
    }

    #[test_case(false; "idle_expiry")]
    #[test_case(true; "sign_out_all")]
    fn page_expires(sign_out: bool) {
        let (_temp, auth) = auth();
        let now = Instant::now();
        let pages = Pages::default();
        pages.insert(CAP.into(), entry(now));
        let read = |now| pages.access(CAP, (ID, NO_INSTANCE, None), &auth, now, |_| Ok(()));
        let used = now + IDLE_TTL / 2;
        read(used).unwrap();
        let denied = if sign_out {
            auth.sign_out_all().unwrap();
            used
        } else {
            used + IDLE_TTL
        };
        assert_eq!(read(denied).unwrap_err().status, StatusCode::NOT_FOUND);
    }

    #[test]
    fn page_lru_keeps_recently_read_entry() {
        let (_temp, auth) = auth();
        let now = Instant::now();
        let pages = Pages::default();
        for n in 0..MAX_PAGES.get() {
            pages.insert(n.to_string(), entry(now));
        }
        let read = |cap| pages.access(cap, (ID, NO_INSTANCE, None), &auth, now, |_| Ok(()));
        read("0").unwrap();
        pages.insert(CAP.into(), entry(now));
        assert_eq!(read("1").unwrap_err().status, StatusCode::NOT_FOUND);
        read("0").unwrap();
    }

    #[test]
    fn page_reply_wire_fixture() {
        let reply = reply(SELF_FRAME_PREFIX, CAP.into(), &entry(Instant::now()), false);
        let rendered = format!("{}\n", serde_json::to_string_pretty(&reply).unwrap());
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(FIXTURE);
        if env::var_os("UPDATE_MEDIA_FIXTURES").is_some() {
            fs::write(&path, &rendered).unwrap();
        }
        assert_eq!(fs::read_to_string(path).unwrap(), rendered);
    }
}
