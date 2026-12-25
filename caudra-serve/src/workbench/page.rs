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
use caudra_storage::StateDir;
use caudra_storage::remote_content;
use caudra_storage::sessions::SessionDatabase;
use http::header::{
    ACCESS_CONTROL_ALLOW_ORIGIN, CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE,
    REFERRER_POLICY, X_CONTENT_TYPE_OPTIONS,
};
use http::{HeaderMap, StatusCode, Uri};
use lru::LruCache;
use serde::{Deserialize, Serialize};

use super::files::FileQuery;
use super::git::BlobQuery;
use super::{Access, ApiError, TEXT_BODY_LIMIT, run, run_while_asked};
use crate::auth::{Auth, Principal, random_token, request_host};
use crate::browser::{ANY_ORIGIN, CROSS_ORIGIN, CROSS_ORIGIN_RESOURCE_POLICY, RESOURCE_CSP};
use crate::link::Selection;
use crate::node::NodeState;
use crate::routes::{NO_REFERRER, NO_SNIFF, NO_STORE};

const MAX_PAGES: NonZeroUsize = NonZeroUsize::new(128).unwrap();
const IDLE_TTL: Duration = Duration::from_secs(15 * 60);
pub(crate) const UNSELECTED_INSTANCE: &str = "_";
pub(crate) const PAGE_SEGMENT: &str = "page";
pub(crate) const HELPER_SEGMENT: &str = "page-helper";
const PAGES_ROUTE: &str = "/worktrees/{id}/pages";
const PAGE_ROUTE: &str = "/worktrees/{id}/pages/{cap}";
const DRAFT_ROUTE: &str = "/worktrees/{id}/pages/{cap}/draft";
const KEEP_ROUTE: &str = "/worktrees/{id}/pages/{cap}/keep";
const TRUST_ROUTE: &str = "/worktrees/{id}/remote-content";
const FRAME_ROUTE: &str = "/worktrees/{id}/page/{cap}/{instance}/{*path}";
const HELPER_ROUTE: &str = "/worktrees/{id}/page-helper/{instance}/page-helper.js";
const HELPER_FILE: &str = "page-helper.js";
const HELPER: &str = include_str!("page-helper.js");
const HTML: &str = "text/html";
const UTF8_HTML: &str = "text/html; charset=utf-8";
const JS: &str = "text/javascript";
/// What a page may load without `connect-src`: nothing a script could only
/// fetch, such as JSON or WebAssembly, so nothing else is served.
const EXTENSIONS: &[(&str, &str)] = &[
    ("htm", HTML),
    ("html", HTML),
    ("css", "text/css"),
    ("js", JS),
    ("mjs", JS),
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
    ("m4a", "audio/mp4"),
    ("flac", "audio/flac"),
    ("wav", "audio/wav"),
    ("ogg", "audio/ogg"),
    ("mp4", "video/mp4"),
    ("webm", "video/webm"),
    ("vtt", "text/vtt"),
];
const UTF8_BOM: &[u8] = b"\xef\xbb\xbf";
const UTF16_LE_BOM: &[u8] = b"\xff\xfe";
const UTF16_BE_BOM: &[u8] = b"\xfe\xff";
/// What a UTF-16 unit outside ASCII reads as while finding the prologue.
const NON_ASCII: u8 = 0xff;
const DOCTYPE: &[u8] = b"<!doctype";
const COMMENT_START: &[u8] = b"<!--";
const COMMENT_END: &[u8] = b"-->";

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

    /// Runs `work` on the page `cap` names, when `scope` reaches it. Only its
    /// holder's calls keep it alive, never the frame's reads, so a leaked URL
    /// dies [`IDLE_TTL`] after the holder last kept it.
    fn access<T>(
        &self,
        cap: &str,
        scope: &Scope,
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
        if !scope.reaches(entry) {
            return Err(StatusCode::NOT_FOUND.into());
        }
        let entry = pages.get_mut(cap).ok_or(StatusCode::NOT_FOUND)?;
        if scope.holder.is_some() {
            entry.last_use = now;
        }
        work(&mut entry.page)
    }
}

