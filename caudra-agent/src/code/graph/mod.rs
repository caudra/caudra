//! Graph documents for the agent: a persistent engine per open `.cgraph` file, and the registry
//! that opens, patches and retires them.
//!
//! [`Graphs`] keeps one engine session per graph file ([`engine`], `caudra __graph-engine`),
//! loaded on first use, reloaded when the file changes on disk, and evicted when idle or when
//! another graph needs its memory. A [`Graph`] reads through it, and patches the file: the
//! registry validates the patch, writes the canonical file, and only then moves the engine to it.

mod attachment;
mod browse;
pub mod engine;
pub mod output;
mod patch;
mod proposal;
pub mod protocol;
mod queue;
mod registry;
mod resolution;
mod review;
pub mod screening;

use caudra_graph::presets::{Preset, presets};
use caudra_graph::{Document, Fields, Literal, Manifest, Record, Tag, Value};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value as Json};
use sha2::{Digest, Sha256};
use thiserror::Error;

pub use output::{GraphAction, GraphOutput, GraphSize, ReviewCounts};
pub use registry::{
    ADMISSION_TIME, BUDGET, Clock, Graph, Graphs, IDLE_TIME, LIFETIME_CPU, LOAD_TIME, Options,
    Sleep, Stop, SystemClock,
};

use crate::permissions::hex_encode;

const KIND_KEY: &str = "kind";
const ID_KEY: &str = "id";
const TYPE_KEY: &str = "@type";
const LANGUAGE_KEY: &str = "@language";
const VALUE_KEY: &str = "@value";
const VERSION_KEY: &str = "version";
const NAMESPACES_KEY: &str = "namespaces";
const PRESETS_KEY: &str = "presets";
const TITLE_KEY: &str = "title";
/// The namespace a new graph declares for its own types, link types and props.
const LOCAL_NAMESPACE: &str = "local";
const LOCAL_NAMESPACE_BASE: &str = "urn:cgraph:local:";
const GRAPH_ID_PREFIX: &str = "g";
const INTEGER_RANGE: &str = "an integer outside the 64-bit range, which a decimal literal holds";

/// Why a graph read or patch was refused. It crosses from the engine's process to the one that
/// asked, so each variant keeps what it says.
#[derive(Clone, Debug, Error, PartialEq, Eq, Serialize, Deserialize)]
pub enum GraphError {
    #[error("{what} is {size} bytes, over the {limit}-byte limit. Send less at once")]
    TooLarge { what: String, size: u64, limit: u64 },
    #[error("{count} {what} is over the limit of {limit}. Ask in batches of {limit}")]
    TooMany {
        what: String,
        count: usize,
        limit: usize,
    },
    #[error(
        "the graph engine took longer than its {0}-second limit. Narrow the request, or add a LIMIT to the query"
    )]
    TimeLimit(u64),
    #[error("the graph engine needed more memory than its {0} MiB limit. Narrow the request")]
    MemoryLimit(u64),
    #[error("the graph engine ran out of stack. Narrow the request")]
    StackOverflow,
    #[error("the graph engine gave no answer ({0}). Try again, and the graph loads from its file")]
    EngineFailed(String),
    #[error("every graph engine is busy. Try again in a moment")]
    Busy,
    #[error("the graph request was cancelled")]
    Cancelled,
    #[error(
        "the Caudra binary on disk is missing or a different version from the one running. Restart Caudra"
    )]
    Restart,
    #[error("Caudra could not read or write {path} ({reason}). Check the path and its permissions")]
    Io { path: String, reason: String },
    #[error("the graph file does not load. {0}. Fix the file, then open it again")]
    Unreadable(String),
    #[error("the graph file changed since it was opened. Open it again")]
    Changed,
    #[error("the graph changed since {base}. Read it again, then patch from {current}")]
    StaleBase { base: String, current: String },
    #[error(
        "{field} \"{value}\" is not a date or datetime. Write YYYY-MM-DD or an RFC 3339 datetime with an offset"
    )]
    BadTime { field: String, value: String },
    #[error("the value of {name} is {reason}. Write it as plain JSON")]
    BadValue { name: String, reason: String },
    #[error("no record has the id {0}. Find it first, or check the id")]
    UnknownId(String),
    #[error("no {what} is named {name}. Read the schema for the names in use")]
    UnknownName { what: String, name: String },
    #[error(
        "{name} names {} {what}s ({}). Pass one of these ids",
        candidates.len(),
        candidates.join(", ")
    )]
    Ambiguous {
        what: String,
        name: String,
        candidates: Vec<String>,
    },
    #[error("graph queries are read-only. Change the graph through a patch")]
    ReadOnly,
    #[error("the query ran past its {0} ms limit. Narrow the match or add a LIMIT")]
    QueryTimeout(u64),
    #[error("{0}")]
    Index(String),
    #[error(
        "{what} is {size} bytes, over the {limit}-byte cap of an answer. Ask for less, such as chosen fields through a query"
    )]
    AnswerTooLarge { what: String, size: u64, limit: u64 },
    #[error(
        "the patch would leave the graph invalid. {}. Change the patch so these pass",
        .0.join("; ")
    )]
    Invalid(Vec<String>),
    #[error(
        "\"{0}\" is not a kind a patch writes. Use object, link, claim, source, note, review, type, link_type or prop"
    )]
    BadKind(String),
    #[error("{id} is a {kind}, not a {asked}. Leave kind out, or remove {id} and add a new record")]
    KindChange {
        id: String,
        kind: String,
        asked: String,
    },
    #[error(
        "{id} is a {kind}, which never changes once written. Add a review that targets it instead"
    )]
    Immutable { id: String, kind: String },
    #[error("a new {kind} needs an id, such as {example}. Give it one")]
    NeedsId { kind: String, example: String },
    #[error("a patch cannot write {id} because {reason}. Fix that and patch again")]
    BadRecord { id: String, reason: String },
    #[error("{record} cannot be proposed. {reason}")]
    Unproposable { record: String, reason: String },
    #[error("{target} cannot be reviewed. {reason}")]
    Unreviewable { target: String, reason: String },
    #[error("Caudra has no graph preset named {name}. Use one of {known}")]
    UnknownPreset { name: String, known: String },
}

