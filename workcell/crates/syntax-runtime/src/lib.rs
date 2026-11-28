//! tree-sitter parsing confined to a WebAssembly guest. Grammars and their external scanners run
//! inside wasmtime under a memory limit, a deadline and cancellation, so a scanner that loops,
//! overflows or reads out of bounds costs one discarded instance instead of the process. The host
//! receives each tree as a validated node table and answers tree-sitter's `Node` and `TreeCursor`
//! methods from it without tree-sitter.

pub mod abi;
mod compilation;
mod document;
mod error;
#[cfg(debug_assertions)]
pub mod fault;
mod instance;
mod memo;
mod query;
mod runtime;
mod tree;

pub use abi::{Grammar, Limits, Predicate, PredicateArg, Property, Quantifier, QueryErrorKind};
pub use document::Document;
pub use error::{InvalidOutput, SyntaxError, TrapKind};
pub use query::{Query, QueryCapture, QueryMatch, QueryMatches, QueryOptions};
pub use runtime::{
    CALL_CEILING, Cancel, DEFAULT_MEMORY_LIMIT_BYTES, MAX_CALLS_PER_INSTANCE, MAX_KEPT_BYTES,
    ParseOptions, RECYCLE_HEADROOM_BYTES, RuntimeOptions, SyntaxRuntime, warm,
};
pub use tree::{Children, InputEdit, Language, Node, Point, Range, SyntaxTree, TreeCursor};
