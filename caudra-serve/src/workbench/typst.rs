//! The workbench's Typst preview: a worktree's `.typ` file compiled to a PDF by the Typst engine's
//! bounded child process, off the async runtime and with no claim on the worktree. The PDF goes
//! only to the viewer, never into the worktree. A newer preview of a file from the same view stops
//! the one still compiling it, and so does a client that leaves before its reply.
//!
//! A reply's body is a JSON head, as many bytes as [`TYPST_HEAD_HEADER`] says, followed by the
//! PDF's own bytes when the document compiled.
//!
//! The preview never downloads packages: one the document needs that is not in Caudra's cache gets
//! a hint saying that the agent's `typst.compile`, which asks first, fetches it.
//!
//! The worktree's templates list the builtin, user and project ones the agent's `typst.templates`
//! lists, and a new document starts from one as the agent's `typst.new` starts it, never over a
//! file.

use std::collections::{BTreeSet, HashMap};
use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use caudra_agent::code::typst::engine::{self, TypstError};
use caudra_agent::code::typst::output::traced_value;
use caudra_files::fs::confined::Root;
use caudra_typst::packages::UNIVERSE_NAMESPACE;
use caudra_typst::templates::{Catalog, Plan, Source, Summary, TemplateError};
use caudra_typst::{
    CompileError, Compiled, Diagnostic, Hint, MAX_OUTPUT_BYTES, OutputOptions, Severity, main_path,
};
use futures_util::{StreamExt, stream};
use http::header::CONTENT_TYPE;
use http::{HeaderName, HeaderValue, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::files::EMPTY_PATH;
use super::{Access, ApiError, NOT_FOUND, run};
use crate::link::spawn_blocking;
use crate::node::NodeState;

const MEBIBYTE: usize = 1024 * 1024;
/// The most bytes a preview's PDF may hold: room for a long report full of photos, while the
/// replies [`MAX_REPLIES`] admits hold together no more than one agent compilation may write.
const MAX_PDF_BYTES: usize = 64 * MEBIBYTE;
/// The previews that compile or send their PDF at once. One more is refused as busy.
const MAX_REPLIES: usize = MAX_OUTPUT_BYTES / MAX_PDF_BYTES;
/// The reply header giving the length in bytes of the JSON head the body starts with.
pub(crate) const TYPST_HEAD_HEADER: HeaderName = HeaderName::from_static("x-caudra-typst-head");
const OCTET_STREAM: &str = "application/octet-stream";
const TYPST_EXTENSION: &str = "typ";
pub(super) const NOT_TYPST: &str = "Only a .typ file has a Typst preview";
/// The reason a preview answers when a newer preview of the same file replaced it.
const SUPERSEDED_REASON: &str = "superseded";
const SUPERSEDED: &str = "A newer preview of this file replaced this one";
pub(super) const PDF_TOO_LARGE: &str = "The PDF is over the preview's limit of";
const COMPILE_TO_A_FILE: &str = "Ask the agent to compile it to a file";
const NO_REQUEST: &str = "Caudra could not find its package cache";
const NO_HEAD: &str = "Caudra could not encode the preview";
pub(super) const NOT_DOWNLOADED: &str = "The preview never downloads packages. Ask the agent to compile this document. Its typst.compile asks you before it downloads";
const NOT_CACHED: &str = "is not in Caudra's package cache";
/// The reason a new document answers when its template's plan is no longer the one shown.
const PLAN_CHANGED_REASON: &str = "plan_changed";
pub(super) const ALREADY_THERE: &str =
    "A template never replaces a file. Pick another name or folder. Already there:";
pub(super) const PLAN_CHANGED: &str = "The template's files changed since the dialog listed them. Check the new list, then create the document again";
const SEVERITY_FIELD: &str = "severity";
const END_LINE_FIELD: &str = "end_line";
const END_COLUMN_FIELD: &str = "end_column";

static PREVIEWS: LazyLock<Previews> = LazyLock::new(Previews::default);

/// The main file's path and the view that asked: each view of a file gets its own compile.
type Key = (PathBuf, String);

/// What a reply's body starts with: the document's page count, the project files the compilation
/// read, and every error and warning.
#[derive(Serialize)]
struct PreviewHead {
    pages: usize,
    files: Vec<String>,
    diagnostics: Vec<Value>,
}

#[derive(Serialize)]
pub(super) struct TemplatesReply {
    templates: Vec<Summary>,
}

#[derive(Deserialize)]
pub(super) struct PlanQuery {
    /// The new document's main file, relative to the worktree.
    path: String,
    template: String,
}

/// What starting a document writes: where its template comes from, and every file it creates,
/// relative to the worktree once the links on the way are resolved.
#[derive(Serialize, Deserialize, PartialEq)]
pub(super) struct DocumentPlan {
    source: Source,
    files: Vec<String>,
}

#[derive(Deserialize)]
pub(super) struct NewDocument {
    #[serde(flatten)]
    planned: PlanQuery,
    /// The plan the person saw. The document starts only when the template still plans it.
    #[serde(flatten)]
    seen: DocumentPlan,
}

/// What starting a document created, relative to the worktree.
#[derive(Serialize)]
struct Created {
    files: Vec<String>,
    main: String,
}

#[derive(Deserialize)]
pub(super) struct PreviewQuery {
    #[serde(default)]
    path: String,
    /// The view asking. A preview replaces only the one before it from the same view.
    #[serde(default)]
    viewer: String,
}

/// The previews running and the replies they hold.
#[derive(Default)]
struct Previews {
    runs: Mutex<Runs>,
    replies: AtomicUsize,
}

#[derive(Default)]
struct Runs {
    /// The id the next preview gets, in the order the requests came in.
    next: u64,
    /// Every preview whose request still lasts, admitted or still being admitted.
    live: BTreeSet<u64>,
    /// The newest preview of each [`Key`]. It outlives its request while an older preview is
    /// still live, so that one never compiles as the newest once it registers.
    newest: HashMap<Key, Newest>,
}

struct Newest {
    id: u64,
    /// Whether its request still lasts.
    running: bool,
}

impl Previews {
    fn runs(&self) -> MutexGuard<'_, Runs> {
        self.runs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A new preview, numbered after every one before it and live until it is dropped.
    fn admit(&self) -> Pending<'_> {
        let mut runs = self.runs();
        let id = runs.next;
        runs.next += 1;
        runs.live.insert(id);
        Pending { previews: self, id }
    }

    /// One of the [`MAX_REPLIES`] places, or none when every one is taken.
    fn place(&self) -> Option<ReplyPlace<'_>> {
        self.replies
            .try_update(Ordering::AcqRel, Ordering::Acquire, |taken| {
                (taken < MAX_REPLIES).then_some(taken + 1)
            })
            .ok()
            .map(|_| ReplyPlace(self))
    }
}