/// A new graph file from the embedded preset `preset`: its schema records as the preset writes
/// them, a manifest that pins it, and a `local` namespace for the graph's own types.
pub fn from_preset(preset: &str, title: Option<&str>) -> Result<Vec<u8>, GraphError> {
    let preset = presets()
        .iter()
        .rev()
        .find(|candidate| candidate.id() == preset)
        .ok_or_else(|| GraphError::UnknownPreset {
            name: preset.to_owned(),
            known: presets()
                .iter()
                .map(Preset::id)
                .collect::<Vec<_>>()
                .join(", "),
        })?;
    let schema = preset.document();
    let mut namespaces = match schema.manifest().field(NAMESPACES_KEY) {
        Some(Value::Object(namespaces)) => namespaces.clone(),
        _ => Fields::new(),
    };
    namespaces.insert(
        LOCAL_NAMESPACE.to_owned(),
        Value::String(LOCAL_NAMESPACE_BASE.to_owned()),
    );
    let pin = Fields::from([
        (ID_KEY.to_owned(), Value::String(preset.id().to_owned())),
        (
            VERSION_KEY.to_owned(),
            Value::String(preset.version().to_owned()),
        ),
    ]);
    let fields = Fields::from([
        (
            ID_KEY.to_owned(),
            Value::String(format!("{GRAPH_ID_PREFIX}_{}", patch::ulid())),
        ),
        (NAMESPACES_KEY.to_owned(), Value::Object(namespaces)),
        (
            PRESETS_KEY.to_owned(),
            Value::Array(vec![Value::Object(pin)]),
        ),
        (
            TITLE_KEY.to_owned(),
            Value::String(title.unwrap_or(preset.title()).to_owned()),
        ),
    ]);
    let manifest =
        Manifest::new(fields).map_err(|reason| GraphError::Unreadable(reason.to_string()))?;
    Document::new(manifest, schema.records().to_vec())
        .map(|document| document.to_canonical())
        .map_err(|duplicate| GraphError::Unreadable(duplicate.to_string()))
}

/// The lowercase hex SHA-256 of `bytes`, as an [`protocol::Identity`] names a file.
pub(crate) fn sha256(bytes: &[u8]) -> String {
    hex_encode(&Sha256::digest(bytes))
}

/// A graph file as a document, refusing a merge left unresolved.
pub(crate) fn parse(bytes: &[u8]) -> Result<Document, GraphError> {
    Document::parse(bytes)
        .map(|parsed| parsed.document)
        .map_err(|error| GraphError::Unreadable(error.to_string()))
}

/// `record` as its file line writes it, `kind` and `id` first.
pub(crate) fn record_json(record: &Record) -> Json {
    let mut fields = Map::with_capacity(record.fields().len() + 2);
    fields.insert(KIND_KEY.to_owned(), Json::from(record.kind().name()));
    fields.insert(ID_KEY.to_owned(), Json::from(record.id()));
    fields.extend(
        record
            .fields()
            .iter()
            .map(|(name, value)| (name.clone(), value_json(value))),
    );
    Json::Object(fields)
}

pub(crate) fn value_json(value: &Value) -> Json {
    match value {
        Value::Null => Json::Null,
        Value::Bool(flag) => Json::Bool(*flag),
        Value::Int(number) => Json::from(*number),
        Value::Float(number) => Number::from_f64(*number).map_or(Json::Null, Json::Number),
        Value::String(text) => Json::from(text.as_str()),
        Value::Array(items) => Json::Array(items.iter().map(value_json).collect()),
        Value::Object(fields) => Json::Object(
            fields
                .iter()
                .map(|(name, value)| (name.clone(), value_json(value)))
                .collect(),
        ),
        Value::Literal(literal) => literal_json(literal),
    }
}

fn literal_json(literal: &Literal) -> Json {
    let (key, tag) = match literal.tag() {
        Tag::Type(datatype) => (TYPE_KEY, datatype.name()),
        Tag::Language(language) => (LANGUAGE_KEY, language.as_str()),
    };
    let mut fields = Map::with_capacity(2);
    fields.insert(key.to_owned(), Json::from(tag));
    fields.insert(VALUE_KEY.to_owned(), Json::from(literal.value()));
    Json::Object(fields)
}

/// `json` as a graph value, or why a graph holds no such value. A typed literal stays an
/// object until a record takes it.
pub(crate) fn value_of(json: &Json) -> Result<Value, String> {
    Ok(match json {
        Json::Null => Value::Null,
        Json::Bool(flag) => Value::Bool(*flag),
        Json::Number(number) => match (number.as_i64(), number.as_f64()) {
            (Some(integer), _) => Value::Int(integer),
            (None, Some(_)) if number.is_u64() => return Err(INTEGER_RANGE.to_owned()),
            (None, Some(float)) => Value::Float(float),
            (None, None) => return Err(INTEGER_RANGE.to_owned()),
        },
        Json::String(text) => Value::String(text.clone()),
        Json::Array(items) => Value::Array(items.iter().map(value_of).collect::<Result<_, _>>()?),
        Json::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(name, value)| Ok((name.clone(), value_of(value)?)))
                .collect::<Result<_, String>>()?,
        ),
    })
}

#[cfg(test)]
mod tests;
