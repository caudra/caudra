//! Apps in the web UI (experimental): the installed apps, their tools called from a page, and
//! the sandboxed frame an app's UI runs in.
//!
//! A frame opens in two steps. A signed-in page asks for a frame ticket for the revision it
//! shows, then points an iframe at the ticket's URL. The ticket opens the frame document once,
//! shortly after it was minted, and the document mints a capability its URLs carry in place of
//! a credential: the frame's scripts load only from `/apps/files/<cap>/`, which serves that
//! revision's compiled modules and the runtime the web UI build put in `app-frame/`, and nothing
//! else. The document's policy sandboxes it into an opaque origin, so it never reaches the
//! page's token. Its tool calls go through the page, which calls `POST /api/apps/{name}/call`
//! with its own credential. A deny of the user's global permission rules refuses the call. A
//! tool that writes asks the user first, unless the user chose to remember the approval, which
//! holds until the tool, the app's code or its authority changes; a rule that allows the call
//! asks all the same.
//!
//! Tickets and capabilities live in memory, end with their device's sign-in or when the page
//! releases its frame, and are bounded in number, each browser's oldest giving way to its
//! newest. A capability lives an hour past its last use, and twelve hours at most.
//!
//! Every stream of `/api/events` opens with `apps`, each app's active revision, state clock and
//! activity clock, then hears `apps_changed` as an app is published, rolled back, removed, its
//! state changes, or its runs, trigger occurrences, connections or pauses change, in this process
//! or another: the hub reads the clocks with every poll while a stream is open.
//!
//! The apps page's own routes are in [`page`].

use std::collections::{BTreeMap, HashMap};
#[cfg(test)]
use std::fs;
#[cfg(test)]
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Extension, Json, Router};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use caudra_agent::apps::health::Dependencies;
use caudra_agent::apps::host::AgentAppHost;
use caudra_agent::apps::{connections, shared, web_secrets};
use caudra_agent::cancel::CancelToken;
use caudra_agent::code::apps::web_call_refusal;
use caudra_agent::code::names::is_reserved;
use caudra_apps::store::StoreError;
use caudra_apps::ui::UI_ENTRY_MODULE;
use caudra_apps::{AppClock, Apps, Caller, InvokeError, ToolSpec, TriggerView, trigger_views};
use caudra_config::load_global_permissions;
use caudra_storage::StateDir;
use caudra_storage::apps::{AppBinding, Principal as RunPrincipal};
use http::header::{
    ACCESS_CONTROL_ALLOW_ORIGIN, CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, ORIGIN,
    REFERRER_POLICY, X_CONTENT_TYPE_OPTIONS,
};
use http::{HeaderMap, HeaderValue, StatusCode, Uri};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::task;
use tokio_util::sync::CancellationToken;
use url::Url;

use self::watch::HealthWatch;
use crate::Ingress;
use crate::app_triggers::now_ms;
#[cfg(feature = "web-ui")]
use crate::assets::web_ui_file;
use crate::auth::{Principal, random_token, request_host, unauthorized};
use crate::connect::HTTPS_SCHEME;
use crate::instance::HTTP_SCHEME;
#[cfg(not(feature = "web-ui"))]
use crate::placeholder::web_ui_file;
use crate::push::AppNotices;
use crate::routes::{AppState, INTERFACE_SANDBOX, NO_REFERRER, NO_SNIFF, NO_STORE};

mod page;
mod watch;

pub(crate) const APPS_PATH: &str = "/api/apps";
const FRAME_TICKET_PATH: &str = "/api/apps/{name}/versions/{revision}/frame-ticket";
const CALL_PATH: &str = "/api/apps/{name}/call";
const FRAME_RELEASE_PATH: &str = "/api/apps/{name}/frames/{frame}";
const FRAME_PATH: &str = "/apps/frame/{ticket}";
const FRAME_PREFIX: &str = "/apps/frame/";
const FILES_PATH: &str = "/apps/files/{cap}/{*path}";
const FILES_PREFIX: &str = "/apps/files/";
/// Where a capability's path names one of the revision's compiled modules.
const APP_SEGMENT: &str = "app/";
/// Where a capability's path names a file of the frame runtime.
const RUNTIME_SEGMENT: &str = "runtime/";
/// The web UI build's directory of the frame runtime.
const RUNTIME_DIR: &str = "app-frame";
const MANIFEST_FILE: &str = "manifest.json";
/// The bare specifiers the frame's import map takes from the runtime's manifest.
const RUNTIME_IMPORTS: [&str; 4] = [
    "react",
    "react/jsx-runtime",
    "react-dom/client",
    "@caudra/app-ui",
];
/// The bare specifier the runtime's mount imports the app's UI by.
const ENTRY_SPECIFIER: &str = "@caudra/app-entry";
/// The marks a runtime file name holds beside ASCII letters and digits.
const FILE_NAME_MARKS: [char; 4] = ['.', '_', '-', '/'];
const TICKET_LIFETIME: Duration = Duration::from_secs(60);
/// How often the server reads where the apps stand while no page asks, so a change of health is
/// pushed.
const HEALTH_EVERY: Duration = Duration::from_secs(5);
/// How long a capability lives unused.
const CAP_IDLE: Duration = Duration::from_secs(60 * 60);
/// How long a capability lives however often it is used.
const CAP_LIFETIME: Duration = Duration::from_secs(12 * 60 * 60);
/// The most tickets, and apart from them capabilities, alive at once.
const MAX_GRANTS: usize = 256;
/// The most tickets, and apart from them capabilities, one browser or the command line holds.
const MAX_GRANTS_PER_HOLDER: usize = 32;
const ANY_ORIGIN: &str = "*";
const HTML: &str = "text/html; charset=utf-8";
const JAVASCRIPT: &str = "text/javascript; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";
const OCTET_STREAM: &str = "application/octet-stream";
const CONTENT_TYPES: [(&str, &str); 6] = [
    ("js", JAVASCRIPT),
    ("mjs", JAVASCRIPT),
    ("css", CSS),
    ("woff2", "font/woff2"),
    ("svg", "image/svg+xml"),
    ("png", "image/png"),
];
/// Input kinds of a call refused before its tool ran.
const INPUT_KIND: &str = "input";
const STATE_KIND: &str = "state";
/// The kind of a call the user's permission rules refuse, as a chat call's refusal names it.
const DENIED_KIND: &str = "denied";
pub(crate) const APPS_OFF: &str = "Apps are experimental and off on the running server. Set `apps = true` under [experimental] in the global caudra.toml, then restart caudra serve.\n";
pub(crate) const NO_RUNTIME: &str = "This build of Caudra has no app frame runtime: build it with the web UI (the web-ui feature).\n";
pub(crate) const BROKEN_RUNTIME: &str =
    "The app frame runtime's manifest.json does not read; rebuild the web UI.\n";
pub(crate) const NO_APP: &str = "No installed app has this name.\n";
pub(crate) const NO_UI: &str = "This revision of the app has no UI.\n";
pub(crate) const NO_TOOL: &str = "The app has no tool with this name.\n";
pub(crate) const SPENT_TICKET: &str =
    "This frame link was used already or expired. Open the app again.\n";
pub(crate) const TOO_MANY_FRAMES: &str =
    "Too many app frames are opening at once. Try again in a moment.\n";
pub(crate) const NOT_A_BROWSER: &str = "Only a signed-in browser or the command line opens apps.\n";
pub(crate) const NO_ORIGIN: &str = "The request names no origin a frame could load from.\n";
const FAILED: &str = "The app could not be reached; the server log says why.\n";
const NO_RANDOMNESS: &str = "No secure random source.\n";

/// Where the frame runtime's files come from: the embedded web UI build, or in tests a
/// directory of their own.
enum Runtime {
    Embedded,
    #[cfg(test)]
    Dir(PathBuf),
}

impl Runtime {
    fn file(&self, relative: &str) -> Option<Bytes> {
        match self {
            Self::Embedded => web_ui_file(&format!("{RUNTIME_DIR}/{relative}")),
            #[cfg(test)]
            Self::Dir(dir) => fs::read(dir.join(relative)).ok().map(Bytes::from),
        }
    }
}

/// What the web UI build wrote of its frame runtime: the module each of [`RUNTIME_IMPORTS`]
/// maps to, the module that mounts the app, the stylesheets, and every other file those load.
#[derive(Debug, Deserialize)]
struct Manifest {
    imports: BTreeMap<String, String>,
    mount: String,
    styles: Vec<String>,
    #[serde(default)]
    files: Vec<String>,
}

impl Manifest {
    fn read(bytes: &[u8]) -> Option<Self> {
        let manifest: Self = serde_json::from_slice(bytes).ok()?;
        let complete = manifest.imports.len() == RUNTIME_IMPORTS.len()
            && RUNTIME_IMPORTS
                .iter()
                .all(|specifier| manifest.imports.contains_key(*specifier));
        (complete && manifest.listed().all(|name| runtime_file_name(name))).then_some(manifest)
    }

