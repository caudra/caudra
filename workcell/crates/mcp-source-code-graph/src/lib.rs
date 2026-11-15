//! Task retrieval and call-graph reference tools over one confined source tree.
//!
//! Two questions, one graph:
//!
//! | Tool | Answers |
//! | --- | --- |
//! | `source_code_context` | what should I read before making this change |
//! | `source_code_refs` | what calls this and from which lines, what does it call, and with `depth` what a change reaches and which tests cover it |
//!
//! # What the graph is not
//!
//! Call edges are recovered from source text by name. Dynamic dispatch, callbacks, function
//! pointers, trait objects, reflection, and macro-generated call sites contribute no edge at all.
//! Every count is therefore a **floor**, every result says so in a field rather than only in prose,
//! and a zero means "none found", never "none exists".
//!
//! Nothing here sandboxes anything. Confinement comes from the filesystem group this crate is
//! constructed over, which is the only path resolver in the process.

pub mod bound;
pub mod catalog;
pub mod crawl;
#[cfg(feature = "mcp")]
pub mod dispatch;
pub mod engine;
pub mod error;
pub mod group;
pub mod limits;
pub mod model_text;
pub mod progress;
pub mod types;

pub use bound::{RAW_RESULT_CEILING_BYTES, Shrinkable, fit};
#[cfg(feature = "mcp")]
pub use catalog::catalog;
pub use catalog::specs;
pub use crawl::{
    CrawlSkip, CrawlTruncation, Crawled, crawl, crawl_filesystem_limits, read_confined,
};
pub use engine::{SourceCodeGraph, estimate_tokens};
pub use error::SourceCodeGraphError;
pub use group::{PreparedSourceCodeContext, PreparedSourceCodeRefs, SourceCodeGraphToolGroup};
pub use limits::SourceCodeGraphLimits;
pub use model_text::ModelText;
pub use progress::{
    GraphPhase, GraphProgress, GraphProgressSink, PROGRESS_FILE_INTERVAL, PhaseNotifier,
};
pub use types::{
    Direction, GraphSummary, RankedSymbol, ReferenceRow, SelectorRefusal, SiteRef,
    SourceCodeContextInput, SourceCodeContextOutput, SourceCodeRefsInput, SourceCodeRefsOutput,
    SymbolRef, site_label,
};
pub use workcell_tool_contract::{ToolAnnotations, ToolSpec};
