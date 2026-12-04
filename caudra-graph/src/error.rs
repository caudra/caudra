use std::fmt;

use thiserror::Error;

use crate::document::{MAX_RECORDS, SIZE_CAP_BYTES, SIZE_WARNING_BYTES};
use crate::json::MAX_DEPTH;
use crate::value::Datatype;

const SHOWN_LINE_ERRORS: usize = 3;

/// Why a line, a record or a value was refused.
#[derive(Clone, Debug, Error, PartialEq)]
pub enum Reason {
    #[error("not valid UTF-8")]
    NotUtf8,
    #[error("trailing characters after the JSON value")]
    TrailingCharacters,
    #[error("expected {0}")]
    Expected(&'static str),
    #[error("invalid literal, expected true, false or null")]
    InvalidKeyword,
    #[error("nesting deeper than {MAX_DEPTH}")]
    TooDeep,
    #[error("NaN and Infinity are not JSON numbers")]
    NotANumber,
    #[error("unexpected character")]
    UnexpectedCharacter,
    #[error("unexpected end of line")]
    UnexpectedEnd,
    #[error("duplicate key \"{0}\"")]
    DuplicateKey(String),
    #[error("invalid escape")]
    InvalidEscape,
    #[error("\\u needs exactly four hex digits")]
    BadUnicodeEscape,
    #[error("lone surrogate in \\u escape")]
    LoneSurrogate,
    #[error("raw control character in string")]
    RawControl,
    #[error("unterminated string")]
    UnterminatedString,
    #[error("invalid number")]
    InvalidNumber,
    #[error("integer outside the 64-bit range (write it as a decimal literal)")]
    IntegerOutOfRange,
    #[error("number overflows a 64-bit float")]
    FloatOverflow,
    #[error("number underflows a 64-bit float")]
    FloatUnderflow,
    #[error("floats must be finite")]
    NonFiniteFloat,
    #[error("a line must be a JSON object")]
    NotAnObject,
    #[error("missing manifest line")]
    MissingManifest,
    #[error("the first line must be the manifest, {{\"cgraph\":0,...}}")]
    NotManifest,
    #[error("unsupported cgraph version {0}")]
    UnsupportedVersion(i64),
    #[error("a record needs a string \"kind\"")]
    MissingKind,
    #[error("kind \"{0}\" must match [a-z_][a-z0-9_]*")]
    InvalidKind(String),
    #[error("a record needs a string \"id\"")]
    MissingId,
    #[error("id \"{0}\" must be non-empty without whitespace or controls")]
    InvalidId(String),
    #[error("field \"{0}\" must match [a-z_][a-z0-9_]*")]
    InvalidFieldName(String),
    #[error("field \"{0}\" is reserved")]
    ReservedField(String),
    #[error("ids starting with '!' are reserved for conflict records")]
    ReservedIdPrefix,
    #[error("a conflict id must start with '!'")]
    ConflictIdPrefix,
    #[error("this merge conflict is unresolved. Resolve it and delete the conflict record")]
    UnresolvedConflict,
    #[error("duplicate id (first on line {first_line})")]
    DuplicateId { first_line: usize },
    #[error(
        "a typed value has exactly a string \"@value\" and one string \"@type\" or \"@language\""
    )]
    TypedValueShape,
    #[error("unknown value type \"{0}\". Use date, datetime, decimal or duration")]
    UnknownDatatype(String),
    #[error("vectors and embeddings are derived data and never stored in a .cgraph file")]
    VectorValue,
    #[error("\"{value}\" is not a valid {datatype}")]
    InvalidLiteral { datatype: Datatype, value: String },
    #[error("\"{0}\" is not a well-formed BCP 47 language tag")]
    InvalidLanguageTag(String),
}

/// What is wrong with one line of a file, and the record's id when the line got that far.
#[derive(Clone, Debug, PartialEq)]
pub struct LineError {
    pub line: usize,
    pub column: usize,
    pub id: Option<String>,
    pub reason: Reason,
}

impl fmt::Display for LineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}, column {}", self.line, self.column)?;
        if let Some(id) = &self.id {
            write!(f, " ({id})")?;
        }
        write!(f, ": {}", self.reason)
    }
}

/// A file or a write past the v1 bounds.
#[derive(Clone, Debug, Error, PartialEq)]
pub enum LimitError {
    #[error("{bytes} bytes is over the {SIZE_CAP_BYTES}-byte cap of a graph file")]
    TooLarge { bytes: usize },
    #[error("{records} records is over the {MAX_RECORDS}-record cap of a graph file")]
    TooManyRecords { records: usize },
}

#[derive(Clone, Debug, Error, PartialEq)]
pub enum ParseError {
    #[error(transparent)]
    Limit(#[from] LimitError),
    #[error("{}", summarise(.0))]
    Lines(Vec<LineError>),
}

fn summarise(errors: &[LineError]) -> String {
    let shown: Vec<String> = errors
        .iter()
        .take(SHOWN_LINE_ERRORS)
        .map(ToString::to_string)
        .collect();
    let hidden = errors.len().saturating_sub(SHOWN_LINE_ERRORS);
    let more = if hidden > 0 {
        format!("; and {hidden} more")
    } else {
        String::new()
    };
    format!("{}{more}", shown.join("; "))
}

/// Something worth telling the reader that does not stop the file from loading.
#[derive(Clone, Debug, Error, PartialEq)]
pub enum Warning {
    #[error(
        "{bytes} bytes is over {SIZE_WARNING_BYTES} bytes; graph files are capped at {SIZE_CAP_BYTES}"
    )]
    LargeFile { bytes: usize },
}

/// Two records with one id given to [`crate::Document::new`].
#[derive(Clone, Debug, Error, PartialEq)]
#[error("duplicate id \"{0}\"")]
pub struct DuplicateId(pub String);