    fn listed(&self) -> impl Iterator<Item = &String> {
        self.imports
            .values()
            .chain([&self.mount])
            .chain(&self.styles)
            .chain(&self.files)
    }

    fn lists(&self, file: &str) -> bool {
        file != MANIFEST_FILE && self.listed().any(|listed| listed == file)
    }
}

/// A name relative to the runtime directory that stays inside it and needs no escaping in a
/// URL or an HTML attribute.
fn runtime_file_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|mark| mark.is_ascii_alphanumeric() || FILE_NAME_MARKS.contains(&mark))
        && name
            .split('/')
            .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

/// What a ticket or a capability opens: one app's revision, for the origin of the page that
/// asked, until it expires, its holder releases it, or its device signs out.
#[derive(Clone)]
struct Grant {
    app: String,
    revision: String,
    origin: String,
    /// Who asked for the frame: only they release it, and it counts against their limit.
    holder: Principal,
    /// The ticket the frame opened with, which names the frame for its release.
    frame: String,
    minted: Instant,
    /// Moves on as a capability is used, never past `ends`.
    expires: Instant,
    ends: Instant,
    signed_out: CancellationToken,
}

impl Grant {
    fn alive(&self, now: Instant) -> bool {
        now < self.expires && !self.signed_out.is_cancelled()
    }
}

/// The apps half of the server's state, while `[experimental] apps` is on.
pub(crate) struct AppFrames {
    state_dir: StateDir,
    runtime: Runtime,
    manifest: OnceLock<Result<Arc<Manifest>, &'static str>>,
    tickets: Mutex<HashMap<String, Grant>>,
    caps: Mutex<HashMap<String, Grant>>,
    /// Where the apps stood at the newest read published, and that read's number.
    clocks: Mutex<(u64, Arc<BTreeMap<String, AppStand>>)>,
    /// Numbers each read of where the apps stand as it begins.
    reads: AtomicU64,
    health: HealthWatch,
}

/// Where an installed app stands: its clocks, and its health clock, which moves as its health
/// or the reasons behind it change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AppStand {
    pub clock: AppClock,
    pub health_clock: u64,
}

impl AppFrames {
    /// Frames of the apps of `state_dir`, whose changes of health go out through `notices`.
    pub(crate) fn new(state_dir: StateDir, notices: Option<AppNotices>) -> Self {
        Self::serving(state_dir, Runtime::Embedded, notices)
    }

    /// Frames whose runtime is read from `dir` in place of the embedded build.
    #[cfg(test)]
    pub(crate) fn with_runtime(
        state_dir: StateDir,
        dir: PathBuf,
        notices: Option<AppNotices>,
    ) -> Self {
        Self::serving(state_dir, Runtime::Dir(dir), notices)
    }

    fn serving(state_dir: StateDir, runtime: Runtime, notices: Option<AppNotices>) -> Self {
        Self {
            health: HealthWatch::new(state_dir.clone(), notices),
            state_dir,
            runtime,
            manifest: OnceLock::new(),
            tickets: Mutex::default(),
            caps: Mutex::default(),
            clocks: Mutex::default(),
            reads: AtomicU64::default(),
        }
    }

    /// Whether a change of an app's health is pushed to the user's devices.
    pub(crate) fn pushes(&self) -> bool {
        self.health.pushes()
    }

    /// Reads where the apps stand every [`HEALTH_EVERY`] until `stop`, so an app that starts to
    /// fail or to need setup is pushed while no page is open. Only worth running while
    /// [`Self::pushes`]: a page's event stream reads where they stand itself.
    pub(crate) async fn watch_health(self: Arc<Self>, stop: CancellationToken) {
        loop {
            let frames = Arc::clone(&self);
            if let Err(error) = task::spawn_blocking(move || frames.clocks()).await {
                tracing::error!(%error, "reading where the apps stand did not finish");
            }
            tokio::select! {
                () = stop.cancelled() => return,
                () = tokio::time::sleep(HEALTH_EVERY) => {}
            }
        }
    }

    fn manifest(&self) -> Result<Arc<Manifest>, &'static str> {
        self.manifest
            .get_or_init(|| {
                let bytes = self.runtime.file(MANIFEST_FILE).ok_or(NO_RUNTIME)?;
                Manifest::read(&bytes).map(Arc::new).ok_or(BROKEN_RUNTIME)
            })
            .clone()
    }

    fn apps(&self) -> Result<Arc<Apps>, Box<Response>> {
        shared(&self.state_dir).map_err(|error| {
            tracing::error!(%error, "the apps did not open");
            Box::new((StatusCode::INTERNAL_SERVER_ERROR, FAILED).into_response())
        })
    }

    /// Where each installed app stands, read again, its health assessed again as
    /// [`HealthWatch::check`] does. A read that fails, or that began before the one published
    /// last, keeps what that one read, so a stream hears no change it did not see and never
    /// goes back. Blocks.
    pub(crate) fn clocks(&self) -> Arc<BTreeMap<String, AppStand>> {
        let number = self.reads.fetch_add(1, Ordering::Relaxed) + 1;
        let read = shared(&self.state_dir)
            .map_err(|error| error.to_string())
            .and_then(|apps| {
                let clocks = apps.clocks().map_err(|error| error.to_string())?;
                let health = self.health.check(&apps, &clocks);
                Ok((clocks, health))
            });
        let mut kept = lock(&self.clocks);
        match read {
            Ok(_) if number < kept.0 => {}
            Ok((clocks, health)) => {
                kept.0 = number;
                kept.1 = Arc::new(
                    clocks
                        .into_iter()
                        .map(|clock| {
                            let health_clock = health.get(&clock.name).copied().unwrap_or_default();
                            (
                                clock.name.clone(),
                                AppStand {
                                    clock,
                                    health_clock,
                                },
                            )
                        })
                        .collect(),
                );
            }
            Err(error) => tracing::debug!(%error, "could not read the apps' clocks"),
        }
        Arc::clone(&kept.1)
    }

    /// Keeps `grant` under `token`. A holder past their limit loses their oldest grant to it,
    /// and past the limit of all, the grant is refused.
    fn mint(
        grants: &Mutex<HashMap<String, Grant>>,
        token: String,
        grant: Grant,
    ) -> Result<(), Box<Response>> {
        let now = Instant::now();
        let mut grants = lock(grants);
        grants.retain(|_, kept| kept.alive(now));
        let held = grants
            .values()
            .filter(|kept| kept.holder == grant.holder)
            .count();
        if held >= MAX_GRANTS_PER_HOLDER {
            let oldest = grants
                .iter()
                .filter(|(_, kept)| kept.holder == grant.holder)
                .min_by_key(|(_, kept)| kept.minted)
                .map(|(token, _)| token.clone());
            if let Some(oldest) = oldest {
                tracing::debug!(app = %grant.app, "an app frame took the place of its holder's oldest");
                grants.remove(&oldest);
            }
        } else if grants.len() >= MAX_GRANTS {
            tracing::info!(app = %grant.app, "refused an app frame past the limit");
            return Err(Box::new(
                (StatusCode::TOO_MANY_REQUESTS, TOO_MANY_FRAMES).into_response(),
            ));
        }
        grants.insert(token, grant);
        Ok(())
    }

    fn redeem(&self, ticket: &str) -> Option<Grant> {
        lock(&self.tickets)
            .remove(ticket)
            .filter(|grant| grant.alive(Instant::now()))
    }

    /// The grant of `cap`, whose life each use extends.
    fn cap(&self, cap: &str) -> Option<Grant> {
        let now = Instant::now();
        let mut caps = lock(&self.caps);
        let grant = caps.get_mut(cap).filter(|grant| grant.alive(now))?;
        grant.expires = grant.ends.min(now + CAP_IDLE);
        Some(grant.clone())
    }

    /// Ends every frame of `app`, which no longer exists.
    fn forget(&self, app: &str) {
        lock(&self.tickets).retain(|_, grant| grant.app != app);
        lock(&self.caps).retain(|_, grant| grant.app != app);
    }

    fn release(&self, app: &str, frame: &str, holder: &Principal) {
        let released =
            |grant: &Grant| grant.app == app && grant.frame == frame && grant.holder == *holder;
        lock(&self.tickets).retain(|_, grant| !released(grant));
        lock(&self.caps).retain(|_, grant| !released(grant));
    }
}

fn fresh_token() -> Result<String, Box<Response>> {
    random_token().map_err(|error| {
        tracing::error!(%error, "no token for an app frame");
        Box::new((StatusCode::INTERNAL_SERVER_ERROR, NO_RANDOMNESS).into_response())
    })
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The routes behind `/api`'s credential.
pub(crate) fn api_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(APPS_PATH, get(list))
        .route(FRAME_TICKET_PATH, post(frame_ticket))
        .route(CALL_PATH, post(call))
        .route(FRAME_RELEASE_PATH, delete(release))
        .merge(page::routes())
}

