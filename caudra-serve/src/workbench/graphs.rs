//! Graph documents as the web's graph tab reads them: every view through the graph engine the
//! agent shares, never the file parsed in the browser (`adr/graph-documents.md` §9). A read opens
//! the worktree's `.cgraph` file, or the version a commit holds, which it keeps under the state
//! directory by its SHA-256 so the engine loads it as it loads any file. A review writes the
//! worktree's file through the same engine. Each answers only while `[experimental] graphs` was
//! on when the server started.

use std::cmp::Reverse;
use std::fmt::Display;
use std::fs::{self, File};
use std::io;
use std::path::{Path as FilePath, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use axum::Json;
use axum::extract::{Path, Query, State};
use caudra_agent::code::graph::protocol::{
    Answer, Attach, Decision, Focus, Paths, Queue, Read, Review, Reviewed, Rows, Search, View,
    Window,
};
use caudra_agent::code::graph::{Graph, GraphError, Graphs, Stop};
use caudra_files::fs::confined::{self, Root};
use caudra_files::scm::engine::Engine;
use caudra_files::scm::repo::FileRevision;
use http::StatusCode;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::files::hash;
use super::git::checked_repository;
use super::{Access, ApiError, run};
use crate::node::NodeState;
use crate::projects::Projects;

pub(super) const GRAPHS_OFF: &str = "Graph documents are experimental and off on the running server. Set `graphs = true` under [experimental] in the global caudra.toml, then restart Caudra.";
pub(super) const GRAPHS_OFF_REASON: &str = "graphs_disabled";
pub(super) const NOT_A_GRAPH: &str =
    "Only .cgraph graph documents open here. Pick a file that ends in .cgraph";
pub(super) const NOT_AT_REVISION: &str =
    "The graph file is not in that revision. Pick a revision from its history";
const GRAPH_FAILED: &str =
    "The graph could not be read. Try again, and see the server log if it keeps failing";
const EXTENSION: &str = "cgraph";
/// What an attachment names as the revision of a graph read from the worktree.
pub(super) const WORKING_TREE: &str = "working tree";
/// Where revisions read from git are kept, under the state directory.
const REVISIONS_DIR: &str = "graph-revisions";
/// How many revisions stay kept. The least recently read past this many are removed.
pub(super) const KEPT_REVISIONS: usize = 16;
const DEFAULT_REVISIONS: usize = 50;
/// The most revisions one page of a graph's history lists, each hashed.
const MAX_REVISIONS: usize = 100;
/// Who a review made in the web is recorded by.
const REVIEWER: &str = "user";

/// Which version of a graph a read opens: the worktree's file, or the one `revision` holds.
#[derive(Deserialize)]
pub(super) struct Target {
    path: String,
    #[serde(default)]
    revision: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct Asked<T> {
    #[serde(flatten)]
    target: Target,
    #[serde(flatten)]
    read: T,
}

/// A body that names one engine read once its graph is known.
pub(super) trait EngineRead: DeserializeOwned + Send + 'static {
    fn read(self, target: &Target) -> Read;
}

#[derive(Deserialize)]
pub(super) struct OutlineAsk {
    #[serde(default)]
    view: View,
}

#[derive(Deserialize)]
pub(super) struct RecordsAsk {
    ids: Vec<String>,
    #[serde(default)]
    view: View,
}

#[derive(Deserialize)]
pub(super) struct FactsAsk {
    id: String,
    #[serde(default)]
    view: View,
}

#[derive(Deserialize)]
pub(super) struct EvidenceAsk {
    ids: Vec<String>,
    #[serde(default)]
    predicate: Option<String>,
    #[serde(default)]
    include_retired: bool,
    #[serde(default)]
    view: View,
    #[serde(default)]
    window: Window,
}

#[derive(Deserialize)]
pub(super) struct BatchesAsk {
    #[serde(default)]
    window: Window,
}

#[derive(Deserialize)]
pub(super) struct AttachAsk {
    ids: Vec<String>,
    #[serde(default)]
    view: View,
}

impl EngineRead for OutlineAsk {
    fn read(self, _: &Target) -> Read {
        Read::Outline(self.view)
    }
}

impl EngineRead for Rows {
    fn read(self, _: &Target) -> Read {
        Read::Rows(self)
    }
}

impl EngineRead for Search {
    fn read(self, _: &Target) -> Read {
        Read::Search(self)
    }
}

impl EngineRead for Focus {
    fn read(self, _: &Target) -> Read {
        Read::Focus(self)
    }
}

impl EngineRead for Paths {
    fn read(self, _: &Target) -> Read {
        Read::Routes(self)
    }
}

impl EngineRead for RecordsAsk {
    fn read(self, _: &Target) -> Read {
        Read::Get {
            ids: self.ids,
            view: self.view,
        }
    }
}

impl EngineRead for FactsAsk {
    fn read(self, _: &Target) -> Read {
        Read::Facts {
            id: self.id,
            view: self.view,
        }
    }
}

impl EngineRead for EvidenceAsk {
    fn read(self, _: &Target) -> Read {
        Read::Evidence {
            ids: self.ids,
            predicate: self.predicate,
            include_retired: self.include_retired,
            view: self.view,
            window: self.window,
        }
    }
}

impl EngineRead for Queue {
    fn read(self, _: &Target) -> Read {
        Read::Queue(self)
    }
}

/// Statuses for queued records of the worktree's graph, made against its version `base`.
#[derive(Deserialize)]
pub(super) struct ReviewAsk {
    path: String,
    base: String,
    decisions: Vec<Decision>,
}

impl EngineRead for BatchesAsk {
    fn read(self, _: &Target) -> Read {
        Read::Batches(self.window)
    }
}

impl EngineRead for AttachAsk {
    fn read(self, target: &Target) -> Read {
        Read::Attachment(Attach {
            path: target.path.clone(),
            revision: target
                .revision
                .clone()
                .unwrap_or_else(|| WORKING_TREE.to_owned()),
            ids: self.ids,
            view: self.view,
        })
    }
}

/// Two versions of one graph: each the worktree's file when it names no revision.
#[derive(Deserialize)]
pub(super) struct DiffAsk {
    path: String,
    #[serde(default)]
    old: Option<String>,
    #[serde(default)]
    new: Option<String>,
    #[serde(default)]
    window: Window,
}

#[derive(Deserialize)]
pub(super) struct RevisionsQuery {
    #[serde(default)]
    path: String,
    #[serde(default)]
    offset: usize,
    #[serde(default = "default_revisions")]
    limit: usize,
}

fn default_revisions() -> usize {
    DEFAULT_REVISIONS
}

/// The worktree's version of a graph, if it has one, then the commits `HEAD` reaches that wrote
/// it, newest first.
#[derive(Serialize)]
pub(super) struct RevisionsReply {
    working: Option<Working>,
    revisions: Vec<FileRevision>,
    next: Option<usize>,
}

#[derive(Serialize)]
pub(super) struct Working {
    sha256: String,
}

/// Sets the flag a [`Stop`] reads once the request it belongs to is dropped, as when the page
/// that sent it went away.
struct Gone(Arc<AtomicBool>);

impl Drop for Gone {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

fn stop_when_gone() -> (Gone, Stop) {
    let gone = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&gone);
    (Gone(gone), Arc::new(move || flag.load(Ordering::Relaxed)))
}

/// One engine read of the graph a body names, answered as the engine's answer without its tag.
pub(super) async fn read<T: EngineRead>(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Json(asked): Json<Asked<T>>,
) -> Result<Json<Value>, ApiError> {
    let read = asked.read.read(&asked.target);
    let graph = open(state, id, asked.target, Access::Read).await?;
    let (_gone, stop) = stop_when_gone();
    untagged(graph.read(read, stop).await.map_err(refused)?)
}

/// What changed to the graph from its `old` version to its `new` one.
pub(super) async fn diff(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Json(asked): Json<DiffAsk>,
) -> Result<Json<Value>, ApiError> {
    let side = |revision| Target {
        path: asked.path.clone(),
        revision,
    };
    let old = open(
        Arc::clone(&state),
        id.clone(),
        side(asked.old),
        Access::Read,
    )
    .await?;
    let new = open(state, id, side(asked.new), Access::Read).await?;
    let (_gone, stop) = stop_when_gone();
    untagged(new.diff(&old, asked.window, stop).await.map_err(refused)?)
}

/// A page of the graph's history, and the SHA-256 of the worktree's file, which a viewer compares
/// with the revisions to tell which one it holds.
pub(super) async fn revisions(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Query(query): Query<RevisionsQuery>,
) -> Result<Json<RevisionsReply>, ApiError> {
    enabled(&state.projects)?;
    let path = query.path.clone();
    let (_gone, stop) = stop_when_gone();
    let (working, log) = run(state, id, Access::Read, move |root, _| {
        require_graph(&path)?;
        let working = root.resolve(&path)?;
        let working = fs::metadata(&working)
            .is_ok_and(|metadata| metadata.is_file())
            .then_some(working);
        let limit = query.limit.min(MAX_REVISIONS);
        let repository = checked_repository(root, &*stop)?;
        let log = Engine::current().file_log(&repository, &path, query.offset, limit, &*stop)?;
        Ok((working, log))
    })
    .await?;
    let working = match working {
        Some(path) => Some(Working {
            sha256: Graphs::shared()
                .open(path)
                .await
                .map_err(refused)?
                .sha256()
                .to_owned(),
        }),
        None => None,
    };
    Ok(Json(RevisionsReply {
        working,
        revisions: log.revisions,
        next: log.next,
    }))
}

/// Records each decision as a review of the worktree's graph, which must still be `base`.
pub(super) async fn review(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Json(asked): Json<ReviewAsk>,
) -> Result<Json<Reviewed>, ApiError> {
    let target = Target {
        path: asked.path,
        revision: None,
    };
    let graph = open(state, id, target, Access::Write).await?;
    let (_gone, stop) = stop_when_gone();
    let review = Review {
        base: asked.base,
        decisions: asked.decisions,
        writer: REVIEWER.to_owned(),
    };
    Ok(Json(graph.review(review, stop).await.map_err(refused)?))
}

/// The graph `target` names, opened by the engine registry the agent shares.
async fn open(
    state: Arc<NodeState>,
    id: String,
    target: Target,
    access: Access,
) -> Result<Graph, ApiError> {
    enabled(&state.projects)?;
    let (_gone, stop) = stop_when_gone();
    let path = run(state, id, access, move |root, projects| {
        located(root, projects, &target, &*stop)
    })
    .await?;
    Graphs::shared().open(path).await.map_err(refused)
}

fn enabled(projects: &Projects) -> Result<(), ApiError> {
    match projects.graphs() {
        true => Ok(()),
        false => Err(ApiError {
            reason: Some(GRAPHS_OFF_REASON),
            ..ApiError::new(StatusCode::CONFLICT, GRAPHS_OFF)
        }),
    }
}

fn require_graph(path: &str) -> Result<(), ApiError> {
    match FilePath::new(path).extension() {
        Some(extension) if extension == EXTENSION => Ok(()),
        _ => Err(ApiError::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            NOT_A_GRAPH,
        )),
    }
}

