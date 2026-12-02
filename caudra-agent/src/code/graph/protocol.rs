//! What crosses between the graph engine and the process that asks. Records and values cross as
//! JSON in the shape the `.cgraph` file writes them, and every list comes as a [`Page`] that
//! says how many items the view holds and whether some were left out.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json};

pub const DEFAULT_LIMIT: usize = 50;
/// The most items one page holds, whatever the limit asked.
pub const MAX_LIMIT: usize = 200;
pub const DEFAULT_DEPTH: usize = 1;
pub const DEFAULT_MAX_HOPS: usize = 3;

/// What a loaded engine holds: the file's bytes by their SHA-256, the build that loaded them,
/// and the embedding model its vectors came from, if any.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub sha256: String,
    pub stamp: String,
    pub embedding: Option<String>,
}

/// Which time a read answers for. `valid_at` and `known_at` take a date (`YYYY-MM-DD`) or an
/// RFC 3339 datetime with an offset. Absent, a read sees every valid time and every receipt.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct View {
    pub valid_at: Option<String>,
    pub known_at: Option<String>,
    pub include_proposed: bool,
}

/// Which slice of a list a read returns.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Window {
    pub limit: usize,
    pub offset: usize,
}

impl Default for Window {
    fn default() -> Self {
        Self {
            limit: DEFAULT_LIMIT,
            offset: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Out,
    In,
    #[default]
    Both,
}

/// Which way a step crossed its link: `out` from the link's `from` to its `to`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Way {
    Out,
    In,
}

/// A read: what the engine answers from what it loaded, never changing it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Read {
    /// The types, link types and props, with the names GQL reads them by.
    Schema,
    /// The records of `ids` known at the view, whatever their status.
    Get {
        ids: Vec<String>,
        #[serde(default)]
        view: View,
    },
    Find(Find),
    Neighbors(Neighbors),
    Paths(Paths),
    /// What backs each of `ids`: a link's quotes and claims, an object's active claims, a claim
    /// itself, and the notes on each.
    Evidence {
        ids: Vec<String>,
        #[serde(default)]
        predicate: Option<String>,
        #[serde(default)]
        view: View,
        #[serde(default)]
        window: Window,
    },
    Claims(Claims),
    /// What the view holds about one object, by predicate.
    Facts {
        id: String,
        #[serde(default)]
        view: View,
    },
    /// One read-only GQL statement over objects and links, with its parameters. GQL reads every
    /// object and link as the file holds it: no view applies.
    Query {
        gql: String,
        #[serde(default)]
        params: Map<String, Json>,
    },
    Stats,
}

/// Objects visible at the view, filtered by type (its subtypes too), by BM25 text over label,
/// aliases and identifiers, and by field values, then ordered and paged.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Find {
    /// A type id, label, or the last segment of its id.
    #[serde(rename = "type")]
    pub type_name: Option<String>,
    pub text: Option<String>,
    /// Field or prop name to the value it must equal. An array field matches when it holds the
    /// value.
    #[serde(rename = "where")]
    pub conditions: Map<String, Json>,
    pub order_by: Option<String>,
    pub descending: bool,
    pub view: View,
    pub window: Window,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Neighbors {
    pub ids: Vec<String>,
    /// Link type ids, labels or names; any when empty.
    #[serde(default)]
    pub via: Vec<String>,
    #[serde(default)]
    pub direction: Direction,
    #[serde(default = "default_depth")]
    pub depth: usize,
    #[serde(default)]
    pub view: View,
    #[serde(default)]
    pub window: Window,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Paths {
    pub from: String,
    pub to: String,
    #[serde(default)]
    pub via: Vec<String>,
    #[serde(default)]
    pub direction: Direction,
    #[serde(default = "default_max_hops")]
    pub max_hops: usize,
    #[serde(default)]
    pub view: View,
    #[serde(default)]
    pub window: Window,
}

/// Claims known at the view, in receipt order: only active ones unless `include_retired`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Claims {
    /// Objects the claims are about; any when empty.
    pub subjects: Vec<String>,
    pub predicate: Option<String>,
    pub include_retired: bool,
    pub view: View,
    pub window: Window,
}

fn default_depth() -> usize {
    DEFAULT_DEPTH
}

fn default_max_hops() -> usize {
    DEFAULT_MAX_HOPS
}