/// The routes a ticket or a capability alone opens.
pub(crate) fn frame_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(FRAME_PATH, get(frame))
        .route(FILES_PATH, get(file))
        .layer(middleware::map_response(confined))
}

#[derive(Serialize)]
struct AppsReply {
    apps: Vec<AppView>,
}

#[derive(Serialize)]
struct AppView {
    name: String,
    description: String,
    revision: String,
    ui: bool,
    tools: Vec<ToolView>,
    /// Each schedule with when it next fires; webhooks without.
    triggers: Vec<TriggerView>,
    /// A builtin module holds the name, so chat reaches the app only through `apps.call`.
    shadowed: bool,
    #[serde(flatten)]
    summary: page::Summary,
}

#[derive(Serialize)]
struct ToolView {
    name: String,
    description: String,
    read_only: bool,
    destructive: bool,
}

impl From<&ToolSpec> for ToolView {
    fn from(spec: &ToolSpec) -> Self {
        Self {
            name: spec.name.clone(),
            description: spec.description.clone(),
            read_only: spec.read_only,
            destructive: spec.destructive,
        }
    }
}

#[derive(Serialize)]
struct FrameTicketReply {
    url: String,
    /// What names the frame when the page releases it.
    frame: String,
}

/// Why a request about an app's revision was refused with 409.
#[derive(Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
enum Conflict {
    /// The app is active at `revision` now, not at the one asked about.
    RevisionChanged { revision: String },
    /// The tool writes, and the user has not approved this call. A confirmation names
    /// `approval` back, which holds only while the tool, the app's code and authority, the
    /// connections shown and the input stay what was shown.
    Confirm {
        tool: String,
        description: String,
        destructive: bool,
        input: Value,
        connections: Vec<ConnectionView>,
        approval: String,
    },
}

impl IntoResponse for Conflict {
    fn into_response(self) -> Response {
        (StatusCode::CONFLICT, Json(self)).into_response()
    }
}

/// A connection a call may use, as the user tells it apart from the service's others: its
/// label names the host and the user it signed in as.
#[derive(Serialize)]
struct ConnectionView {
    role: String,
    service: String,
    connection: String,
    label: String,
    identity: String,
    methods: Vec<String>,
}

impl From<AppBinding> for ConnectionView {
    fn from(binding: AppBinding) -> Self {
        Self {
            role: binding.role,
            service: binding.service,
            connection: binding.connection,
            label: binding.label,
            identity: binding.identity,
            methods: binding.methods,
        }
    }
}

#[derive(Deserialize)]
struct CallRequest {
    revision: String,
    tool: String,
    #[serde(default = "empty_input")]
    input: Value,
    #[serde(default)]
    confirm: Option<Confirm>,
    /// The `approval` of the [`Conflict::Confirm`] the user answered.
    #[serde(default)]
    approval: Option<String>,
}

fn empty_input() -> Value {
    json!({})
}

/// The user's answer to [`Conflict::Confirm`].
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Confirm {
    Once,
    Remember,
}

fn frames(state: &AppState) -> Result<&Arc<AppFrames>, Box<Response>> {
    state
        .apps
        .as_ref()
        .ok_or_else(|| Box::new((StatusCode::NOT_FOUND, APPS_OFF).into_response()))
}

/// Runs `work` off the runtime, as every call of [`Apps`] blocks.
async fn blocking(work: impl FnOnce() -> Response + Send + 'static) -> Response {
    task::spawn_blocking(work).await.unwrap_or_else(|error| {
        tracing::error!(%error, "an apps request did not finish");
        (StatusCode::INTERNAL_SERVER_ERROR, FAILED).into_response()
    })
}

/// `GET /api/apps`: every installed app with an active revision, its tools, and how it is doing.
async fn list(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
) -> Response {
    if matches!(principal, Principal::Hub(_)) {
        return (StatusCode::FORBIDDEN, NOT_A_BROWSER).into_response();
    }
    let frames = match frames(&state) {
        Ok(frames) => Arc::clone(frames),
        Err(refusal) => return *refusal,
    };
    let apps = match frames.apps() {
        Ok(apps) => apps,
        Err(refusal) => return *refusal,
    };
    blocking(move || {
        let now = now_ms();
        let dependencies = Dependencies::read(&frames.state_dir);
        let context = dependencies.context(now, apps.stalled_after());
        let views = apps.installed().and_then(|installed| {
            let mut activities = apps.activities(now)?;
            installed
                .into_iter()
                .map(|app| {
                    let activity = activities.remove(&app.meta.name).unwrap_or_default();
                    Ok(AppView {
                        summary: page::summary(&app, &activity, &context),
                        name: app.meta.name.clone(),
                        description: app.meta.description.clone(),
                        ui: apps.has_ui(&app.revision)?,
                        tools: app.meta.tools.iter().map(ToolView::from).collect(),
                        triggers: trigger_views(&app.meta, now),
                        shadowed: is_reserved(&app.meta.name),
                        revision: app.revision.digest,
                    })
                })
                .collect::<Result<Vec<_>, InvokeError>>()
        });
        match views {
            Ok(apps) => Json(AppsReply { apps }).into_response(),
            Err(error) => failed(&error),
        }
    })
    .await
}

/// `POST /api/apps/{name}/versions/{revision}/frame-ticket`: a single-use link to a frame of the
/// app's UI at `revision`, compiled ahead so the frame loads at once.
async fn frame_ticket(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    ingress: Option<Extension<Ingress>>,
    Path((name, revision)): Path<(String, String)>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let frames = match frames(&state) {
        Ok(frames) => Arc::clone(frames),
        Err(refusal) => return *refusal,
    };
    if matches!(principal, Principal::Hub(_)) {
        return (StatusCode::FORBIDDEN, NOT_A_BROWSER).into_response();
    }
    let Some(signed_out) = state.auth.closer(&principal) else {
        return unauthorized();
    };
    if let Err(reason) = frames.manifest() {
        return (StatusCode::SERVICE_UNAVAILABLE, reason).into_response();
    }
    let Some(origin) = page_origin(&uri, &headers, ingress.map(|Extension(ingress)| ingress))
    else {
        return (StatusCode::BAD_REQUEST, NO_ORIGIN).into_response();
    };
    let apps = match frames.apps() {
        Ok(apps) => apps,
        Err(refusal) => return *refusal,
    };
    blocking(move || {
        let active = match apps.active(&name) {
            Ok(Some(active)) => active,
            Ok(None) => return (StatusCode::NOT_FOUND, NO_APP).into_response(),
            Err(error) => return failed(&error),
        };
        if active.revision.digest != revision {
            return Conflict::RevisionChanged {
                revision: active.revision.digest,
            }
            .into_response();
        }
        match apps.ui(&name, &active.revision) {
            Ok(Some(_)) => {}
            Ok(None) => return (StatusCode::NOT_FOUND, NO_UI).into_response(),
            Err(error) => return failed(&error),
        }
        let ticket = match fresh_token() {
            Ok(ticket) => ticket,
            Err(refusal) => return *refusal,
        };
        let now = Instant::now();
        let grant = Grant {
            app: name,
            revision,
            origin,
            holder: principal,
            frame: ticket.clone(),
            minted: now,
            expires: now + TICKET_LIFETIME,
            ends: now + TICKET_LIFETIME,
            signed_out,
        };
        match AppFrames::mint(&frames.tickets, ticket.clone(), grant) {
            Ok(()) => Json(FrameTicketReply {
                url: format!("{FRAME_PREFIX}{ticket}"),
                frame: ticket,
            })
            .into_response(),
            Err(refusal) => *refusal,
        }
    })
    .await
}

/// The origin of the page that asked, as its `Origin` names it, which the hub admitted, or this
/// server's own for the command line. The frame's files load from it, so an admitted foreign
/// origin is treated as a trusted proxy of this server.
fn page_origin(uri: &Uri, headers: &HeaderMap, ingress: Option<Ingress>) -> Option<String> {
    let named = match headers.get(ORIGIN) {
        Some(origin) => origin.to_str().ok()?.to_owned(),
        None => {
            let scheme = match ingress {
                Some(Ingress::Connect) => HTTPS_SCHEME,
                Some(Ingress::Direct) | None => HTTP_SCHEME,
            };
            format!("{scheme}{}", request_host(uri, headers)?)
        }
    };
    let origin = Url::parse(&named).ok()?.origin();
    origin.is_tuple().then(|| origin.ascii_serialization())
}

/// `DELETE /api/apps/{name}/frames/{frame}`: ends the frame of the app a page no longer shows,
/// its ticket or its capability, when the browser that asked for it says so.
async fn release(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    Path((name, frame)): Path<(String, String)>,
) -> Response {
    match frames(&state) {
        Ok(frames) => frames.release(&name, &frame, &principal),
        Err(refusal) => return *refusal,
    }
    StatusCode::NO_CONTENT.into_response()
}