/// A preview admitted and not yet registered under its [`Key`].
struct Pending<'a> {
    previews: &'a Previews,
    id: u64,
}

impl<'a> Pending<'a> {
    /// Registers the preview as the newest of `key`, unless a newer one came first.
    fn register(self, key: Key) -> Registration<'a> {
        let mut runs = self.previews.runs();
        let newest = runs.newest.entry(key.clone()).or_insert(Newest {
            id: self.id,
            running: false,
        });
        if newest.id <= self.id {
            *newest = Newest {
                id: self.id,
                running: true,
            };
        }
        drop(runs);
        Registration { pending: self, key }
    }
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        let mut runs = self.previews.runs();
        runs.live.remove(&self.id);
        let oldest = runs.live.first().copied();
        runs.newest
            .retain(|_, newest| newest.running || oldest.is_some_and(|oldest| oldest < newest.id));
    }
}

/// A preview registered while its request lasts. Dropping it, as a client that leaves does,
/// stops the compilation.
struct Registration<'a> {
    pending: Pending<'a>,
    key: Key,
}

impl<'a> Registration<'a> {
    fn ticket(&self) -> Run<'a> {
        Run {
            previews: self.pending.previews,
            key: self.key.clone(),
            id: self.pending.id,
        }
    }
}

impl Drop for Registration<'_> {
    fn drop(&mut self) {
        let mut runs = self.pending.previews.runs();
        if let Some(newest) = runs.newest.get_mut(&self.key)
            && newest.id == self.pending.id
        {
            newest.running = false;
        }
    }
}

