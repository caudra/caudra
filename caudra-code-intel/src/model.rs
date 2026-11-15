use serde::Serialize;
use workcell_code_intel::{Coverage, DiagnosticReport, OverlayOwner, ProviderError, Response};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum IndexState {
    /// The first crawl is still running: per-file answers cover what it has reached.
    #[default]
    Indexing,
    Ready,
    /// The root could not be opened or crawled. `Status::failure` says why.
    Failed,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub state: IndexState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
    pub coverage: Coverage,
    /// No bound cut the crawl short and every file found fit in the index.
    pub complete: bool,
    /// The index generation the last published disk snapshot reflects; 0 before the first.
    pub generation: u64,
    /// Whether changes on disk reach the index without a refresh.
    pub watching: bool,
}

/// Whose text a diagnostic is about.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum Scope {
    /// The bytes on disk, which every subscriber hears about.
    Disk,
    /// One owner's unsaved overlay, which only that owner hears about.
    Overlay(OverlayOwner),
}

impl Scope {
    pub(crate) const fn owner(&self) -> Option<&OverlayOwner> {
        match self {
            Self::Disk => None,
            Self::Overlay(owner) => Some(owner),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScopedReport {
    pub scope: Scope,
    /// The overlay revision the report analysed, `None` on disk.
    pub revision: Option<u64>,
    pub report: DiagnosticReport,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Event {
    Status(Status),
    /// A file's diagnostics changed. An empty report means the file is now clean.
    Diagnostics(ScopedReport),
    /// Drop what is held for `path` in `scope`: the file left the index, or the overlay closed and
    /// the disk's diagnostics apply again.
    Cleared {
        scope: Scope,
        path: String,
    },
    /// The subscriber fell behind and events before this one were dropped. Read
    /// [`crate::RootHandle::diagnostics_state`] and ignore queued events up to its `seq`.
    Resync,
}

/// Sequence numbers rise across one root; a subscriber sees the subset meant for it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Sequenced {
    pub seq: u64,
    pub event: Event,
}

/// Every diagnostic one subscriber would hold, as of `seq`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiagnosticsState {
    pub seq: u64,
    pub status: Status,
    pub reports: Vec<ScopedReport>,
}

/// An overlay change the index applied.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Ack {
    pub revision: u64,
    pub generation: u64,
}

/// How long a graph query waits for a snapshot that reflects every change made before it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Freshness {
    /// Until the deadline, then answer from the last snapshot.
    Wait,
    /// Answer from the last snapshot at once, and rebuild in the background.
    Latest,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Answer {
    pub response: Result<Response, ProviderError>,
    /// The index generation the answer reflects.
    pub generation: u64,
    /// The revision of the query file's overlay the answer read, `None` for the bytes on disk.
    pub revision: Option<u64>,
    /// The answer predates changes the index already holds.
    pub stale: bool,
    pub coverage: Coverage,
}
