//! Graph documents: the `.cgraph` file format (SPEC-v1).
//!
//! A file is JSON Lines: a manifest, then one record per line. [`Document::parse`] reads it
//! leniently in layout and strictly in content, and [`Document::to_canonical`] writes the one
//! canonical form, so parsing a canonical file and writing it gives the same bytes.
//!
//! Records keep every field they were written with. Fields of the wrong shape for their kind are
//! the validator's to report ([`validate`]), not the reader's to drop. [`Timeline`] answers what
//! a document says at a valid time and as of a receipt. [`presets`] are the schemas this build
//! ships.

mod document;
mod error;
mod field;
mod json;
pub mod presets;
mod record;
mod temporal;
mod validate;
mod value;

pub use document::{
    Document, FORMAT_VERSION, MAX_LINE_ERRORS, MAX_RECORDS, Manifest, Mode, Parsed, SIZE_CAP_BYTES,
    SIZE_WARNING_BYTES, check_limits,
};
pub use error::{DuplicateId, LimitError, LineError, ParseError, Reason, Warning};
pub use record::{CONFLICT_PREFIX, EVIDENCE_SOURCE, Kind, Record, Reference};
pub use temporal::{Asserted, Backed, ClaimState, Fact, Instant, Status, Timeline, View, Visible};
pub use validate::{Code, Diagnostic, Severity, validate};
pub use value::{Datatype, Fields, Literal, Tag, Value, canonical_language_tag, is_date};