/// What a compilation checks to learn whether its preview stopped.
#[derive(Clone)]
struct Run<'a> {
    previews: &'a Previews,
    key: Key,
    id: u64,
}

impl Run<'_> {
    /// Whether a newer preview from the same view replaced this one, or its request ended.
    fn stopped(&self) -> bool {
        self.previews
            .runs()
            .newest
            .get(&self.key)
            .is_none_or(|newest| newest.id != self.id || !newest.running)
    }
}

/// One of the [`MAX_REPLIES`] places, held from the request until its reply is sent, or until
/// its compilation ends when the client left first.
struct ReplyPlace<'a>(&'a Previews);

impl Drop for ReplyPlace<'_> {
    fn drop(&mut self) {
        self.0.replies.fetch_sub(1, Ordering::AcqRel);
    }
}

/// The `.typ` file at `path` compiled to a PDF, with the worktree as the project root.
pub(super) async fn preview(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Query(query): Query<PreviewQuery>,
) -> Result<Response, ApiError> {
    let previews: &'static Previews = &PREVIEWS;
    let place = previews
        .place()
        .ok_or_else(|| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, TypstError::Busy))?;
    let pending = previews.admit();
    let PreviewQuery { path, viewer } = query;
    let (root, source) = run(state, id, Access::Read, move |root, _| {
        if path.is_empty() {
            return Err(ApiError::bad(EMPTY_PATH));
        }
        let source = root.resolve(&path)?;
        if !source.is_file() {
            return Err(ApiError::new(StatusCode::NOT_FOUND, NOT_FOUND));
        }
        if !source
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case(TYPST_EXTENSION))
        {
            return Err(ApiError::bad(NOT_TYPST));
        }
        Ok((root.path().to_path_buf(), source))
    })
    .await?;
    let main = main_path(&root, &source);
    let registration = pending.register((source, viewer));
    let ticket = registration.ticket();
    let (compiled, place) = spawn_blocking(move || {
        let output = OutputOptions {
            max_bytes: Some(MAX_PDF_BYTES),
            ..OutputOptions::default()
        };
        let request = engine::request(root, main, output).map_err(|error| {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("{NO_REQUEST}: {error}"),
            )
        })?;
        let compiled = engine::compile(request, &|| ticket.stopped()).map_err(refused)?;
        Ok::<_, ApiError>((compiled, place))
    })
    .await
    .map_err(|error| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error))??;
    reply(compiled, place)
}

fn refused(error: TypstError) -> ApiError {
    match error {
        TypstError::Cancelled => ApiError {
            reason: Some(SUPERSEDED_REASON),
            ..ApiError::new(StatusCode::CONFLICT, SUPERSEDED)
        },
        TypstError::Busy | TypstError::Restart => {
            ApiError::new(StatusCode::SERVICE_UNAVAILABLE, error)
        }
        TypstError::EngineFailed(_) => ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error),
        TypstError::Compile(CompileError::OutputTooLarge { limit }) => ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!(
                "{PDF_TOO_LARGE} {} MiB. {COMPILE_TO_A_FILE}",
                limit / MEBIBYTE
            ),
        ),
        error => ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, error),
    }
}

/// Every template a document in the worktree can start from, sorted by name.
pub(super) async fn templates(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
) -> Result<Json<TemplatesReply>, ApiError> {
    run(state, id, Access::Read, |root, _| {
        Ok(Json(TemplatesReply {
            templates: Catalog::discover(root.path()).summaries(),
        }))
    })
    .await
}

