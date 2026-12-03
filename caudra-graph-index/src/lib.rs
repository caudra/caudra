//! The query index over a graph document.
//!
//! [`GraphIndex`] is what the graph engine asks: read-only GQL, bounded traversals and BM25 label
//! search. The index holds objects and links only (`adr/graph-documents.md` §2): claims, sources, notes and reviews
//! are the document's own to answer through [`caudra_graph::Timeline`]. The `.cgraph` file stays
//! the only record, so an index is built from a [`Document`], patched as the document changes, and
//! thrown away after any error. [`GrafeoIndex`] is the one implementation, on Grafeo.

mod adapter;
mod encode;
mod error;
mod naming;
mod traverse;

use std::time::Duration;

use caudra_graph::{Diff, Document, Fields, Record};

pub use adapter::GrafeoIndex;
pub use error::IndexError;
pub use naming::OBJECT_LABEL;

pub const MAX_DEPTH: usize = 2;
pub const MAX_HOPS: usize = 4;
pub const QUERY_TIMEOUT: Duration = Duration::from_secs(2);
pub const QUERY_ROW_CAP: usize = 200;
pub const QUERY_BYTE_CAP: usize = 256 * 1024;
/// The most paths a route search counts. Past it, its counts are floors.
pub const ROUTE_COUNT_CAP: usize = 10_000;

/// What an index answers. Reads take `&self`; nothing but [`GraphIndex::apply`] changes it.
pub trait GraphIndex {
    fn build(document: &Document) -> Result<Self, IndexError>
    where
        Self: Sized;

    /// Brings the index to `next`, the document after `changes`. An error leaves the index
    /// unusable: build it again from the file.
    fn apply(&mut self, next: &Document, changes: &[Change<'_>]) -> Result<Applied, IndexError>;

    fn query(&self, query: &Query) -> Result<QueryOutput, IndexError>;

    fn neighbors(&self, request: &Neighbors<'_>) -> Result<Page<Hop>, IndexError>;

    /// The shortest paths within `max_hops`, every parallel link making a path of its own.
    fn paths(&self, request: &Paths<'_>) -> Result<Page<Vec<Step>>, IndexError>;

    /// Every path within `max_hops` that visits no object twice, shortest first, every parallel
    /// link making a path of its own.
    fn routes(&self, request: &Paths<'_>) -> Result<Routes, IndexError>;

    /// Objects whose label, aliases or identifiers match `text`, best first.
    fn search(&self, text: &str, limit: usize) -> Result<Page<Hit>, IndexError>;
}

/// One record a patch wrote or removed.
#[derive(Clone, Copy, Debug)]
pub enum Change<'a> {
    Upsert(&'a Record),
    Remove(&'a str),
}

impl<'a> Change<'a> {
    /// The changes that take a diff's old document to its new one.
    pub fn from_diff(diff: &Diff<'a>) -> Vec<Self> {
        diff.records()
            .iter()
            .map(|change| match &change.new {
                Some(version) => Self::Upsert(version.record),
                None => Self::Remove(change.id),
            })
            .collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Applied {
    Incremental,
    /// The schema's names changed, so every object and link was loaded again.
    Rebuilt,
}

/// A read-only GQL statement and its bounds.
#[derive(Clone, Debug)]
pub struct Query<'a> {
    pub gql: &'a str,
    pub params: Fields,
    pub timeout: Duration,
    pub max_rows: usize,
    pub max_bytes: usize,
}

impl<'a> Query<'a> {
    pub fn new(gql: &'a str) -> Self {
        Self {
            gql,
            params: Fields::new(),
            timeout: QUERY_TIMEOUT,
            max_rows: QUERY_ROW_CAP,
            max_bytes: QUERY_BYTE_CAP,
        }
    }
}

/// A statement's answer. `rows` is the JSON array of the rows that fit, each an array of cells in
/// column order, never more than the query's `max_bytes`.
#[derive(Clone, Debug, PartialEq)]
pub struct QueryOutput {
    pub columns: Vec<String>,
    pub rows: String,
    pub returned: usize,
    /// Every row the statement produced, returned or not.
    pub row_count: usize,
    pub truncated: bool,
    pub elapsed_ms: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Out,
    In,
    Both,
}

/// Which way a step crossed its link: `Out` from the link's `from` to its `to`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Way {
    Out,
    In,
}

/// One link crossed, from object `start` to object `end`. A self-loop has `start == end`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Step {
    pub start: String,
    pub link: String,
    pub link_type: String,
    pub way: Way,
    pub end: String,
}

/// A link reached from `origin` at `depth`, which is 1 for the origin's own links.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hop {
    pub origin: String,
    pub depth: usize,
    pub step: Step,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub id: String,
    pub score: f64,
}

/// The first `limit` paths a route search found, and how many it counted of each length. `exact`
/// is false once it stopped counting at [`ROUTE_COUNT_CAP`].
#[derive(Clone, Debug, PartialEq)]
pub struct Routes {
    pub page: Page<Vec<Step>>,
    pub lengths: Vec<Length>,
    pub exact: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Length {
    pub hops: usize,
    pub total: usize,
}

/// At most `limit` items of `total`.
#[derive(Clone, Debug, PartialEq)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub total: usize,
    pub truncated: bool,
}

impl<T> Page<T> {
    fn of(mut items: Vec<T>, limit: usize) -> Self {
        let total = items.len();
        items.truncate(limit);
        Self::counted(items, total)
    }

    fn counted(items: Vec<T>, total: usize) -> Self {
        let truncated = items.len() < total;
        Self {
            items,
            total,
            truncated,
        }
    }
}

/// Which links a traversal may cross: those of the `via` link types (any when empty) that
/// `active` keeps, so a temporal view applies before anything is counted.
#[derive(Clone, Copy)]
pub struct Filter<'a> {
    pub direction: Direction,
    pub via: &'a [String],
    pub active: Option<&'a dyn Fn(&str) -> bool>,
}

impl Filter<'_> {
    pub fn any(direction: Direction) -> Self {
        Self {
            direction,
            via: &[],
            active: None,
        }
    }
}

#[derive(Clone, Copy)]
pub struct Neighbors<'a> {
    pub ids: &'a [String],
    pub filter: Filter<'a>,
    pub depth: usize,
    pub limit: usize,
}

#[derive(Clone, Copy)]
pub struct Paths<'a> {
    pub from: &'a str,
    pub to: &'a str,
    pub filter: Filter<'a>,
    pub max_hops: usize,
    pub limit: usize,
}