/// What a session engine is asked. Only the registry sends [`Request::ApplyPatch`], after the
/// file it names is written.
#[derive(Debug, Serialize, Deserialize)]
pub enum Request {
    Read(Read),
    /// Moves the engine from the file `base` to the file `next`, whose bytes come as the part.
    ApplyPatch {
        base: String,
        next: String,
    },
    #[cfg(debug_assertions)]
    Probe(Probe),
}

/// Requests for tests of the engine's process. Debug builds only.
#[cfg(debug_assertions)]
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Probe {
    /// The engine's process ID.
    Pid,
    /// Never answers.
    Stall,
    /// Runs a GQL statement without Grafeo's own timeout, so only the deadline ends it.
    Unbounded(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    Schema(Schema),
    /// Records from `get` or `find`, and the ids `get` asked for that the view does not know.
    Records {
        page: Page<Found>,
        missing: Vec<String>,
    },
    Hops(Page<Hop>),
    Paths(Page<Vec<Step>>),
    Evidence(Page<Evidence>),
    Claims(Page<ClaimItem>),
    Facts(Page<Fact>),
    Query(QueryResult),
    Patched {
        sha256: String,
    },
    Stats(Stats),
    #[cfg(debug_assertions)]
    Pid(u32),
}

/// Some of `total` items, from `offset`. `truncated` says items past them were left out, by the
/// limit or by the answer's byte cap.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub total: usize,
    pub offset: usize,
    pub truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Found {
    pub record: Json,
    /// The status its latest known review gives it, else its own.
    pub status: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    pub start: String,
    pub link: String,
    pub link_type: String,
    pub way: Way,
    pub end: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hop {
    pub origin: String,
    pub depth: usize,
    #[serde(flatten)]
    pub step: Step,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "from", rename_all = "snake_case")]
pub enum Evidence {
    /// An entry of a link's inline `evidence`, with its source record.
    Link {
        link: String,
        source: Json,
        entry: Json,
    },
    /// A claim behind `target`, with its source record when the view knows it.
    Claim {
        target: String,
        claim: Json,
        state: String,
        source: Option<Json>,
    },
    Note {
        target: String,
        note: Json,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClaimItem {
    pub claim: Json,
    pub state: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Fact {
    pub predicate: String,
    /// Most recently received first.
    pub values: Vec<Backed>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Backed {
    /// The value asserted, or none when it is the object `object`.
    pub value: Option<Json>,
    pub object: Option<String>,
    /// The active claims behind it; none for a value from the object's `props`.
    pub claims: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QueryResult {
    pub columns: Vec<String>,
    pub rows: Json,
    pub returned: usize,
    pub row_count: usize,
    pub truncated: bool,
    pub elapsed_ms: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Schema {
    pub types: Vec<SchemaEntry>,
    pub link_types: Vec<SchemaEntry>,
    pub props: Vec<SchemaEntry>,
}

/// A type, link type or prop: declared, or only used by a record, as `declared` tells.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaEntry {
    pub id: String,
    pub label: Option<String>,
    /// The label or relation name a GQL query uses, in backticks when it is a full id.
    pub gql: Option<String>,
    pub declared: bool,
    /// Objects of the type, links of the link type, or records with the prop.
    pub used: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stats {
    pub sha256: String,
    pub records: usize,
    pub objects: usize,
    pub links: usize,
    pub claims: usize,
    pub sources: usize,
    pub notes: usize,
    pub reviews: usize,
}

/// A change to a graph file. `base` is the SHA-256 of the file it was made against.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Patch {
    pub base: String,
    pub ops: Vec<PatchOp>,
    /// Who writes it, as `recorded_by` names them: `session:<id>`, `agent:<name>`, `user` or
    /// `import:<tool>`.
    pub writer: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum PatchOp {
    /// Sets `fields` on the record `id`, creating it when absent; a `null` field is removed.
    /// Without an id, a new record of `kind` gets a generated one. Without a kind, a new record
    /// takes the kind its id prefix names, else `object`.
    Upsert {
        #[serde(default)]
        kind: Option<String>,
        #[serde(default)]
        id: Option<String>,
        #[serde(default)]
        fields: Map<String, Json>,
    },
    Remove {
        id: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Patched {
    /// The SHA-256 of the file as written, the base of the next patch.
    pub sha256: String,
    /// Every record written, generated ids included, in op order.
    pub written: Vec<String>,
    pub removed: Vec<String>,
    /// Diagnostics the patch introduced that do not block it.
    pub warnings: Vec<String>,
}