/// What starting the document at `path` from a template would write, refused as starting it is.
pub(super) async fn plan_document(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Query(query): Query<PlanQuery>,
) -> Result<Json<DocumentPlan>, ApiError> {
    run(
        state,
        id,
        Access::Read,
        move |root, _| match document_plan(root, &query) {
            Ok((_, planned)) => Ok(Json(planned)),
            Err(TemplateError::Exists(paths)) => Err(ApiError::new(
                StatusCode::CONFLICT,
                format!("{ALREADY_THERE} {}", paths.join(", ")),
            )),
            Err(error) => Err(template_refused(error)),
        },
    )
    .await
}

/// Starts the document at `path` from a template, creating every file of the template and none
/// over a file already there. Refused when the template's plan is no longer the one the person
/// saw.
pub(super) async fn new_document(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Json(request): Json<NewDocument>,
) -> Result<Response, ApiError> {
    run(state, id, Access::Write, move |root, _| {
        let (plan, planned) = document_plan(root, &request.planned).map_err(template_refused)?;
        if planned != request.seen {
            return Err(ApiError {
                reason: Some(PLAN_CHANGED_REASON),
                ..ApiError::new(StatusCode::PRECONDITION_FAILED, PLAN_CHANGED)
            });
        }
        let main = plan.main().to_owned();
        let files = plan.create().map_err(template_refused)?;
        Ok((StatusCode::CREATED, Json(Created { files, main })).into_response())
    })
    .await
}

/// The plan for starting a document as `query` asks, and what it writes.
fn document_plan(root: &Root, query: &PlanQuery) -> Result<(Plan, DocumentPlan), TemplateError> {
    let catalog = Catalog::discover(root.path());
    let plan = catalog.plan(&query.template, root.path(), &query.path)?;
    let source = catalog
        .summaries()
        .into_iter()
        .find(|summary| summary.name == query.template)
        .map_or(Source::Builtin, |summary| summary.source);
    let files = plan
        .paths()
        .iter()
        .map(|path| {
            path.strip_prefix(root.path())
                .unwrap_or(path)
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect();
    Ok((plan, DocumentPlan { source, files }))
}

fn template_refused(error: TemplateError) -> ApiError {
    let status = match error {
        TemplateError::Unknown { .. } => StatusCode::NOT_FOUND,
        TemplateError::NotTypst(_) => StatusCode::BAD_REQUEST,
        TemplateError::Outside(_) => StatusCode::FORBIDDEN,
        TemplateError::Exists(_) => StatusCode::CONFLICT,
        TemplateError::Malformed { .. } => StatusCode::UNPROCESSABLE_ENTITY,
        TemplateError::Write { .. } => StatusCode::INTERNAL_SERVER_ERROR,
    };
    ApiError::new(status, error)
}

/// The reply for `compiled`, which holds `place` until its body is sent or dropped.
fn reply(compiled: Compiled, place: ReplyPlace<'static>) -> Result<Response, ApiError> {
    let (head, pdf) = preview_parts(compiled);
    let head = serde_json::to_vec(&head).map_err(|error| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("{NO_HEAD}: {error}"),
        )
    })?;
    let head_length = HeaderValue::from(head.len());
    let parts = [Bytes::from(head), Bytes::from(pdf.unwrap_or_default())];
    let body = Body::from_stream(stream::iter(parts).map(move |part| {
        let _sending = &place;
        Ok::<_, Infallible>(part)
    }));
    Ok((
        [
            (CONTENT_TYPE, HeaderValue::from_static(OCTET_STREAM)),
            (TYPST_HEAD_HEADER, head_length),
        ],
        body,
    )
        .into_response())
}

/// The head and the PDF `compiled` answers, each Universe package it missed named in a hint on
/// the errors that name it, or in an error of its own.
fn preview_parts(mut compiled: Compiled) -> (PreviewHead, Option<Vec<u8>>) {
    for package in compiled
        .missing_packages
        .iter()
        .filter(|package| package.0.namespace == UNIVERSE_NAMESPACE)
    {
        let named = package.to_string();
        let hint = Hint {
            message: format!("{NOT_DOWNLOADED} {named} into Caudra's package cache."),
            location: None,
        };
        let mut mentioned = false;
        for diagnostic in compiled
            .diagnostics
            .iter_mut()
            .filter(|diagnostic| diagnostic.message.contains(&named))
        {
            diagnostic.hints.push(hint.clone());
            mentioned = true;
        }
        if !mentioned {
            compiled.diagnostics.push(Diagnostic {
                severity: Severity::Error,
                location: None,
                message: format!("{named} {NOT_CACHED}"),
                hints: vec![hint],
                trace: Vec::new(),
            });
        }
    }
    let pdf = if compiled.succeeded() {
        compiled.output.into_iter().next()
    } else {
        None
    };
    let head = PreviewHead {
        pages: compiled.page_count,
        files: compiled.files,
        diagnostics: compiled
            .diagnostics
            .iter()
            .map(preview_diagnostic)
            .collect(),
    };
    (head, pdf)
}

