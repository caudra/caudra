//! One code-intelligence index per project root, shared by every surface in the process.
//!
//! [`hub`] hands out [`RootHandle`]s. Each root has a worker thread that owns a
//! [`workcell_code_intel::Index`]: it crawls the tree through Workcell's confined crawl, follows
//! the disk through a watch, applies editor overlays, and builds snapshots on a thread of its own so
//! it never stops answering. Callers talk to it over channels, so every call works from smol and
//! from tokio alike, and every call that waits takes a deadline.

mod error;
mod hub;
mod model;
mod paths;
mod root;
mod worker;

pub use error::IntelError;
pub use hub::{CodeIntelHub, MAX_ROOTS, hub};
pub use model::{
    Ack, Answer, DiagnosticsState, Event, Freshness, IndexState, Scope, ScopedReport, Sequenced,
    Status,
};
pub use paths::relative_to;
pub use root::RootHandle;
