//! Code intelligence over the source graph: positions, an index with editor overlays, queries, and
//! the provider contract an external language server will plug into.
//!
//! Protocol-neutral and runtime-neutral. Nothing here reads a file, watches a tree, or speaks HTTP:
//! a host feeds [`Index`] the text it read, owns it on one thread, and hands [`View`]s to
//! whoever answers queries.
//!
//! Every answer is syntactic or name-based. Each item says how far it can be trusted with an
//! [`Exactness`], and a caller must show it.

mod index;
mod model;
mod position;
mod provider;
pub mod query;
mod snapshot;
mod view;

pub use index::{Index, IndexError, SnapshotJob, Upsert};
pub use model::{
    Call, CallDirection, CallHierarchy, CompletionItem, CompletionList, CompletionSource,
    Diagnostic, DiagnosticReport, DocumentSymbol, Exactness, Highlight, HighlightKind, Hover,
    HoverSymbol, Location, OverlayOwner, ProviderId, QueryContext, Severity, Symbol, SymbolKind,
};
pub use position::{LineIndex, Position, PositionEncoding, Range};
pub use provider::{
    Capabilities, DocumentChange, GraphProvider, Provider, ProviderError, Query, Request, Response,
    Router, Timer, ViewSource, answer, answer_file,
};
pub use snapshot::{Coverage, FileView, Snapshot, language_of};
pub use view::View;