/// `GET /apps/frame/{ticket}`: the frame document, once per ticket.
async fn frame(State(state): State<Arc<AppState>>, Path(ticket): Path<String>) -> Response {
    let frames = match frames(&state) {
        Ok(frames) => frames,
        Err(refusal) => return *refusal,
    };
    let manifest = match frames.manifest() {
        Ok(manifest) => manifest,
        Err(reason) => return (StatusCode::SERVICE_UNAVAILABLE, reason).into_response(),
    };
    let Some(ticket) = frames.redeem(&ticket) else {
        return (StatusCode::NOT_FOUND, SPENT_TICKET).into_response();
    };
    let origin = ticket.origin.clone();
    let now = Instant::now();
    let cap = fresh_token().and_then(|cap| {
        let grant = Grant {
            minted: now,
            expires: now + CAP_IDLE,
            ends: now + CAP_LIFETIME,
            ..ticket
        };
        AppFrames::mint(&frames.caps, cap.clone(), grant).map(|()| cap)
    });
    let cap = match cap {
        Ok(cap) => cap,
        Err(refusal) => return *refusal,
    };
    let nonce = match fresh_token() {
        Ok(nonce) => nonce,
        Err(refusal) => return *refusal,
    };
    let files = format!("{origin}{FILES_PREFIX}{cap}/");
    framed(&manifest, &files, &nonce)
}

