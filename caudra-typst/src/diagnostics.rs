//! Typst's diagnostics as plain data: where each points, as a file and 1-based lines and columns,
//! and what it says.

use serde::{Deserialize, Serialize};
use typst::World;
use typst::WorldExt;
use typst::diag::{self, SourceDiagnostic};
use typst::syntax::{DiagSpan, FileId, Lines, VirtualRoot};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warning,
}

/// A place in a file, 1-based.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Position {
    pub line: usize,
    /// In characters.
    pub column: usize,
}

/// A stretch of a file: a project file relative to the root, or a package's file as
/// `@namespace/name:version/path`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Location {
    pub file: String,
    pub start: Position,
    pub end: Position,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hint {
    pub message: String,
    pub location: Option<Location>,
}

/// A step of the calls, show rules and imports that led to a diagnostic.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceEntry {
    pub message: String,
    pub location: Option<Location>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostic {
    pub severity: Severity,
    pub location: Option<Location>,
    pub message: String,
    pub hints: Vec<Hint>,
    pub trace: Vec<TraceEntry>,
}

pub(crate) fn convert(world: &dyn World, diagnostic: &SourceDiagnostic) -> Diagnostic {
    Diagnostic {
        severity: match diagnostic.severity {
            diag::Severity::Error => Severity::Error,
            diag::Severity::Warning => Severity::Warning,
        },
        location: locate(world, diagnostic.span),
        message: diagnostic.message.to_string(),
        hints: diagnostic
            .hints
            .iter()
            .map(|hint| Hint {
                message: hint.v.to_string(),
                location: locate(world, hint.span),
            })
            .collect(),
        trace: diagnostic
            .trace
            .iter()
            .map(|point| TraceEntry {
                message: point.v.to_string(),
                location: locate(world, point.span),
            })
            .collect(),
    }
}

/// Where `span` points, or none for a span detached from any file or in a file that cannot be
/// read as text.
fn locate(world: &dyn World, span: impl Into<DiagSpan>) -> Option<Location> {
    let span = span.into();
    let id = span.id()?;
    let range = world.range(span)?;
    let lines = lines(world, id)?;
    let position = |byte| {
        let (line, column) = lines.byte_to_line_column(byte)?;
        Some(Position {
            line: line + 1,
            column: column + 1,
        })
    };
    Some(Location {
        file: name(id),
        start: position(range.start)?,
        end: position(range.end)?,
    })
}

fn lines(world: &dyn World, id: FileId) -> Option<Lines<String>> {
    match world.source(id) {
        Ok(source) => Some(source.lines().clone()),
        Err(_) => world.file(id).ok()?.lines().ok(),
    }
}

/// The file `id` names: a project file relative to the root, or a package's.
pub(crate) fn name(id: FileId) -> String {
    match id.root() {
        VirtualRoot::Project => id.vpath().get_without_slash().to_owned(),
        VirtualRoot::Package(package) => format!("{package}{}", id.vpath().get_with_slash()),
    }
}