/// A diagnostic as the agent's snippets receive it, with its trace, its severity and where it
/// ends.
fn preview_diagnostic(diagnostic: &Diagnostic) -> Value {
    let mut value = traced_value(diagnostic);
    let end = diagnostic.location.as_ref().map(|at| at.end);
    value[SEVERITY_FIELD] = json!(diagnostic.severity);
    value[END_LINE_FIELD] = json!(end.map(|at| at.line));
    value[END_COLUMN_FIELD] = json!(end.map(|at| at.column));
    value
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const SOURCE: &str = "/project/superseded.typ";
    const VIEWER: &str = "editor";
    const OTHER_VIEWER: &str = "phone";

    fn key(viewer: &str) -> Key {
        (PathBuf::from(SOURCE), viewer.to_owned())
    }

    #[test_case(true ; "registered_in_order")]
    #[test_case(false ; "the_older_registered_late")]
    fn the_newer_of_two_previews_from_a_view_is_the_one_that_compiles(in_order: bool) {
        let previews = Previews::default();
        let older = previews.admit();
        let newer = previews.admit();

        let (older, newer) = match in_order {
            true => {
                let older = older.register(key(VIEWER));
                (older, newer.register(key(VIEWER)))
            }
            false => {
                let newer = newer.register(key(VIEWER));
                (older.register(key(VIEWER)), newer)
            }
        };

        assert!(older.ticket().stopped());
        assert!(!newer.ticket().stopped());
        drop(older);
        assert!(!newer.ticket().stopped());
        drop(newer);
        assert!(previews.runs().newest.is_empty());
    }

    #[test]
    fn an_older_preview_never_compiles_after_a_newer_one_finished() {
        let previews = Previews::default();
        let older = previews.admit();
        let newer = previews.admit().register(key(VIEWER));
        drop(newer);

        let older = older.register(key(VIEWER));

        assert!(older.ticket().stopped());
        drop(older);
        assert!(previews.runs().newest.is_empty());
    }

    #[test]
    fn two_views_of_a_file_never_stop_each_other() {
        let previews = Previews::default();
        let first = previews.admit().register(key(VIEWER));
        let second = previews.admit().register(key(OTHER_VIEWER));

        assert!(!first.ticket().stopped());
        assert!(!second.ticket().stopped());
    }

    #[test]
    fn a_preview_stops_once_its_request_is_dropped() {
        let previews = Previews::default();
        let registration = previews.admit().register(key(VIEWER));
        let ticket = registration.ticket();

        assert!(!ticket.stopped());
        drop(registration);
        assert!(ticket.stopped());
    }

    #[test]
    fn previews_past_the_reply_limit_are_refused_until_a_place_frees() {
        let previews = Previews::default();
        let places: Vec<ReplyPlace> = (0..MAX_REPLIES).map_while(|_| previews.place()).collect();

        assert_eq!(places.len(), MAX_REPLIES);
        assert!(previews.place().is_none());
        drop(places);
        assert!(previews.place().is_some());
    }

    #[test]
    fn a_pdf_over_the_preview_limit_is_refused_by_name() {
        let refusal = refused(TypstError::Compile(CompileError::OutputTooLarge {
            limit: MAX_PDF_BYTES,
        }));

        assert_eq!(refusal.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(
            refusal.message.starts_with(PDF_TOO_LARGE),
            "{}",
            refusal.message
        );
    }
}
