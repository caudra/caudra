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
//! pointers, call sites a macro generates, and declarations that parse without a call expression
//! contribute no edge. A call written in a Rust macro's arguments does. A count of callers is
//! therefore a **floor**, never a total, and every surface that reports one says so. A zero means
//! "none found", never "none exists".

pub mod cache;
pub mod extract;
mod imports;
pub mod ingest;
mod macro_args;
pub mod model;
pub mod rank;
pub mod resolve;
pub mod retrieve;

pub use cache::{CacheLimits, CacheStats, FactsCache, fingerprint};
pub use extract::{ExtractLimits, FileFacts, extract, extract_from_tree};
pub use ingest::{
    FactsInput, IngestLimits, IngestTruncation, Ingested, SourceInput, ingest, ingest_cached,
    ingest_facts,
};
pub use model::{
    ByteSpan, CallForm, Definition, Facts, FileId, LineSpan, Link, Metrics, NodeId, Reference,
    SkipReason, SkippedFile, SourceFile, SyntaxError, SyntaxErrorKind,
};
pub use rank::{
    Ranking, Teleport, pagerank, proven_reaching, reaching, reaching_hops, teleport_for_paths,
};
pub use resolve::{
    CallSite, Edge, Graph, ReferenceMatch, Resolution, ResolutionDiagnostics, ResolutionTier,
    Resolver, resolve,
};
pub use retrieve::{
    Confidence, LexicalIndex, QueryShape, Retrieval, Scored, retrieve, route, subtokens,
};
pub use workcell_source_languages::{Language, LanguageFamily, ReferenceKind, SymbolKind};