/// The file the engine opens for `target`: the worktree's own, confined to it, or the kept copy
/// of the version a commit holds, which the git engine reads until `stop` answers true. Blocks.
fn located(
    root: &Root,
    projects: &Projects,
    target: &Target,
    stop: &dyn Fn() -> bool,
) -> Result<PathBuf, ApiError> {
    require_graph(&target.path)?;
    let Some(revision) = &target.revision else {
        let path = root.resolve(&target.path)?;
        return match fs::metadata(&path) {
            Ok(metadata) if metadata.is_file() => Ok(path),
            Ok(_) => Err(ApiError::new(StatusCode::BAD_REQUEST, NOT_A_GRAPH)),
            Err(error) => Err(confined::Error::Io(error).into()),
        };
    };
    let repository = checked_repository(root, stop)?;
    let bytes = Engine::current()
        .revision_bytes(&repository, revision, &target.path, stop)?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, NOT_AT_REVISION))?;
    let kept = projects
        .storage()
        .ensure_subdir(REVISIONS_DIR)
        .map_err(|error| failure(&error))?;
    keep(&kept, &bytes).map_err(|error| failure(&error))
}

/// The file in `dir` that holds `bytes`, named by their SHA-256 and written once, marked as just
/// read. Only the [`KEPT_REVISIONS`] most recently read stay.
pub(super) fn keep(dir: &FilePath, bytes: &[u8]) -> io::Result<PathBuf> {
    let path = dir.join(format!("{}.{EXTENSION}", hash(bytes)));
    match File::options().append(true).open(&path) {
        Ok(file) => file.set_modified(SystemTime::now())?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            caudra_storage::atomic_write(&path, bytes).map_err(io::Error::other)?;
        }
        Err(error) => return Err(error),
    }
    let mut others: Vec<(SystemTime, PathBuf)> = fs::read_dir(dir)?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|kept| *kept != path && kept.extension().is_some_and(|ext| ext == EXTENSION))
        .filter_map(|kept| Some((fs::metadata(&kept).ok()?.modified().ok()?, kept)))
        .collect();
    others.sort_by_key(|(modified, _)| Reverse(*modified));
    for (_, stale) in others.into_iter().skip(KEPT_REVISIONS - 1) {
        let _ = fs::remove_file(stale);
    }
    Ok(path)
}

