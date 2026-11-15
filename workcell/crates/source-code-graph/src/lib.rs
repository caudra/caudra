//! A symbol graph over a source tree: extraction, resolution, ranking, and retrieval.
//!
//! The pipeline has four stages and no back edges. Each stage's output is plain data, so any stage
//! can be exercised on a hand-built input rather than a real repository.
//!
//! ```text
//! extract  ->  resolve  ->  rank  ->  report
//! ```
//!
//! Nothing here touches the filesystem or a protocol. A caller supplies already-read, already-
//! authorized sources; path resolution and confinement belong to the filesystem crate, and this one
//! must never grow a second resolver.
//!
//! # What the graph is not
//!
//! The call graph is extracted from source text by name. Dynamic dispatch, callbacks, function
//! pointers, macro-generated call sites, and declarations that parse without a call expression
//! contribute no edge. A count of callers is therefore a **floor**, never a total, and every
//! surface that reports one says so. A zero means "none found", never "none exists".

pub mod cache;
pub mod extract;
#[cfg(feature = "git")]
pub mod git;
pub mod ingest;
pub mod model;
pub mod rank;
pub mod resolve;
pub mod retrieve;

pub use cache::{CacheLimits, CacheStats, FactsCache};
pub use extract::{ExtractLimits, FileFacts, extract, extract_from_tree};
#[cfg(feature = "git")]
pub use git::{
    CoChange, History, HistoryLimits, Signals, Truncation, Unavailable, signals, teleport_for_paths,
};
pub use ingest::{
    FactsInput, IngestLimits, IngestTruncation, Ingested, SourceInput, ingest, ingest_cached,
    ingest_facts,
};
pub use model::{
    ByteSpan, CallForm, Definition, Facts, FileId, LineSpan, Metrics, NodeId, Reference,
    SkipReason, SkippedFile, SourceFile, SyntaxError, SyntaxErrorKind,
};
pub use rank::{Ranking, Teleport, pagerank, reaching, reaching_hops};
pub use resolve::{
    CallSite, Edge, Graph, ReferenceMatch, Resolution, ResolutionDiagnostics, ResolutionTier,
    Resolver, resolve,
};
pub use retrieve::{Confidence, QueryShape, Retrieval, Scored, retrieve, route, subtokens};
pub use workcell_source_languages::{Language, LanguageFamily, ReferenceKind, SymbolKind};
