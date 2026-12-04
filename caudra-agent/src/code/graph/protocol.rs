//! What crosses between the graph engine and the process that asks. Records and values cross as
//! JSON in the shape the `.cgraph` file writes them, and every list comes as a [`Page`] that
//! says how many items the view holds and whether some were left out.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json};

pub const DEFAULT_LIMIT: usize = 50;
/// The most items one page holds, whatever the limit asked.
pub const MAX_LIMIT: usize = 200;
pub const DEFAULT_DEPTH: usize = 1;
pub const DEFAULT_MAX_HOPS: usize = 3;
pub const DEFAULT_GROUP_CAP: usize = 12;
/// The most links one focus group shows, whatever the cap asked.
pub const MAX_GROUP_CAP: usize = 50;
/// The most roots one focus starts from.
pub const MAX_ROOTS: usize = 20;
/// The most objects and links one selection sends to chat.
pub const MAX_ATTACHED: usize = 50;
/// The most values each facet counts.
pub const MAX_FACETS: usize = 50;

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
    /// itself, and the notes on each. `include_retired` adds the claims the view knows but no
    /// longer holds: rejected, superseded, proposed, or outside the valid time.
    Evidence {
        ids: Vec<String>,
        #[serde(default)]
        predicate: Option<String>,
        #[serde(default)]
        include_retired: bool,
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
    /// Every type and link type, with how many objects and links the view shows of each.
    Outline(View),
    Rows(Rows),
    Search(Search),
    Focus(Focus),
    /// Every path within `max_hops` that visits no object twice, shortest first.
    Routes(Paths),
    /// Every batch, by when it became known.
    Batches(Window),
    Attachment(Attach),
    Resolve(Resolve),
    Queue(Queue),
}

/// The review queue: objects, links and claims whose latest status is `proposed`, in the order
/// they were received, of `kinds` only when it names any and of `targets` only when it names
/// any.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Queue {
    pub kinds: Vec<Reviewable>,
    pub targets: Vec<String>,
    pub window: Window,
}

/// The kinds of record a review gives a status.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reviewable {
    Object,
    Link,
    Claim,
}

/// A page of the queue, and how many of each kind wait in all.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Pending {
    pub page: Page<Entry>,
    pub counts: QueueCounts,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueCounts {
    pub objects: usize,
    pub links: usize,
    pub claims: usize,
}

/// A record waiting for review, with what a reviewer reads to decide on it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub target: String,
    pub kind: Reviewable,
    pub record: Json,
    /// A link's type, or a claim's predicate.
    pub predicate: Option<Named>,
    /// A link's endpoints, or a claim's subject and the object it names.
    pub ends: Vec<Node>,
    /// The source a claim cites, or the one a link's first quote names, with that quote.
    pub source: Option<Json>,
    pub quote: Option<String>,
    pub proposed_at: Option<String>,
    pub proposed_by: Option<String>,
    /// Why it was proposed or reopened, from its latest review.
    pub reason: Option<String>,
    /// For an object, the objects outside the queue whose label or an alias equals its label,
    /// normalised.
    pub namesakes: Vec<Node>,
    pub suggestion: Option<Suggestion>,
    /// The reviews of it, oldest first.
    pub reviews: Vec<String>,
}

/// What a decision model answered about an entry. It decides nothing: the entry stays proposed
/// until someone reviews it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Judgement {
    /// `same` or `different` for a namesake, `supports`, `reversed` or `unrelated` for a quote,
    /// or the link type id a link's quote reads as, else `none`.
    pub answer: String,
    /// The review the answer points to, if any.
    pub verdict: Option<Verdict>,
    pub confidence: f64,
    pub model: Option<String>,
    /// The record it was compared with: the namesake, or the link type the quote reads as.
    pub about: Option<String>,
}

/// A judgement as the file keeps it, in the review record `review`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Suggestion {
    pub review: String,
    #[serde(flatten)]
    pub judgement: Judgement,
}

/// What a screening kept: the file's SHA-256 once it wrote, the reviews that keep the
/// judgements, and the entries the model gave no answer for in time, which wait without one.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Screened {
    pub sha256: Option<String>,
    pub suggestions: Vec<String>,
    pub unanswered: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Accept,
    Reject,
    Dispute,
    /// Back to `proposed`, into the queue.
    Reopen,
}

/// The objects the view shows that `label` may name, best first. `type` keeps only objects of
/// that type or its subtypes, and words of `context` that name an object's neighbours rank it
/// higher.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Resolve {
    pub label: String,
    #[serde(rename = "type")]
    pub type_name: Option<String>,
    pub context: Option<String>,
    pub view: View,
}