/// Where a request for a page comes from: the worktree and instance it names,
/// and for an API call the principal, who must be the page's holder.
struct Scope<'a> {
    id: &'a str,
    instance: &'a str,
    holder: Option<&'a Principal>,
}

impl<'a> Scope<'a> {
    fn held(id: &'a str, selection: &'a Selection, holder: &'a Principal) -> Self {
        Self {
            id,
            instance: selection.instance.as_deref().unwrap_or(UNSELECTED_INSTANCE),
            holder: Some(holder),
        }
    }

    fn reaches(&self, entry: &Entry) -> bool {
        entry.id == self.id
            && entry.instance == self.instance
            && self.holder.is_none_or(|holder| holder == &entry.holder)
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
        .route(KEEP_ROUTE, post(keep))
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
    if path.is_empty() || !visible(path) {
        return Err(StatusCode::NOT_FOUND.into());
    }
    Ok(confined::validate(path)?)
}

fn visible(path: &str) -> bool {
    !path.split('/').any(|part| part.starts_with('.'))
}

/// Whether the worktree file a requested path resolves to may be served:
/// visible and of a served type itself, so a link widens neither rule.
fn servable(resolved: &str) -> bool {
    visible(resolved) && content_type(resolved).is_some()
}

pub(crate) fn encoded(path: &str) -> String {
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
        "{prefix}/worktrees/{}/{PAGE_SEGMENT}/{cap}/{}/",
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
    if content_type(&request.path) != Some(HTML) {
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
        instance: selection
            .instance
            .unwrap_or_else(|| UNSELECTED_INSTANCE.into()),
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
    let scope = Scope::held(&id, &selection, &holder);
    state
        .pages
        .access(&cap, &scope, &state.auth, Instant::now(), |page| {
            check_size(&page.path, bytes.len())?;
            page.draft = Some(bytes);
            Ok(StatusCode::NO_CONTENT)
        })
}

async fn keep(
    State(state): State<Arc<NodeState>>,
    Path((id, cap)): Path<(String, String)>,
    Extension(holder): Extension<Principal>,
    Query(selection): Query<Selection>,
) -> Result<StatusCode, ApiError> {
    let scope = Scope::held(&id, &selection, &holder);
    state
        .pages
        .access(&cap, &scope, &state.auth, Instant::now(), |_| {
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
        if !Scope::held(&id, &selection, &holder).reaches(entry) {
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
        trusted(&directory, root, &path, action)
    })
    .await
}

/// Applies `action` to the trust of the file `path` resolves to, and answers
/// whether that file may load remote content now.
fn trusted(directory: &StateDir, root: &Root, path: &str, action: Trust) -> Result<bool, ApiError> {
    let key = root.resolve(path)?;
    let key = key.to_str().ok_or(confined::Error::Path)?;
    let db = SessionDatabase::open_state(directory).map_err(internal)?;
    match action {
        Trust::Read => remote_content::remembers(&db, key),
        Trust::Remember => remote_content::remember(&db, key).map(|()| true),
        Trust::Forget => remote_content::forget(&db, key).map(|()| false),
    }
    .map_err(internal)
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

fn content_type(path: &str) -> Option<&'static str> {
    let extension = FilePath::new(path).extension()?.to_str()?;
    EXTENSIONS
        .iter()
        .find(|(key, _)| extension.eq_ignore_ascii_case(key))
        .map(|(_, kind)| *kind)
}

fn page_policy(served: &str, helper: &str, remote: bool) -> String {
    let https = if remote { " https:" } else { "" };
    format!(
        "sandbox allow-scripts allow-popups; default-src 'none'; script-src {served} {helper} 'unsafe-inline' 'unsafe-eval'{https}; style-src {served} 'unsafe-inline'{https}; img-src {served} data: blob:{https}; font-src {served} data:{https}; media-src {served} data: blob:{https}; frame-src {served}{https}; connect-src 'none'; worker-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'"
    )
}

/// `bytes` with `tag` after its byte order mark, leading whitespace, comments
/// and doctype, encoded as the mark says.
fn inject_helper(bytes: &[u8], tag: &str) -> Vec<u8> {
    let (at, tag) = if let Some(body) = bytes.strip_prefix(UTF16_LE_BOM) {
        (
            UTF16_LE_BOM.len() + utf16_prologue(body, u16::from_le_bytes),
            utf16(tag, u16::to_le_bytes),
        )
    } else if let Some(body) = bytes.strip_prefix(UTF16_BE_BOM) {
        (
            UTF16_BE_BOM.len() + utf16_prologue(body, u16::from_be_bytes),
            utf16(tag, u16::to_be_bytes),
        )
    } else {
        let body = bytes.strip_prefix(UTF8_BOM).unwrap_or(bytes);
        (
            bytes.len() - body.len() + prologue(body),
            tag.as_bytes().to_vec(),
        )
    };
    [&bytes[..at], &tag, &bytes[at..]].concat()
}

/// How many bytes of `body` its leading whitespace, comments and doctype take.
fn prologue(body: &[u8]) -> usize {
    let mut rest = body;
    loop {
        rest = rest.trim_ascii_start();
        if let Some(comment) = rest.strip_prefix(COMMENT_START)
            && let Some(end) = memchr::memmem::find(comment, COMMENT_END)
        {
            rest = &comment[end + COMMENT_END.len()..];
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
    body.len() - rest.len()
}

/// [`prologue`] of UTF-16 `body`, read one unit at a time.
fn utf16_prologue(body: &[u8], decode: fn([u8; 2]) -> u16) -> usize {
    let (units, _) = body.as_chunks::<2>();
    let narrowed: Vec<u8> = units
        .iter()
        .map(|&unit| {
            u8::try_from(decode(unit))
                .ok()
                .filter(u8::is_ascii)
                .unwrap_or(NON_ASCII)
        })
        .collect();
    size_of::<u16>() * prologue(&narrowed)
}

fn utf16(text: &str, encode: fn(u16) -> [u8; 2]) -> Vec<u8> {
    text.encode_utf16().flat_map(encode).collect()
}

fn resource(bytes: Bytes, kind: &'static str) -> Response {
    (
        [
            (CONTENT_TYPE, kind),
            (CONTENT_SECURITY_POLICY, RESOURCE_CSP),
            (CROSS_ORIGIN_RESOURCE_POLICY, CROSS_ORIGIN),
            (ACCESS_CONTROL_ALLOW_ORIGIN, ANY_ORIGIN),
            (X_CONTENT_TYPE_OPTIONS, NO_SNIFF),
            (REFERRER_POLICY, NO_REFERRER),
            (CACHE_CONTROL, NO_STORE),
        ],
        bytes,
    )
        .into_response()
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
            (ACCESS_CONTROL_ALLOW_ORIGIN, ANY_ORIGIN),
            (X_CONTENT_TYPE_OPTIONS, NO_SNIFF),
            (REFERRER_POLICY, NO_REFERRER),
            (CACHE_CONTROL, NO_STORE),
        ],
        inject_helper(bytes, &format!("<script src=\"{helper}\"></script>")),
    )
        .into_response()
}

impl Page {
    fn read(self, root: &Root, path: &str, stop: &dyn Fn() -> bool) -> Result<Bytes, ApiError> {
        let document = path == self.path;
        if document && let Some(draft) = self.draft {
            return Ok(draft);
        }
        Ok(match self.revision {
            Some(revision) => revision.at(path.to_owned(), document).bytes(root, stop)?,
            None => root
                .read_accepted(path, servable)?
                .ok_or(StatusCode::NOT_FOUND)?,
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
    let kind = content_type(&path).ok_or(StatusCode::NOT_FOUND)?;
    let scope = Scope {
        id: &id,
        instance: &instance,
        holder: None,
    };
    let page = state
        .pages
        .access(&cap, &scope, &state.auth, Instant::now(), |page| {
            Ok(page.clone())
        })?;
    let base = served(&state.frame_prefix, &id, &cap, &instance);
    let helper = format!(
        "{}/worktrees/{}/{HELPER_SEGMENT}/{}/{HELPER_FILE}",
        state.frame_prefix,
        encoded(&id),
        encoded(&instance)
    );
    let directory = state.state_dir.clone();
    let (bytes, remote) = run_while_asked(state, id, move |root, stop| {
        let allowed = page.remote && path == page.path;
        let bytes = page.read(root, &path, stop)?;
        let remote = kind == HTML && (allowed || trusted(&directory, root, &path, Trust::Read)?);
        Ok((bytes, remote))
    })
    .await?;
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
        Entry, IDLE_TTL, MAX_PAGES, Page, Pages, Scope, UNSELECTED_INSTANCE, inject_helper,
        page_policy, reply, utf16,
    };
    use crate::auth::{Principal, tests::auth};
    use crate::node::SELF_FRAME_PREFIX;

    const ID: &str = "tree";
    const CAP: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    const PATH: &str = "docs/Hello world.html";
    const FIXTURE: &str = "web/client/src/media/page-reply.json";
    const OFF: &str = "sandbox allow-scripts allow-popups; default-src 'none'; script-src root/ helper 'unsafe-inline' 'unsafe-eval'; style-src root/ 'unsafe-inline'; img-src root/ data: blob:; font-src root/ data:; media-src root/ data: blob:; frame-src root/; connect-src 'none'; worker-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'";
    const ON: &str = "sandbox allow-scripts allow-popups; default-src 'none'; script-src root/ helper 'unsafe-inline' 'unsafe-eval' https:; style-src root/ 'unsafe-inline' https:; img-src root/ data: blob: https:; font-src root/ data: https:; media-src root/ data: blob: https:; frame-src root/ https:; connect-src 'none'; worker-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'";

    fn entry(now: Instant) -> Entry {
        Entry {
            id: ID.into(),
            instance: UNSELECTED_INSTANCE.into(),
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

    #[test_case(u16::to_le_bytes, ""; "little_endian")]
    #[test_case(u16::to_be_bytes, ""; "big_endian")]
    #[test_case(u16::to_le_bytes, " <!--\u{e9}--> <!doctype html>"; "little_endian_prologue")]
    #[test_case(u16::to_be_bytes, " <!--\u{e9}--> <!doctype html>"; "big_endian_prologue")]
    fn page_helper_follows_utf16_prologue(encode: fn(u16) -> [u8; 2], prologue: &str) {
        let page = |tag| utf16(&format!("\u{feff}{prologue}{tag}<p>h\u{e9}"), encode);
        assert_eq!(inject_helper(&page(""), "tag"), page("tag"));
    }

    fn scope(holder: Option<&Principal>) -> Scope<'_> {
        Scope {
            id: ID,
            instance: UNSELECTED_INSTANCE,
            holder,
        }
    }

    #[test_case(None, false; "frame_reads_keep_nothing")]
    #[test_case(Some(Principal::Cli), true; "holder_keeps_alive")]
    fn page_idle_expiry(keeper: Option<Principal>, alive: bool) {
        let (_temp, auth) = auth();
        let now = Instant::now();
        let pages = Pages::default();
        pages.insert(CAP.into(), entry(now));
        let read = |holder, at| pages.access(CAP, &scope(holder), &auth, at, |_| Ok(()));
        read(keeper.as_ref(), now + IDLE_TTL / 2).unwrap();
        assert_eq!(read(None, now + IDLE_TTL).is_ok(), alive);
    }

    #[test]
    fn page_expires_on_sign_out_all() {
        let (_temp, auth) = auth();
        let now = Instant::now();
        let pages = Pages::default();
        pages.insert(CAP.into(), entry(now));
        auth.sign_out_all().unwrap();
        let read = pages.access(CAP, &scope(None), &auth, now, |_| Ok(()));
        assert_eq!(read.unwrap_err().status, StatusCode::NOT_FOUND);
    }

    #[test]
    fn page_lru_keeps_recently_read_entry() {
        let (_temp, auth) = auth();
        let now = Instant::now();
        let pages = Pages::default();
        for n in 0..MAX_PAGES.get() {
            pages.insert(n.to_string(), entry(now));
        }
        let read = |cap| pages.access(cap, &scope(None), &auth, now, |_| Ok(()));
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