/// The frame document that loads the runtime and the app from `files`, and the policies that
/// confine it: an opaque origin that may load scripts and styles from `files` alone, run the one
/// import map whose hash the second policy names, and connect nowhere.
fn framed(manifest: &Manifest, files: &str, nonce: &str) -> Response {
    let runtime = |file: &str| format!("{files}{RUNTIME_SEGMENT}{file}");
    let imports: BTreeMap<&str, String> = manifest
        .imports
        .iter()
        .map(|(specifier, file)| (specifier.as_str(), runtime(file)))
        .chain([(
            ENTRY_SPECIFIER,
            format!("{files}{APP_SEGMENT}{UI_ENTRY_MODULE}"),
        )])
        .collect();
    let import_map = json!({ "imports": imports }).to_string();
    let styles: String = manifest
        .styles
        .iter()
        .map(|style| format!(r#"<link rel="stylesheet" href="{}">"#, runtime(style)))
        .collect();
    let document = format!(
        r#"<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">{styles}<script type="importmap" nonce="{nonce}">{import_map}</script><script type="module" nonce="{nonce}" src="{}"></script></head><body></body></html>"#,
        runtime(&manifest.mount)
    );
    let hash = STANDARD.encode(Sha256::digest(import_map.as_bytes()));
    let policies = [
        format!(
            "sandbox allow-scripts allow-forms; default-src 'none'; script-src 'nonce-{nonce}' {files}; style-src {files}; connect-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'self'"
        ),
        format!("script-src 'sha256-{hash}' {files}"),
    ];
    let mut response = ([(CONTENT_TYPE, HTML)], document).into_response();
    let headers = response.headers_mut();
    for policy in policies {
        match HeaderValue::from_str(&policy) {
            Ok(policy) => {
                headers.append(CONTENT_SECURITY_POLICY, policy);
            }
            Err(error) => {
                tracing::error!(%error, "an app frame's policy is no header value");
                return (StatusCode::INTERNAL_SERVER_ERROR, FAILED).into_response();
            }
        }
    }
    response
}

/// Every reply of the frame routes, refusals axum makes before a handler runs among them, as
/// one no page caches or follows from, and unless its handler set a policy of its own, a
/// document no script runs in.
async fn confined(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers
        .entry(CONTENT_SECURITY_POLICY)
        .or_insert(HeaderValue::from_static(INTERFACE_SANDBOX));
    for (name, value) in [
        (CACHE_CONTROL, NO_STORE),
        (REFERRER_POLICY, NO_REFERRER),
        (X_CONTENT_TYPE_OPTIONS, NO_SNIFF),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

/// `GET /apps/files/{cap}/{*path}`: one of the capability's revision's compiled modules under
/// `app/`, or a file the runtime's manifest lists under `runtime/`, readable from any origin, as
/// the frame's is opaque.
async fn file(
    State(state): State<Arc<AppState>>,
    Path((cap, path)): Path<(String, String)>,
) -> Response {
    let not_found = || StatusCode::NOT_FOUND.into_response();
    let frames = match frames(&state) {
        Ok(frames) => Arc::clone(frames),
        Err(refusal) => return *refusal,
    };
    let Some(grant) = frames.cap(&cap) else {
        return not_found();
    };
    if let Some(module) = path.strip_prefix(APP_SEGMENT) {
        let module = module.to_owned();
        let apps = match frames.apps() {
            Ok(apps) => apps,
            Err(refusal) => return *refusal,
        };
        return blocking(move || {
            let modules = apps
                .store()
                .revision(&grant.app, Some(&grant.revision))
                .map_err(InvokeError::from)
                .and_then(|revision| apps.ui(&grant.app, &revision));
            match modules {
                Ok(Some(modules)) => match modules.get(&module) {
                    Some(bytes) => served(JAVASCRIPT, Bytes::from(bytes.clone())),
                    None => not_found(),
                },
                Ok(None) => not_found(),
                Err(error) => failed(&error),
            }
        })
        .await;
    }
    let Some(runtime) = path.strip_prefix(RUNTIME_SEGMENT) else {
        return not_found();
    };
    let listed = frames
        .manifest()
        .is_ok_and(|manifest| manifest.lists(runtime));
    match listed.then(|| frames.runtime.file(runtime)).flatten() {
        Some(bytes) => served(content_type(runtime), bytes),
        None => not_found(),
    }
}

fn served(content_type: &'static str, bytes: Bytes) -> Response {
    (
        [
            (CONTENT_TYPE, content_type),
            (ACCESS_CONTROL_ALLOW_ORIGIN, ANY_ORIGIN),
        ],
        bytes,
    )
        .into_response()
}

fn content_type(file: &str) -> &'static str {
    file.rsplit_once('.')
        .and_then(|(_, extension)| CONTENT_TYPES.iter().find(|(known, _)| *known == extension))
        .map_or(OCTET_STREAM, |(_, content_type)| content_type)
}

/// `POST /api/apps/{name}/call`: calls a tool of the app at the revision the page shows. A tool
/// that writes asks the user first, through a 409 the page answers by calling again with
/// `confirm`, unless an approval the user chose to remember still holds.
async fn call(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    Path(name): Path<String>,
    body: Result<Json<CallRequest>, JsonRejection>,
) -> Response {
    let frames = match frames(&state) {
        Ok(frames) => Arc::clone(frames),
        Err(refusal) => return *refusal,
    };
    let (run_principal, device) = match &principal {
        Principal::Device(device) => (RunPrincipal::Device, Some(device.to_string())),
        Principal::Cli => (RunPrincipal::CommandLine, None),
        Principal::Hub(_) => return (StatusCode::FORBIDDEN, NOT_A_BROWSER).into_response(),
    };
    let Json(request) = match body {
        Ok(body) => body,
        Err(rejection) => return (StatusCode::BAD_REQUEST, rejection.body_text()).into_response(),
    };
    let apps = match frames.apps() {
        Ok(apps) => apps,
        Err(refusal) => return *refusal,
    };
    let (_cancel_when_dropped, cancel) = CancelToken::new();
    let state_dir = frames.state_dir.clone();
    blocking(move || {
        let caller = Caller {
            principal: run_principal,
            id: device.as_deref(),
        };
        match called(&apps, &state_dir, &name, request, caller, cancel) {
            Ok(response) => response,
            Err(InvokeError::RevisionChanged { active, .. }) => {
                Conflict::RevisionChanged { revision: active }.into_response()
            }
            Err(InvokeError::NotInstalled(_) | InvokeError::Store(StoreError::NotPublished(_))) => {
                (StatusCode::NOT_FOUND, NO_APP).into_response()
            }
            Err(InvokeError::UnknownTool { .. }) => {
                (StatusCode::NOT_FOUND, NO_TOOL).into_response()
            }
            Err(InvokeError::Failed { error, .. }) => {
                refused_call(json!(error.kind), &error.message)
            }
            Err(error @ (InvokeError::InvalidInput(_) | InvokeError::InputTooLarge { .. })) => {
                refused_call(json!(INPUT_KIND), &error.to_string())
            }
            Err(error @ (InvokeError::State { .. } | InvokeError::StateVersion { .. })) => {
                refused_call(json!(STATE_KIND), &error.to_string())
            }
            Err(error) => failed(&error),
        }
    })
    .await
}

/// Calls the tool with exactly the authority read once here: the one a remembered approval is
/// checked against, the one a confirmation was shown, and the one the call runs with.
fn called(
    apps: &Apps,
    state_dir: &StateDir,
    name: &str,
    request: CallRequest,
    caller: Caller<'_>,
    cancel: CancelToken,
) -> Result<Response, InvokeError> {
    let active = apps
        .active(name)?
        .ok_or_else(|| InvokeError::NotInstalled(name.to_owned()))?;
    if active.revision.digest != request.revision {
        return Err(InvokeError::RevisionChanged {
            name: name.to_owned(),
            expected: request.revision,
            active: active.revision.digest,
        });
    }
    let spec = active
        .meta
        .tool(&request.tool)
        .ok_or_else(|| InvokeError::UnknownTool {
            app: name.to_owned(),
            tool: request.tool.clone(),
        })?;
    if let Some(refusal) = web_call_refusal(load_global_permissions(), name, spec, &request.input) {
        return Ok(refused_call(json!(DENIED_KIND), &refusal));
    }
    let authority = apps.ui_authority(name, &request.tool, &request.revision)?;
    if !spec.read_only {
        let approval = authority.approval(name, &request.tool, &request.input);
        match (request.confirm, request.approval) {
            (Some(confirm), Some(echoed)) if echoed == approval => {
                if matches!(confirm, Confirm::Remember) {
                    apps.approve_ui_tool(&request.tool, &authority)?;
                }
            }
            (None, _) if apps.ui_tool_approved(&request.tool, &authority)? => {}
            _ => {
                return Ok(Conflict::Confirm {
                    tool: spec.name.clone(),
                    description: spec.description.clone(),
                    destructive: spec.destructive,
                    input: request.input,
                    connections: authority
                        .bindings
                        .into_iter()
                        .map(ConnectionView::from)
                        .collect(),
                    approval,
                }
                .into_response());
            }
        }
    }
    let host = AgentAppHost::new(web_secrets(), Some(connections(state_dir)), cancel)
        .serving_in(Some(state_dir.clone()));
    let invocation = apps.invoke_ui(
        name,
        &request.tool,
        request.input,
        &authority,
        caller,
        &host,
    )?;
    Ok(Json(json!({ "ok": true, "value": invocation.result })).into_response())
}

/// A call the app or its input refused, which the page shows as the tool's error.
fn refused_call(kind: Value, message: &str) -> Response {
    Json(json!({ "ok": false, "error": { "kind": kind, "message": message } })).into_response()
}

fn failed(error: &InvokeError) -> Response {
    tracing::error!(%error, "an apps request failed");
    (StatusCode::INTERNAL_SERVER_ERROR, FAILED).into_response()
}

#[cfg(test)]
mod tests {
    use std::env;
    use std::fs;
    use std::path::Path;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use caudra_apps::Bundle;
    use caudra_apps::bundle::{APP_SOURCE, UI_DIR};
    use caudra_config::global_config_dir;
    use caudra_storage::StateDir;
    use caudra_storage::apps::{AppBinding, Principal as RunPrincipal};
    use http::header::{
        ACCESS_CONTROL_ALLOW_ORIGIN, CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE,
        REFERRER_POLICY, X_CONTENT_TYPE_OPTIONS,
    };
    use http::{Method, StatusCode};
    use serde_json::{Value, json};
    use sha2::{Digest, Sha256};
    use tempfile::TempDir;
    use test_case::test_case;
    use tokio_util::sync::CancellationToken;
    use url::Url;

    use super::{
        ANY_ORIGIN, APP_SEGMENT, APPS_OFF, APPS_PATH, AppFrames, Apps, CAP_IDLE, CAP_LIFETIME, CSS,
        DENIED_KIND, ENTRY_SPECIFIER, FILES_PREFIX, Grant, JAVASCRIPT, MANIFEST_FILE,
        MAX_GRANTS_PER_HOLDER, NO_APP, NO_RUNTIME, NO_UI, RUNTIME_IMPORTS, RUNTIME_SEGMENT,
        SPENT_TICKET, TICKET_LIFETIME, UI_ENTRY_MODULE, shared,
    };
    use crate::Access;
    use crate::auth::{HubCaller, Principal};
    use crate::routes::{INTERFACE_SANDBOX, NO_REFERRER, NO_SNIFF, NO_STORE};
    use crate::test_server::{OWN_CONFIG_DONE, OWN_CONFIG_ENV, Reply, TestServer, in_own_config};

    const STANDUP: &str = "../caudra-apps/tests/examples/standup";
    const APP: &str = "standup";
    const TRIAGE_EXAMPLE: &str = "../caudra-apps/tests/examples/triage";
    const TRIAGE: &str = "triage";
    const NUDGE: &str = "nudge";
    const TRACKER: &str = "tracker";
    const JIRA: &str = "jira";
    const POST: &str = "POST";
    const CONNECTION_ID: &str = "jira-1";
    const OTHER_CONNECTION_ID: &str = "jira-2";
    const CONNECTION_LABEL: &str = "alice on acme.atlassian.net";
    const CONNECTION_IDENTITY: &str = "alice";
    const ONCE: &str = "once";
    const REMEMBER: &str = "remember";
    const TICKET: &str = "ticket";
    const PERMISSIONS_FILE: &str = "permissions.toml";
    const RULES_VERSION: &str = "version = 4\n\n";
    const OTHER_HOLDER: &str = "another hub";
    const OTHER_HOLDERS_CAP: &str = "theirs";
    const UNKNOWN_APP: &str = "nobody";
    const NOTES: &str = "notes";
    const ADD_NOTE: &str = "add_note";
    const NOTE: &str = "shipped the frame";
    const DESCRIPTION: &str = "Adds a note to today's standup.";
    const WIDER_DESCRIPTION: &str = "Adds a note to today's standup, and keeps it.";
    const EXTRA_UI: &str = "ui/extra.tsx";
    const EXTRA_SOURCE: &str = "export const extra = 1;\n";
    const EXTRA_MODULE: &str = "ui/extra.js";
    const NOTE_LIST_MODULE: &str = "ui/note-list.js";
    const MOUNT: &str = "mount-1.js";
    const STYLE: &str = "mount-1.css";
    const CHUNK: &str = "chunk-1.js";
    const UNLISTED: &str = "unlisted.js";
    const RUNTIME_SOURCE: &str = "export {};\n";
    const STYLE_SOURCE: &str = "main { margin: 0 }\n";
    const IMPORT_MAP_START: &str = r#"<script type="importmap" nonce=""#;
    const SCRIPT_END: &str = "</script>";
    const HASH_SOURCE: &str = "'sha256-";
    const NONCE_SOURCE: &str = "'nonce-";
    const FRAME_SANDBOX: &str = "sandbox allow-scripts allow-forms;";
    const NO_FORM_ACTION: &str = "form-action 'none'";
    const CONFIRM_REASON: &str = "confirm";
    const REVISION_CHANGED_REASON: &str = "revision_changed";
    const INPUT_KIND_TOLD: &str = "input";
    const SCRIPT_KIND: &str = "script";
    const STALE_REVISION: &str = "0000";

    fn manifest() -> Value {
        json!({
            "imports": {
                "react": "react-1.js",
                "react/jsx-runtime": "jsx-runtime-1.js",
                "react-dom/client": "react-dom-client-1.js",
                "@caudra/app-ui": "app-ui-1.js",
            },
            "mount": MOUNT,
            "styles": [STYLE],
            "files": [CHUNK],
        })
    }

    /// A server with apps on, whose frames read the runtime from a directory of the test's,
    /// and a browser's token.
    struct Rig {
        server: TestServer,
        token: String,
        _runtime: TempDir,
    }

    impl Rig {
        fn start() -> Self {
            Self::with_runtime(true)
        }

        fn with_runtime(built: bool) -> Self {
            let runtime = TempDir::new().unwrap();
            if built {
                fs::write(runtime.path().join(MANIFEST_FILE), manifest().to_string()).unwrap();
                let listed = manifest();
                let scripts = listed["imports"]
                    .as_object()
                    .unwrap()
                    .values()
                    .map(|file| file.as_str().unwrap().to_owned())
                    .chain([MOUNT, CHUNK, UNLISTED].map(str::to_owned));
                for script in scripts {
                    fs::write(runtime.path().join(script), RUNTIME_SOURCE).unwrap();
                }
                fs::write(runtime.path().join(STYLE), STYLE_SOURCE).unwrap();
            }
            let server = TestServer::start_with_access(Access {
                apps: true,
                app_frame_runtime: Some(runtime.path().to_owned()),
                ..Access::default()
            });
            let token = server.device_token();
            Self {
                server,
                token,
                _runtime: runtime,
            }
        }

        fn apps(&self) -> Arc<Apps> {
            shared(&self.server.state_dir).unwrap()
        }

        fn publish(&self, bundle: &Bundle) -> String {
            let apps = self.apps();
            let active = apps.active(APP).unwrap().map(|app| app.revision.digest);
            apps.publish(bundle, active.as_deref(), &[]).unwrap().digest
        }

        fn get(&self, path: &str) -> Reply {
            let token = self.token.clone();
            self.server
                .send(Method::GET, path, |request| request.bearer_auth(token))
        }

        fn post(&self, path: &str, body: Value) -> Reply {
            let token = self.token.clone();
            self.server.send(Method::POST, path, |request| {
                request.bearer_auth(token).json(&body)
            })
        }

        /// A frame ticket's reply for the app at `revision`.
        fn ticket(&self, revision: &str) -> Reply {
            self.post(
                &format!("/api/apps/{APP}/versions/{revision}/frame-ticket"),
                json!({}),
            )
        }

        /// The path of a fresh frame of the app at `revision`.
        fn frame_path(&self, revision: &str) -> String {
            let reply = self.ticket(revision);
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
            let body: Value = serde_json::from_str(&reply.body).unwrap();
            body["url"].as_str().unwrap().to_owned()
        }

        /// What a frame's document loads its files from, as a path on this server.
        fn files_path(&self, revision: &str) -> String {
            let frame = self
                .server
                .send(Method::GET, &self.frame_path(revision), |r| r);
            assert_eq!(frame.status, StatusCode::OK, "{}", frame.body);
            let map: Value = serde_json::from_str(import_map(&frame.body)).unwrap();
            let entry = map["imports"][ENTRY_SPECIFIER].as_str().unwrap();
            let files = entry
                .strip_suffix(&format!("{APP_SEGMENT}{UI_ENTRY_MODULE}"))
                .unwrap();
            Url::parse(files).unwrap().path().to_owned()
        }

        fn call(&self, revision: &str, tool: &str, input: Value) -> Reply {
            self.call_of(APP, revision, tool, input)
        }

        fn call_of(&self, app: &str, revision: &str, tool: &str, input: Value) -> Reply {
            self.post(
                &format!("/api/apps/{app}/call"),
                json!({ "revision": revision, "tool": tool, "input": input }),
            )
        }

        fn answer(
            &self,
            app: &str,
            revision: &str,
            tool: &str,
            input: Value,
            confirm: &str,
            approval: &Value,
        ) -> Reply {
            self.post(
                &format!("/api/apps/{app}/call"),
                json!({
                    "revision": revision,
                    "tool": tool,
                    "input": input,
                    "confirm": confirm,
                    "approval": approval,
                }),
            )
        }

        /// The call, as the user confirms what it asks with `confirm`.
        fn confirmed(&self, revision: &str, tool: &str, input: Value, confirm: &str) -> Reply {
            let asked = json_body(&self.call(revision, tool, input.clone()));
            assert_eq!(asked["reason"], CONFIRM_REASON, "{asked}");
            self.answer(APP, revision, tool, input, confirm, &asked["approval"])
        }
    }

    fn standup() -> Bundle {
        Bundle::read(&Path::new(env!("CARGO_MANIFEST_DIR")).join(STANDUP)).unwrap()
    }

    fn triage() -> Bundle {
        Bundle::read(&Path::new(env!("CARGO_MANIFEST_DIR")).join(TRIAGE_EXAMPLE)).unwrap()
    }

    fn tracker_binding(connection: &str) -> AppBinding {
        AppBinding {
            role: TRACKER.to_owned(),
            service: JIRA.to_owned(),
            connection: connection.to_owned(),
            label: CONNECTION_LABEL.to_owned(),
            identity: CONNECTION_IDENTITY.to_owned(),
            methods: vec![POST.to_owned()],
            revision: String::new(),
            granted_at: 0,
        }
    }

    /// The standup app with `edit` applied to its files.
    fn edited(edit: impl FnOnce(&mut Vec<(String, Vec<u8>)>)) -> Bundle {
        let mut files = standup().files().to_vec();
        edit(&mut files);
        Bundle::new(files).unwrap()
    }

    fn with_add_note_described(description: &str) -> Bundle {
        edited(|files| {
            let (_, source) = files
                .iter_mut()
                .find(|(path, _)| path == APP_SOURCE)
                .unwrap();
            let text = String::from_utf8(source.clone()).unwrap();
            *source = text
                .replacen(
                    "Adds a note to today's standup. Refuses a note already taken today.",
                    description,
                    1,
                )
                .into_bytes();
        })
    }

    fn import_map(document: &str) -> &str {
        let (_, after) = document.split_once(IMPORT_MAP_START).unwrap();
        let (_, map) = after.split_once('>').unwrap();
        map.split_once(SCRIPT_END).unwrap().0
    }

    fn json_body(reply: &Reply) -> Value {
        serde_json::from_str(&reply.body).unwrap()
    }

    fn assert_confined(reply: &Reply) {
        let policies: Vec<&str> = reply
            .headers
            .get_all(CONTENT_SECURITY_POLICY)
            .iter()
            .map(|value| value.to_str().unwrap())
            .collect();
        assert!(!policies.is_empty(), "no policy");
        assert_eq!(reply.headers[REFERRER_POLICY], NO_REFERRER);
        assert_eq!(reply.headers[CACHE_CONTROL], NO_STORE);
        assert_eq!(reply.headers[X_CONTENT_TYPE_OPTIONS], NO_SNIFF);
    }

    #[test]
    fn the_list_names_each_app_its_revision_its_ui_and_its_tools() {
        let rig = Rig::start();
        let revision = rig.publish(&standup());

        let reply = rig.get(APPS_PATH);

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let listed = json_body(&reply);
        let app = &listed["apps"][0];
        assert_eq!(app["name"], APP);
        assert_eq!(app["revision"], revision);
        assert_eq!(app["ui"], true);
        assert_eq!(app["shadowed"], false);
        let add_note = app["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == ADD_NOTE)
            .unwrap();
        assert_eq!(add_note["read_only"], false);
        assert_eq!(add_note["destructive"], false);
    }

    #[test]
    fn apps_off_answer_why() {
        let server = TestServer::start();
        let token = server.device_token();

        let reply = server.send(Method::GET, APPS_PATH, |request| request.bearer_auth(token));

        assert_eq!(reply.status, StatusCode::NOT_FOUND);
        assert_eq!(reply.body, APPS_OFF);
    }

    #[test]
    fn the_frame_maps_the_runtime_and_the_app_under_one_capability() {
        let rig = Rig::start();
        let revision = rig.publish(&standup());

        let frame = rig
            .server
            .send(Method::GET, &rig.frame_path(&revision), |request| request);

        assert_eq!(frame.status, StatusCode::OK, "{}", frame.body);
        assert_confined(&frame);
        let policies: Vec<&str> = frame
            .headers
            .get_all(CONTENT_SECURITY_POLICY)
            .iter()
            .map(|value| value.to_str().unwrap())
            .collect();
        let [confining, hashed] = policies.as_slice() else {
            panic!("{policies:?}");
        };
        assert!(confining.starts_with(FRAME_SANDBOX), "{confining}");
        assert!(confining.contains(NONCE_SOURCE), "{confining}");
        assert!(confining.contains("connect-src 'none'"), "{confining}");
        assert!(confining.contains(NO_FORM_ACTION), "{confining}");
        assert!(confining.contains("frame-ancestors 'self'"), "{confining}");
        let map = import_map(&frame.body);
        let hash = STANDARD.encode(Sha256::digest(map.as_bytes()));
        assert!(
            hashed.contains(&format!("{HASH_SOURCE}{hash}'")),
            "{hashed}"
        );
        let imports = &serde_json::from_str::<Value>(map).unwrap()["imports"];
        let files = imports[ENTRY_SPECIFIER]
            .as_str()
            .unwrap()
            .strip_suffix(&format!("{APP_SEGMENT}{UI_ENTRY_MODULE}"))
            .unwrap();
        assert!(files.starts_with(&rig.server.origin().trim_end_matches('/').to_owned()));
        assert!(confining.contains(&format!("script-src {NONCE_SOURCE}")));
        assert!(
            confining.contains(&format!("style-src {files}")),
            "{confining}"
        );
        for specifier in RUNTIME_IMPORTS {
            let mapped = manifest()["imports"][specifier]
                .as_str()
                .unwrap()
                .to_owned();
            assert_eq!(
                imports[specifier],
                format!("{files}{RUNTIME_SEGMENT}{mapped}")
            );
        }
        assert!(
            frame
                .body
                .contains(&format!(r#"src="{files}{RUNTIME_SEGMENT}{MOUNT}""#))
        );
        assert!(
            frame
                .body
                .contains(&format!(r#"href="{files}{RUNTIME_SEGMENT}{STYLE}""#))
        );
    }

    #[test]
    fn a_frame_ticket_opens_its_frame_once() {
        let rig = Rig::start();
        let revision = rig.publish(&standup());
        let path = rig.frame_path(&revision);
        let opened = rig.server.send(Method::GET, &path, |request| request);
        assert_eq!(opened.status, StatusCode::OK);

        let again = rig.server.send(Method::GET, &path, |request| request);

        assert_eq!(again.status, StatusCode::NOT_FOUND);
        assert_eq!(again.body, SPENT_TICKET);
        assert_confined(&again);
        assert_eq!(again.headers[CONTENT_SECURITY_POLICY], INTERFACE_SANDBOX);
    }

    #[test_case(Duration::ZERO, false ; "expired")]
    #[test_case(TICKET_LIFETIME, true ; "signed_out")]
    fn a_ticket_past_its_life_opens_nothing(lifetime: Duration, signed_out: bool) {
        let (_state, frames) = idle_frames();
        let token = CancellationToken::new();
        if signed_out {
            token.cancel();
        }
        let grant = Grant {
            expires: Instant::now() + lifetime,
            signed_out: token,
            ..grant(Principal::Cli)
        };
        AppFrames::mint(&frames.tickets, TICKET.to_owned(), grant).unwrap();

        assert!(frames.redeem(TICKET).is_none());
    }

    fn idle_frames() -> (TempDir, AppFrames) {
        let state = TempDir::new().unwrap();
        let frames = AppFrames::with_runtime(
            StateDir::from_path(state.path().to_owned()),
            state.path().to_owned(),
            None,
        );
        (state, frames)
    }

    fn grant(holder: Principal) -> Grant {
        let now = Instant::now();
        Grant {
            app: APP.to_owned(),
            revision: STALE_REVISION.to_owned(),
            origin: String::new(),
            holder,
            frame: TICKET.to_owned(),
            minted: now,
            expires: now + CAP_IDLE,
            ends: now + CAP_LIFETIME,
            signed_out: CancellationToken::new(),
        }
    }

    #[test]
    fn a_holder_past_its_limit_gives_up_its_oldest_frame() {
        let (_state, frames) = idle_frames();
        let first = Instant::now();
        let mint = |token: String, holder: Principal, minted: u64| {
            let grant = Grant {
                minted: first + Duration::from_millis(minted),
                ..grant(holder)
            };
            AppFrames::mint(&frames.caps, token, grant).unwrap();
        };
        let other = Principal::Hub(HubCaller {
            hub: OTHER_HOLDER.to_owned(),
            on_behalf_of: None,
        });
        mint(OTHER_HOLDERS_CAP.to_owned(), other, 0);
        for held in 0..=MAX_GRANTS_PER_HOLDER {
            mint(
                held.to_string(),
                Principal::Cli,
                u64::try_from(held).unwrap() + 1,
            );
        }

        assert!(frames.cap("0").is_none());
        assert!(frames.cap("1").is_some());
        assert!(frames.cap(&MAX_GRANTS_PER_HOLDER.to_string()).is_some());
        assert!(frames.cap(OTHER_HOLDERS_CAP).is_some());
    }

    #[test_case(CAP_LIFETIME, CAP_IDLE ; "moves_on_with_each_use")]
    #[test_case(CAP_IDLE / 2, CAP_IDLE / 2 ; "never_past_its_end")]
    fn a_capability_in_use_lives_on(ends_in: Duration, lives_for: Duration) {
        let (_state, frames) = idle_frames();
        let minted = Instant::now();
        let grant = Grant {
            expires: minted + Duration::from_secs(1),
            ends: minted + ends_in,
            ..grant(Principal::Cli)
        };
        AppFrames::mint(&frames.caps, TICKET.to_owned(), grant).unwrap();

        let used = frames.cap(TICKET).unwrap();

        assert!(
            used.expires >= minted + lives_for,
            "{:?}",
            used.expires - minted
        );
        assert!(used.expires <= used.ends);
    }

    #[test]
    fn a_capability_serves_its_revisions_modules_and_the_listed_runtime() {
        let rig = Rig::start();
        let revision = rig.publish(&standup());
        let files = rig.files_path(&revision);

        for (path, content_type) in [
            (format!("{APP_SEGMENT}{UI_ENTRY_MODULE}"), JAVASCRIPT),
            (format!("{APP_SEGMENT}{NOTE_LIST_MODULE}"), JAVASCRIPT),
            (format!("{RUNTIME_SEGMENT}{MOUNT}"), JAVASCRIPT),
            (format!("{RUNTIME_SEGMENT}{CHUNK}"), JAVASCRIPT),
            (format!("{RUNTIME_SEGMENT}{STYLE}"), CSS),
        ] {
            let reply = rig
                .server
                .send(Method::GET, &format!("{files}{path}"), |r| r);
            assert_eq!(reply.status, StatusCode::OK, "{path}");
            assert_eq!(reply.headers[CONTENT_TYPE], content_type, "{path}");
            assert_eq!(reply.headers[ACCESS_CONTROL_ALLOW_ORIGIN], ANY_ORIGIN);
            assert_confined(&reply);
        }
    }

    #[test_case(&format!("{RUNTIME_SEGMENT}{MANIFEST_FILE}") ; "the_manifest")]
    #[test_case(&format!("{RUNTIME_SEGMENT}{UNLISTED}") ; "a_file_the_manifest_does_not_list")]
    #[test_case(&format!("{RUNTIME_SEGMENT}..%2F{UNLISTED}") ; "a_runtime_path_that_climbs")]
    #[test_case(&format!("{APP_SEGMENT}..%2F{APP_SOURCE}") ; "an_app_path_that_climbs")]
    #[test_case("app/ui/index.tsx" ; "the_source")]
    #[test_case("index.js" ; "a_path_outside_both")]
    fn a_capability_serves_nothing_else(path: &str) {
        let rig = Rig::start();
        let revision = rig.publish(&standup());
        let files = rig.files_path(&revision);

        let reply = rig
            .server
            .send(Method::GET, &format!("{files}{path}"), |r| r);

        assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.body);
        assert!(!reply.headers.contains_key(ACCESS_CONTROL_ALLOW_ORIGIN));
        assert_confined(&reply);
    }

    #[test]
    fn a_capability_serves_only_its_own_revision() {
        let rig = Rig::start();
        let first = rig.publish(&standup());
        let first_files = rig.files_path(&first);
        let second = rig.publish(&edited(|files| {
            files.push((EXTRA_UI.to_owned(), EXTRA_SOURCE.as_bytes().to_vec()));
        }));
        let second_files = rig.files_path(&second);
        let extra = format!("{APP_SEGMENT}{EXTRA_MODULE}");

        let old = rig
            .server
            .send(Method::GET, &format!("{first_files}{extra}"), |r| r);
        let new = rig
            .server
            .send(Method::GET, &format!("{second_files}{extra}"), |r| r);

        assert_eq!(old.status, StatusCode::NOT_FOUND);
        assert_eq!(new.status, StatusCode::OK);
    }

    #[test]
    fn an_unknown_capability_serves_nothing() {
        let rig = Rig::start();
        let revision = rig.publish(&standup());
        let files = rig.files_path(&revision);
        let forged = files.replacen(FILES_PREFIX, &format!("{FILES_PREFIX}x"), 1);

        let reply = rig.server.send(
            Method::GET,
            &format!("{forged}{APP_SEGMENT}{UI_ENTRY_MODULE}"),
            |r| r,
        );

        assert_eq!(reply.status, StatusCode::NOT_FOUND);
    }

    #[test_case(true, StatusCode::NOT_FOUND ; "by_the_browser_that_opened_it")]
    #[test_case(false, StatusCode::OK ; "not_by_another_browser")]
    fn a_released_frame_serves_nothing_more(own: bool, status: StatusCode) {
        let rig = Rig::start();
        let revision = rig.publish(&standup());
        let ticket = json_body(&rig.ticket(&revision));
        let frame = rig
            .server
            .send(Method::GET, ticket["url"].as_str().unwrap(), |r| r);
        let map: Value = serde_json::from_str(import_map(&frame.body)).unwrap();
        let entry = Url::parse(map["imports"][ENTRY_SPECIFIER].as_str().unwrap()).unwrap();
        let releaser = match own {
            true => rig.token.clone(),
            false => rig.server.device_token(),
        };

        let released = rig.server.send(
            Method::DELETE,
            &format!(
                "/api/apps/{APP}/frames/{}",
                ticket["frame"].as_str().unwrap()
            ),
            |request| request.bearer_auth(releaser),
        );

        assert_eq!(released.status, StatusCode::NO_CONTENT);
        let served = rig.server.send(Method::GET, entry.path(), |r| r);
        assert_eq!(served.status, status);
    }

    #[test_case(Method::POST, "/apps/frame/x" ; "a_method_the_frame_refuses")]
    #[test_case(Method::DELETE, "/apps/files/x/app/index.js" ; "a_method_the_files_refuse")]
    #[test_case(Method::GET, "/apps/files/x/app/%FF.js" ; "a_path_that_does_not_decode")]
    fn a_refusal_at_the_frame_routes_is_confined(method: Method, path: &str) {
        let rig = Rig::start();

        let reply = rig.server.send(method, path, |r| r);

        assert!(reply.status.is_client_error(), "{}", reply.status);
        assert_confined(&reply);
        assert_eq!(reply.headers[CONTENT_SECURITY_POLICY], INTERFACE_SANDBOX);
    }

    #[test]
    fn a_call_from_the_command_line_is_recorded_as_its_own() {
        let rig = Rig::start();
        let revision = rig.publish(&standup());
        let secret = rig.server.server.secret().expose().to_owned();

        let reply = rig
            .server
            .send(Method::POST, &format!("/api/apps/{APP}/call"), |request| {
                request
                    .bearer_auth(secret)
                    .json(&json!({ "revision": revision, "tool": NOTES }))
            });

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let runs = rig.apps().runs(APP, None, 1).unwrap();
        assert_eq!(runs[0].principal, RunPrincipal::CommandLine);
        assert_eq!(runs[0].principal_id, None);
    }

    #[test]
    fn a_frame_of_an_app_without_a_ui_is_refused() {
        let rig = Rig::start();
        let revision = rig.publish(&edited(|files| {
            files.retain(|(path, _)| !path.starts_with(&format!("{UI_DIR}/")));
        }));

        let reply = rig.ticket(&revision);

        assert_eq!(reply.status, StatusCode::NOT_FOUND);
        assert_eq!(reply.body, NO_UI);
        assert_eq!(json_body(&rig.get(APPS_PATH))["apps"][0]["ui"], false);
    }

    #[test]
    fn a_frame_without_a_runtime_answers_why() {
        let rig = Rig::with_runtime(false);
        let revision = rig.publish(&standup());

        let reply = rig.ticket(&revision);

        assert_eq!(reply.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(reply.body, NO_RUNTIME);
    }

    #[test]
    fn a_frame_of_a_revision_no_longer_active_names_the_active_one() {
        let rig = Rig::start();
        let first = rig.publish(&standup());
        let second = rig.publish(&with_add_note_described(DESCRIPTION));

        let reply = rig.ticket(&first);

        assert_eq!(reply.status, StatusCode::CONFLICT);
        assert_eq!(
            json_body(&reply),
            json!({ "reason": REVISION_CHANGED_REASON, "revision": second })
        );
    }

    #[test]
    fn a_call_on_a_revision_no_longer_active_names_the_active_one() {
        let rig = Rig::start();
        let first = rig.publish(&standup());
        let second = rig.publish(&with_add_note_described(DESCRIPTION));

        let reply = rig.call(&first, NOTES, json!({}));

        assert_eq!(reply.status, StatusCode::CONFLICT);
        assert_eq!(
            json_body(&reply),
            json!({ "reason": REVISION_CHANGED_REASON, "revision": second })
        );
    }

    #[test]
    fn a_read_only_tool_runs_without_asking() {
        let rig = Rig::start();
        let revision = rig.publish(&standup());

        let reply = rig.call(&revision, NOTES, json!({}));

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert_eq!(json_body(&reply), json!({ "ok": true, "value": [] }));
    }

    #[test]
    fn a_tool_that_writes_asks_until_confirmed() {
        let rig = Rig::start();
        let revision = rig.publish(&standup());
        let input = json!({ "text": NOTE });

        let asked = rig.call(&revision, ADD_NOTE, input.clone());

        assert_eq!(asked.status, StatusCode::CONFLICT);
        let asked = json_body(&asked);
        assert_eq!(asked["reason"], CONFIRM_REASON);
        assert_eq!(asked["tool"], ADD_NOTE);
        assert_eq!(asked["destructive"], false);
        assert_eq!(asked["input"], input);
        assert_eq!(asked["connections"], json!([]));
        let notes = rig.call(&revision, NOTES, json!({}));
        assert_eq!(json_body(&notes)["value"], json!([]));

        let confirmed = rig.confirmed(&revision, ADD_NOTE, input.clone(), ONCE);

        assert_eq!(
            json_body(&confirmed),
            json!({ "ok": true, "value": { "count": 1 } })
        );
        let asked_again = rig.call(&revision, ADD_NOTE, json!({ "text": DESCRIPTION }));
        assert_eq!(asked_again.status, StatusCode::CONFLICT);
    }

    #[test_case(None ; "without_an_approval")]
    #[test_case(Some(json!({ "text": DESCRIPTION })) ; "approved_for_other_input")]
    fn a_confirmation_holds_only_for_what_it_was_shown(shown: Option<Value>) {
        let rig = Rig::start();
        let revision = rig.publish(&standup());
        let input = json!({ "text": NOTE });
        let approval = shown.map_or(Value::Null, |shown| {
            json_body(&rig.call(&revision, ADD_NOTE, shown))["approval"].clone()
        });

        let answered = rig.answer(APP, &revision, ADD_NOTE, input.clone(), ONCE, &approval);

        assert_eq!(answered.status, StatusCode::CONFLICT);
        let asked = json_body(&answered);
        assert_eq!(asked["reason"], CONFIRM_REASON);
        assert_eq!(asked["input"], input);
        assert_ne!(asked["approval"], approval);
        assert_eq!(
            json_body(&rig.call(&revision, NOTES, json!({})))["value"],
            json!([])
        );
    }

    #[test]
    fn a_role_bound_elsewhere_while_the_user_is_asked_asks_again() {
        let rig = Rig::start();
        let apps = rig.apps();
        let revision = apps
            .publish(&triage(), None, &[tracker_binding(CONNECTION_ID)])
            .unwrap()
            .digest;
        let asked = json_body(&rig.call_of(TRIAGE, &revision, NUDGE, json!({})));
        assert_eq!(asked["connections"][0]["connection"], CONNECTION_ID);
        assert_eq!(asked["connections"][0]["label"], CONNECTION_LABEL);

        apps.bind(
            TRIAGE,
            &AppBinding {
                revision: revision.clone(),
                ..tracker_binding(OTHER_CONNECTION_ID)
            },
        )
        .unwrap();
        let answered = rig.answer(
            TRIAGE,
            &revision,
            NUDGE,
            json!({}),
            ONCE,
            &asked["approval"],
        );

        assert_eq!(answered.status, StatusCode::CONFLICT);
        let asked_again = json_body(&answered);
        assert_eq!(asked_again["reason"], CONFIRM_REASON);
        assert_eq!(
            asked_again["connections"][0]["connection"],
            OTHER_CONNECTION_ID
        );
        assert_ne!(asked_again["approval"], asked["approval"]);
    }

    #[test]
    fn a_permission_rule_refuses_a_call_but_never_answers_for_the_user() {
        if env::var_os(OWN_CONFIG_ENV).is_none() {
            return in_own_config(
                "apps::tests::a_permission_rule_refuses_a_call_but_never_answers_for_the_user",
                &[],
            );
        }
        let rig = Rig::start();
        let revision = rig.publish(&standup());
        let rules = global_config_dir().unwrap().join(PERMISSIONS_FILE);
        let input = json!({ "text": NOTE });

        fs::write(
            &rules,
            format!("{RULES_VERSION}[code]\ndeny = [\"{APP}\"]\n"),
        )
        .unwrap();
        let denied = json_body(&rig.call(&revision, ADD_NOTE, input.clone()));
        fs::write(
            &rules,
            format!("{RULES_VERSION}[code]\nallow = [\"{APP}\"]\n"),
        )
        .unwrap();
        let allowed = rig.call(&revision, ADD_NOTE, input);

        assert_eq!(denied["ok"], false, "{denied}");
        assert_eq!(denied["error"]["kind"], DENIED_KIND);
        assert_eq!(allowed.status, StatusCode::CONFLICT);
        println!("{OWN_CONFIG_DONE}");
    }

    #[test]
    fn a_remembered_approval_holds_until_the_tool_changes() {
        let rig = Rig::start();
        let first = rig.publish(&standup());
        rig.confirmed(&first, ADD_NOTE, json!({ "text": NOTE }), REMEMBER);

        let remembered = rig.call(&first, ADD_NOTE, json!({ "text": DESCRIPTION }));
        let second = rig.publish(&with_add_note_described(WIDER_DESCRIPTION));
        let changed = rig.call(&second, ADD_NOTE, json!({ "text": WIDER_DESCRIPTION }));

        assert_eq!(
            json_body(&remembered),
            json!({ "ok": true, "value": { "count": 2 } })
        );
        assert_eq!(changed.status, StatusCode::CONFLICT);
        assert_eq!(json_body(&changed)["reason"], CONFIRM_REASON);
    }

    #[test_case(json!({ "text": "" }), INPUT_KIND_TOLD ; "input_the_schema_refuses")]
    #[test_case(json!({ "text": NOTE }), SCRIPT_KIND ; "a_tool_that_throws")]
    fn a_refused_call_answers_ok_false_with_its_kind(input: Value, kind: &str) {
        let rig = Rig::start();
        let revision = rig.publish(&standup());
        rig.confirmed(&revision, ADD_NOTE, json!({ "text": NOTE }), ONCE);

        let reply = rig.confirmed(&revision, ADD_NOTE, input, ONCE);

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let body = json_body(&reply);
        assert_eq!(body["ok"], false);
        assert_eq!(body["error"]["kind"], kind);
        assert!(body["error"]["message"].is_string());
    }

    #[test]
    fn a_call_of_an_unknown_app_is_not_found() {
        let rig = Rig::start();

        let reply = rig.post(
            &format!("/api/apps/{UNKNOWN_APP}/call"),
            json!({ "revision": STALE_REVISION, "tool": NOTES }),
        );

        assert_eq!(reply.status, StatusCode::NOT_FOUND);
        assert_eq!(reply.body, NO_APP);
    }
}