/// The engine's answer as JSON without the tag that names its kind.
fn untagged(answer: Answer) -> Result<Json<Value>, ApiError> {
    match serde_json::to_value(answer) {
        Ok(Value::Object(tagged)) if tagged.len() == 1 => Ok(Json(
            tagged
                .into_iter()
                .next()
                .map(|(_, inner)| inner)
                .unwrap_or_default(),
        )),
        Ok(other) => Err(failure(&format!("an untagged graph answer {other}"))),
        Err(error) => Err(failure(&error)),
    }
}

/// How a refused graph read answers: past a bound, a request to fix, a graph that changed or a
/// busy engine, in the engine's words, but for a read, a write or an engine that failed only that
/// it failed, with the cause in the log.
fn refused(error: GraphError) -> ApiError {
    let status = match &error {
        GraphError::TooLarge { .. }
        | GraphError::AnswerTooLarge { .. }
        | GraphError::TimeLimit(_)
        | GraphError::MemoryLimit(_)
        | GraphError::StackOverflow
        | GraphError::QueryTimeout(_) => StatusCode::PAYLOAD_TOO_LARGE,
        GraphError::TooMany { .. }
        | GraphError::BadTime { .. }
        | GraphError::BadValue { .. }
        | GraphError::UnknownName { .. }
        | GraphError::Ambiguous { .. } => StatusCode::BAD_REQUEST,
        GraphError::UnknownId(_) => StatusCode::NOT_FOUND,
        GraphError::Changed | GraphError::StaleBase { .. } => StatusCode::CONFLICT,
        GraphError::Busy | GraphError::Restart | GraphError::Cancelled => {
            StatusCode::SERVICE_UNAVAILABLE
        }
        GraphError::Io { .. } | GraphError::EngineFailed(_) => return failure(&error),
        _ => StatusCode::UNPROCESSABLE_ENTITY,
    };
    ApiError::new(status, error)
}

fn failure(error: &dyn Display) -> ApiError {
    tracing::error!(%error, "a graph could not be read");
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, GRAPH_FAILED)
}
