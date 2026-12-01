//! The workbench's Typst preview: a worktree's `.typ` file compiled to a PDF by the Typst engine's
//! bounded child process, off the async runtime and with no claim on the worktree. The PDF goes
//! only to the viewer, never into the worktree. A newer preview of a file stops the one still
//! compiling it, and so does a client that leaves before its reply.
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

use std::collections::HashMap;
use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use caudra_agent::code::typst::engine::{self, TypstError};
use caudra_agent::code::typst::output::traced_value;
use caudra_typst::packages::UNIVERSE_NAMESPACE;
use caudra_typst::templates::{Catalog, Summary, TemplateError};
use caudra_typst::{
    CompileError, Compiled, Diagnostic, Hint, MAX_OUTPUT_BYTES, OutputOptions, Severity, main_path,
};
use futures_util::{StreamExt, stream};
use http::header::CONTENT_TYPE;
use http::{HeaderName, HeaderValue, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::files::{EMPTY_PATH, FileQuery};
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
const SEVERITY_FIELD: &str = "severity";
const END_LINE_FIELD: &str = "end_line";
const END_COLUMN_FIELD: &str = "end_column";

/// The newest preview of each file, by the main file's path.
static RUNNING: LazyLock<Mutex<HashMap<PathBuf, u64>>> = LazyLock::new(Mutex::default);
static NEXT_RUN: AtomicU64 = AtomicU64::new(0);
static REPLIES: AtomicUsize = AtomicUsize::new(0);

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
pub(super) struct NewDocument {
    /// The new document's main file, relative to the worktree.
    path: String,
    template: String,
}

/// What starting a document created, relative to the worktree.
#[derive(Serialize)]
struct Created {
    files: Vec<String>,
    main: String,
}

/// A preview of the file at `source`, numbered in the order the requests came in.
#[derive(Clone)]
struct Run {
    source: PathBuf,
    id: u64,
}

impl Run {
    /// Whether a newer preview of the file replaced this one, or its request ended.
    fn stopped(&self) -> bool {
        running().get(&self.source) != Some(&self.id)
    }
}

/// A [`Run`] registered while its request lasts: the newest of its file unless a newer one came
/// first. Dropping it, as a client that leaves does, stops the compilation.
struct Registration(Run);

impl Registration {
    fn new(run: Run) -> Self {
        let mut running = running();
        let newest = running.entry(run.source.clone()).or_insert(run.id);
        *newest = (*newest).max(run.id);
        Self(run)
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        let mut running = running();
        if running.get(&self.0.source) == Some(&self.0.id) {
            running.remove(&self.0.source);
        }
    }
}

fn running() -> MutexGuard<'static, HashMap<PathBuf, u64>> {
    RUNNING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One of the [`MAX_REPLIES`] places, held from the request until its reply is sent, or until
/// its compilation ends when the client left first.
struct ReplyPlace;

impl ReplyPlace {
    fn take() -> Option<Self> {
        REPLIES
            .try_update(Ordering::AcqRel, Ordering::Acquire, |taken| {
                (taken < MAX_REPLIES).then_some(taken + 1)
            })
            .ok()
            .map(|_| Self)
    }
}

impl Drop for ReplyPlace {
    fn drop(&mut self) {
        REPLIES.fetch_sub(1, Ordering::AcqRel);
    }
}

/// The `.typ` file at `path` compiled to a PDF, with the worktree as the project root.
pub(super) async fn preview(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Query(query): Query<FileQuery>,
) -> Result<Response, ApiError> {
    let run_id = NEXT_RUN.fetch_add(1, Ordering::Relaxed);
    let place = ReplyPlace::take()
        .ok_or_else(|| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, TypstError::Busy))?;
    let (root, source) = run(state, id, Access::Read, move |root, _| {
        if query.path.is_empty() {
            return Err(ApiError::bad(EMPTY_PATH));
        }
        let source = root.resolve(&query.path)?;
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
    let registration = Registration::new(Run { source, id: run_id });
    let ticket = registration.0.clone();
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

/// Starts the document at `path` from a template, creating every file of the template and none
/// over a file already there.
pub(super) async fn new_document(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Json(request): Json<NewDocument>,
) -> Result<Response, ApiError> {
    run(state, id, Access::Write, move |root, _| {
        let plan = Catalog::discover(root.path())
            .plan(&request.template, root.path(), &request.path)
            .map_err(template_refused)?;
        let main = plan.main().to_owned();
        let files = plan.create().map_err(template_refused)?;
        Ok((StatusCode::CREATED, Json(Created { files, main })).into_response())
    })
    .await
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
fn reply(compiled: Compiled, place: ReplyPlace) -> Result<Response, ApiError> {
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
    use super::*;

    const SOURCE: &str = "/project/superseded.typ";

    fn registered(id: u64) -> Registration {
        Registration::new(Run {
            source: PathBuf::from(SOURCE),
            id,
        })
    }

    #[test]
    fn a_newer_preview_of_a_file_replaces_the_one_running() {
        let older = registered(1);
        let newer = registered(2);

        assert!(older.0.stopped());
        assert!(!newer.0.stopped());
        drop(older);
        assert!(!newer.0.stopped());
        drop(newer);
        assert!(!running().contains_key(&PathBuf::from(SOURCE)));
    }

    #[test]
    fn an_older_preview_registered_late_never_replaces_a_newer_one() {
        let newer = registered(2);
        let older = registered(1);

        assert!(older.0.stopped());
        assert!(!newer.0.stopped());
        drop(older);
        assert!(!newer.0.stopped());
    }

    #[test]
    fn a_preview_stops_once_its_request_is_dropped() {
        let registration = registered(1);
        let ticket = registration.0.clone();

        assert!(!ticket.stopped());
        drop(registration);
        assert!(ticket.stopped());
    }

    #[test]
    fn previews_past_the_reply_limit_are_refused_until_a_place_frees() {
        let places: Vec<ReplyPlace> = (0..MAX_REPLIES).map_while(|_| ReplyPlace::take()).collect();

        assert_eq!(places.len(), MAX_REPLIES);
        assert!(ReplyPlace::take().is_none());
        drop(places);
        assert!(ReplyPlace::take().is_some());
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