/// The objects a label may name. `id` is the one object whose label, alias or identifier equals
/// the label, as written or normalised, when no other object's does; otherwise it is none and
/// `abstained` says why. Word similarity only ranks candidates, never names one.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Resolution {
    pub id: Option<String>,
    pub abstained: Option<Abstained>,
    pub candidates: Vec<Candidate>,
    pub total: usize,
    pub truncated: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Abstained {
    /// No object's label, alias, identifier or words match.
    NoMatch,
    /// Objects share words with the label, but none has it as a label, alias or identifier.
    OnlySimilar,
    /// Several objects have the label as a label, alias or identifier.
    Ambiguous,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Candidate {
    pub node: Node,
    pub score: f64,
    /// What matched, strongest first.
    pub evidence: Vec<Clue>,
}

/// One thing that matched: which text of the object, how, the text itself, and what it scored.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Clue {
    pub field: ClueField,
    pub basis: Basis,
    pub text: String,
    pub score: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClueField {
    Label,
    Alias,
    Identifier,
    /// The label of an object linked to the candidate, which the context names.
    Neighbor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Basis {
    /// The text equals the label.
    Exact,
    /// The text equals the label once both are lowercased with punctuation and spacing folded.
    Normalized,
    /// The text shares words with the label, ranked by BM25.
    Words,
    /// The context names the text.
    Context,
}

/// One page of objects or links the view shows, filtered, ordered, and counted by facet.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rows {
    pub kind: RowKind,
    /// Type ids or names for objects, their subtypes included; link type ids or names for links.
    pub types: Vec<String>,
    pub statuses: Vec<String>,
    /// A source id: only records a known quote or claim from it backs.
    pub source: Option<String>,
    /// Only records whose valid time meets `[valid_from, valid_to)`. A record without one is
    /// valid throughout.
    pub valid_from: Option<String>,
    pub valid_to: Option<String>,
    pub sort: Sort,
    pub descending: bool,
    pub view: View,
    pub window: Window,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RowKind {
    #[default]
    Objects,
    Links,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sort {
    #[default]
    Label,
    Id,
    Type,
    /// An object's links at the view; a link's claims and quotes.
    Degree,
    Received,
}

/// Objects the view shows whose label, aliases or identifiers match `text`, best first.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Search {
    pub text: String,
    pub types: Vec<String>,
    pub view: View,
    pub window: Window,
}

/// The links around `roots`, grouped by where they start, their link type and the way they are
/// crossed, with at most `cap` of each group. A second hop expands only the objects shown.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Focus {
    pub roots: Vec<String>,
    #[serde(default = "default_depth")]
    pub hops: usize,
    #[serde(default = "default_cap")]
    pub cap: usize,
    #[serde(default)]
    pub via: Vec<String>,
    #[serde(default)]
    pub direction: Direction,
    #[serde(default)]
    pub view: View,
}

/// A selection for chat: the objects and links of `ids` in the graph at `path`, as revision
/// `revision` holds it, read at `view`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attach {
    pub path: String,
    pub revision: String,
    pub ids: Vec<String>,
    #[serde(default)]
    pub view: View,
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

fn default_cap() -> usize {
    DEFAULT_GROUP_CAP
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
    /// What changed to the loaded file from an older revision of it, whose bytes come as the part
    /// and hash to `old`.
    Diff {
        old: String,
        #[serde(default)]
        window: Window,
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
    Outline(Outline),
    Rows {
        page: Page<Row>,
        facets: Facets,
    },
    Hits(Page<Hit>),
    Focus {
        roots: Vec<Node>,
        groups: Page<Group>,
    },
    Routes(Routes),
    Batches(Page<Batch>),
    Attachment(Attachment),
    Changes(Changes),
    Resolved(Resolution),
    Queue(Pending),
    #[cfg(debug_assertions)]
    Pid(u32),
}

/// An object as a list or a canvas shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Node {
    pub id: String,
    pub label: Option<String>,
    pub types: Vec<String>,
    pub status: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outline {
    /// The objects and links the view shows.
    pub objects: usize,
    pub links: usize,
    pub types: Vec<OutlineEntry>,
    pub link_types: Vec<OutlineEntry>,
    pub props: Vec<OutlineProp>,
}

/// A prop, declared or only used, with the objects and links the view shows that hold it plus the
/// claims active at the view that assert it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutlineProp {
    pub id: String,
    pub label: Option<String>,
    pub datatype: Option<String>,
    pub declared: bool,
    pub count: usize,
}

/// A type or link type, declared or only used, with the objects or links of exactly it the view
/// shows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutlineEntry {
    pub id: String,
    pub label: Option<String>,
    pub declared: bool,
    pub count: usize,
    /// The types a type extends.
    pub extends: Vec<String>,
    pub inverse_label: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Row {
    pub record: Json,
    pub status: Option<String>,
    /// An object's links the view shows, out and in, self-loops counted once each way.
    pub degree: Option<Degree>,
    /// An object's facts at the view, each with the value its latest active claim asserts.
    pub facts: Vec<Fact>,
    /// A link's endpoints; empty for an object.
    pub ends: Vec<Node>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Degree {
    pub out: usize,
    #[serde(rename = "in")]
    pub incoming: usize,
}

/// How many rows each value of a filter would hold, with the other filters applied: the most
/// frequent first, at most [`MAX_FACETS`] of each.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Facets {
    pub types: Vec<Facet>,
    pub statuses: Vec<Facet>,
    pub sources: Vec<Facet>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Facet {
    pub value: String,
    pub count: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Matched {
    Label,
    Alias,
    Identifier,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Hit {
    pub node: Node,
    pub score: f64,
    /// Which text of the object holds a word of the search, else none.
    pub matched: Option<Matched>,
}

/// The links of one link type crossed one way from `anchor`, `total` of them, of which `links`
/// shows the first by label.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group {
    pub anchor: String,
    pub depth: usize,
    pub link_type: String,
    pub way: Way,
    pub total: usize,
    pub links: Vec<Member>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub link: String,
    pub node: Node,
}

/// Paths shortest first, and how many of each length there are. `exact` is false when there were
/// too many to count, so the totals are floors.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Routes {
    pub page: Page<Route>,
    pub lengths: Vec<Length>,
    pub exact: bool,
}

/// The links a path crosses, and the objects it passes from its start to its end.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Route {
    pub steps: Vec<Step>,
    pub nodes: Vec<Node>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Length {
    pub hops: usize,
    pub total: usize,
}

/// Records written together: when the first and the last were received, which is when the
/// batch became known.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Batch {
    pub id: String,
    pub first: String,
    pub last: String,
    pub records: usize,
    pub writers: Vec<String>,
}

/// A selection for chat: what it is, and the text the model reads about it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    pub resource: Resource,
    pub text: String,
}

