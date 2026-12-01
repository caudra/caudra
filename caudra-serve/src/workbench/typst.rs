//! The workbench's Typst preview: a worktree's `.typ` file compiled to a PDF by the Typst engine's
//! bounded child process, off the async runtime and with no claim on the worktree. The PDF goes
//! only to the viewer, never into the worktree, and a newer preview of a file stops the one still
//! compiling it.
//!
//! The preview never downloads packages: one the document needs that is not in Caudra's cache gets
//! a hint saying that the agent's `typst.compile`, which asks first, fetches it.

use std::collections::HashMap;
use std::path::{Component, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

use axum::Json;
use axum::extract::{Path, Query, State};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use caudra_agent::code::typst::engine::{self, TypstError};
use caudra_agent::code::typst::output::diagnostic_value;
use caudra_typst::packages::UNIVERSE_NAMESPACE;
use caudra_typst::{Compiled, Diagnostic, Hint, OutputOptions, Severity};
use http::StatusCode;
use serde::Serialize;
use serde_json::{Value, json};

use super::files::{EMPTY_PATH, FileQuery};
use super::{Access, ApiError, NOT_FOUND, run};
use crate::link::spawn_blocking;
use crate::node::NodeState;

const TYPST_EXTENSION: &str = "typ";
pub(super) const NOT_TYPST: &str = "Only a .typ file has a Typst preview";
/// The reason a preview answers when a newer preview of the same file replaced it.
const SUPERSEDED_REASON: &str = "superseded";
const SUPERSEDED: &str = "A newer preview of this file replaced this one";
const NO_REQUEST: &str = "Caudra could not find its package cache";
pub(super) const NOT_DOWNLOADED: &str = "The preview never downloads packages. Ask the agent to compile this document. Its typst.compile asks you before it downloads";
const NOT_CACHED: &str = "is not in Caudra's package cache";
const SEVERITY_FIELD: &str = "severity";
const END_LINE_FIELD: &str = "end_line";
const END_COLUMN_FIELD: &str = "end_column";

/// The preview of each file that runs now, by the main file's path.
static RUNNING: LazyLock<Mutex<HashMap<PathBuf, u64>>> = LazyLock::new(Mutex::default);
static NEXT_RUN: AtomicU64 = AtomicU64::new(0);

/// A compiled preview: the PDF in base64 when the document compiled, its page count, and every
/// error and warning.
#[derive(Serialize)]
pub(super) struct PreviewReply {
    pdf: Option<String>,
    pages: usize,
    diagnostics: Vec<Value>,
}

/// The preview of the file at `source` running now, which a newer one of the same file replaces.
struct Run {
    source: PathBuf,
    id: u64,
}

impl Run {
    fn start(source: PathBuf) -> Self {
        let id = NEXT_RUN.fetch_add(1, Ordering::Relaxed);
        running().insert(source.clone(), id);
        Self { source, id }
    }

    fn replaced(&self) -> bool {
        running().get(&self.source) != Some(&self.id)
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        let mut running = running();
        if running.get(&self.source) == Some(&self.id) {
            running.remove(&self.source);
        }
    }
}

fn running() -> MutexGuard<'static, HashMap<PathBuf, u64>> {
    RUNNING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The `.typ` file at `path` compiled to a PDF, with the worktree as the project root.
pub(super) async fn preview(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Query(query): Query<FileQuery>,
) -> Result<Json<PreviewReply>, ApiError> {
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
    let main = source
        .strip_prefix(&root)
        .unwrap_or(&source)
        .components()
        .filter_map(|component| match component {
            Component::Normal(part) => part.to_str(),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/");
    spawn_blocking(move || {
        let request = engine::request(root, main, OutputOptions::default()).map_err(|error| {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("{NO_REQUEST}: {error}"),
            )
        })?;
        let run = Run::start(source);
        let compiled = engine::compile(request, &|| run.replaced()).map_err(refused)?;
        Ok(Json(reply(compiled)))
    })
    .await
    .map_err(|error| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error))?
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
        error => ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, error),
    }
}

/// What `compiled` answers, each Universe package it missed named in a hint on the errors that
/// name it, or in an error of its own.
fn reply(mut compiled: Compiled) -> PreviewReply {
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
    let pdf = compiled
        .succeeded()
        .then(|| compiled.output.first().map(|pdf| STANDARD.encode(pdf)))
        .flatten();
    PreviewReply {
        pdf,
        pages: compiled.page_count,
        diagnostics: compiled
            .diagnostics
            .iter()
            .map(preview_diagnostic)
            .collect(),
    }
}

/// A diagnostic as the agent's snippets receive it, with its severity and where it ends.
fn preview_diagnostic(diagnostic: &Diagnostic) -> Value {
    let mut value = diagnostic_value(diagnostic);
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

    #[test]
    fn a_newer_preview_of_a_file_replaces_the_one_running() {
        let source = PathBuf::from(SOURCE);
        let older = Run::start(source.clone());
        let newer = Run::start(source.clone());

        assert!(older.replaced());
        assert!(!newer.replaced());
        drop(older);
        assert!(!newer.replaced());
        drop(newer);
        assert!(!running().contains_key(&source));
    }
}