/// What a selection names: the file, its bytes by SHA-256, the view as read, and the objects and
/// links of it the view shows. `missing` holds the ids it does not.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resource {
    pub path: String,
    pub revision: String,
    pub sha256: String,
    pub view: View,
    pub objects: Vec<String>,
    pub links: Vec<String>,
    pub missing: Vec<String>,
}

/// The changes from the old revision to the new one: manifest fields, then records.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Changes {
    pub old: String,
    pub new: String,
    pub added: usize,
    pub removed: usize,
    pub changed: usize,
    pub manifest: Vec<FieldDiff>,
    pub records: Page<RecordDiff>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Op {
    Added,
    Removed,
    Changed,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RecordDiff {
    pub id: String,
    pub kind: String,
    pub op: Op,
    pub old: Option<Version>,
    pub new: Option<Version>,
    pub fields: Vec<FieldDiff>,
    /// For a schema record, how many records name it.
    pub affects: Option<usize>,
}

/// A record as one revision has it: that revision's label and, for a link, its endpoints.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Version {
    pub label: String,
    pub kind: String,
    pub link_type: Option<Named>,
    pub from: Option<Named>,
    pub to: Option<Named>,
}

/// A record an endpoint names, with the label its revision gives it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Named {
    pub id: String,
    pub label: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldOp {
    Value,
    SetAdded,
    SetRemoved,
}

/// A field that changed, by its path of keys. `old` and `new` are absent where the field is.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FieldDiff {
    pub path: Vec<String>,
    pub op: FieldOp,
    pub old: Option<Json>,
    pub new: Option<Json>,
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
    /// A claim behind `target`, with its source record when the view knows it, when it became
    /// known, and the known claims that supersede or contradict it. The claim's own `supersedes`
    /// and `contradicts` keep only claims the view knows.
    Claim {
        target: String,
        claim: Json,
        state: String,
        source: Option<Json>,
        received_at: Option<String>,
        superseded_by: Vec<String>,
        contradicted_by: Vec<String>,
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

/// New records for review, made against the file `base`. Objects, links and claims are written
/// with status `proposed`, each with an entry in the review queue. Sources are written as they
/// are, so claims and quotes can cite them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Propose {
    pub base: String,
    pub records: Vec<Proposal>,
    /// Source ids to the text read from each, to find every quote that cites it in.
    #[serde(default)]
    pub texts: BTreeMap<String, String>,
    /// Why the records are proposed, which each queue entry keeps.
    #[serde(default)]
    pub reason: Option<String>,
    pub writer: String,
}

/// One record to propose: its fields as a patch writes them, without `status` or the receipt,
/// which the host sets. Without an id, it gets a generated one.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Proposal {
    pub kind: ProposalKind,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub fields: Map<String, Json>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalKind {
    Object,
    Link,
    Claim,
    Source,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Proposed {
    pub sha256: String,
    /// Every record written, generated ids included, in the proposal's order.
    pub written: Vec<String>,
    /// The review records that queue them, one per object, link or claim written.
    pub queued: Vec<String>,
    /// Records the file already held with the same content, which nothing was added for.
    pub unchanged: Vec<String>,
    pub warnings: Vec<String>,
}

/// Statuses for queued records, made against the file `base`. Each is a new `review` record,
/// so a later review can reverse it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Review {
    pub base: String,
    pub decisions: Vec<Decision>,
    pub writer: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Decision {
    pub target: String,
    pub verdict: Verdict,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reviewed {
    pub sha256: String,
    /// The review records written, in the decisions' order.
    pub written: Vec<String>,
    /// Targets that already had the status asked, which nothing was written for.
    pub unchanged: Vec<String>,
    pub warnings: Vec<String>,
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
