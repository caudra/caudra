//! Queries compiled in the guest, once per instance, and their results as nodes of a tree.

use std::ops::Range as StdRange;
use std::sync::Arc;
use std::time::Instant;

use crate::abi::{
    self, Grammar, Limits, MAX_CAPTURES, Match, Predicate, Property, Quantifier, QueryInfo,
    QueryRange, Status,
};
use crate::error::SyntaxError;
use crate::instance::{Call, ParseRequest, QueryKey, QueryKind, QueryRows};
use crate::memo::Work;
use crate::runtime::{Cancel, ParseOptions, Placement, SyntaxRuntime, call};
use crate::tree::{Node, Point, SyntaxTree, wire_point, wire_usize};

/// A query compiled against one grammar. Each instance compiles it again on first use, from the
/// same source, with the same patterns disabled.
#[derive(Debug, Clone)]
pub struct Query {
    key: QueryKey,
    info: Arc<QueryInfo>,
}

impl Query {
    pub(crate) fn key(&self) -> &QueryKey {
        &self.key
    }

    pub(crate) fn info(&self) -> &QueryInfo {
        &self.info
    }

    #[must_use]
    pub fn grammar(&self) -> Grammar {
        self.key.grammar
    }

    #[must_use]
    pub fn source(&self) -> &str {
        &self.key.source
    }

    #[must_use]
    pub fn capture_names(&self) -> &[String] {
        &self.info.capture_names
    }

    #[must_use]
    pub fn capture_index_for_name(&self, name: &str) -> Option<u32> {
        let index = self
            .info
            .capture_names
            .iter()
            .position(|capture| capture == name)?;
        u32::try_from(index).ok()
    }

    #[must_use]
    pub fn pattern_count(&self) -> usize {
        self.info.patterns.len()
    }

    #[must_use]
    pub fn start_byte_for_pattern(&self, pattern_index: usize) -> Option<usize> {
        self.info
            .patterns
            .get(pattern_index)
            .map(|pattern| pattern.start_byte as usize)
    }

    #[must_use]
    pub fn capture_quantifiers(&self, pattern_index: usize) -> &[Quantifier] {
        self.info
            .patterns
            .get(pattern_index)
            .map_or(&[], |pattern| &pattern.quantifiers)
    }

    #[must_use]
    pub fn property_settings(&self, pattern_index: usize) -> &[Property] {
        self.info
            .patterns
            .get(pattern_index)
            .map_or(&[], |pattern| &pattern.properties)
    }

    #[must_use]
    pub fn general_predicates(&self, pattern_index: usize) -> &[Predicate] {
        self.info
            .patterns
            .get(pattern_index)
            .map_or(&[], |pattern| &pattern.predicates)
    }

    pub fn disable_pattern(&mut self, pattern_index: usize) {
        let Ok(pattern) = u32::try_from(pattern_index) else {
            return;
        };
        if pattern_index < self.pattern_count()
            && let Err(position) = self.key.disabled.binary_search(&pattern)
        {
            self.key.disabled.insert(position, pattern);
        }
    }
}

/// Where a query runs and how much it may return: tree-sitter's `QueryCursor` settings.
#[derive(Debug, Clone)]
pub struct QueryOptions {
    pub byte_range: Option<StdRange<usize>>,
    pub point_range: Option<StdRange<Point>>,
    /// Captures in total across every match; more fails the call.
    pub max_captures: u32,
    pub deadline: Option<Instant>,
    pub cancel: Option<Cancel>,
}

impl Default for QueryOptions {
    fn default() -> Self {
        Self {
            byte_range: None,
            point_range: None,
            max_captures: MAX_CAPTURES,
            deadline: None,
            cancel: None,
        }
    }
}

impl QueryOptions {
    pub(crate) fn call(&self) -> Call {
        call(self.deadline, self.cancel.clone())
    }

    pub(crate) fn limits(&self) -> Limits {
        Limits {
            max_captures: self.max_captures,
            ..Limits::MAX
        }
    }

    pub(crate) fn range(&self) -> QueryRange {
        let wire = |value: usize| wire_usize(value).unwrap_or(u32::MAX);
        let point = |point: Point| wire_point(point).unwrap_or(abi::Point::MAX);
        QueryRange {
            bytes: self
                .byte_range
                .as_ref()
                .map_or(QueryRange::ALL.bytes, |range| {
                    wire(range.start)..wire(range.end)
                }),
            points: self
                .point_range
                .as_ref()
                .map_or(QueryRange::ALL.points, |range| {
                    point(range.start)..point(range.end)
                }),
        }
    }
}

/// tree-sitter's `QueryCapture`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueryCapture<'tree> {
    pub node: Node<'tree>,
    /// Index into [`Query::capture_names`].
    pub index: u32,
}

/// tree-sitter's `QueryMatch`, with its captures resolved to nodes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryMatch<'tree> {
    pub pattern_index: usize,
    id: u32,
    captures: Vec<QueryCapture<'tree>>,
}

impl<'tree> QueryMatch<'tree> {
    /// `matched` was validated against `tree`'s node count, so every capture resolves.
    pub(crate) fn resolve(tree: &'tree SyntaxTree, matched: &Match) -> Self {
        Self {
            id: matched.id,
            pattern_index: matched.pattern as usize,
            captures: matched
                .captures
                .iter()
                .filter_map(|capture| {
                    Some(QueryCapture {
                        node: tree.node(capture.node as usize)?,
                        index: capture.index,
                    })
                })
                .collect(),
        }
    }

    #[must_use]
    pub fn id(&self) -> u32 {
        self.id
    }

    #[must_use]
    pub fn captures(&self) -> &[QueryCapture<'tree>] {
        &self.captures
    }

    pub fn nodes_for_capture_index(&self, index: u32) -> impl Iterator<Item = Node<'tree>> + '_ {
        self.captures
            .iter()
            .filter(move |capture| capture.index == index)
            .map(|capture| capture.node)
    }
}

/// A tree and one query's matches over all of it, from [`SyntaxRuntime::parse_with_matches`].
#[derive(Debug)]
pub struct QueryMatches {
    tree: SyntaxTree,
    matches: Vec<Match>,
}

impl QueryMatches {
    #[must_use]
    pub fn tree(&self) -> &SyntaxTree {
        &self.tree
    }

    #[must_use]
    pub fn into_tree(self) -> SyntaxTree {
        self.tree
    }

    pub fn matches(&self) -> impl ExactSizeIterator<Item = QueryMatch<'_>> + '_ {
        self.matches
            .iter()
            .map(|matched| QueryMatch::resolve(&self.tree, matched))
    }
}

impl SyntaxRuntime {
    /// Compiles `source` against `grammar`, reporting tree-sitter's error when it does not
    /// compile.
    pub fn query(&self, grammar: Grammar, source: &str) -> Result<Query, SyntaxError> {
        let key = QueryKey {
            grammar,
            source: Arc::from(source),
            disabled: Vec::new(),
        };
        let bounds = call(None, None);
        let mut lease = self.lease(Placement::Any, &bounds)?;
        let (_, info) = lease.guarded(&bounds, |instance| instance.query(&key))?;
        Ok(Query { key, info })
    }

    /// Parses `source` and runs `query` over the whole tree in one instance, keeping nothing in
    /// the guest. Both options' deadlines and cancellations bound the whole call.
    pub fn parse_with_matches(
        &self,
        source: &[u8],
        options: &ParseOptions,
        query: &Query,
        query_options: &QueryOptions,
    ) -> Result<QueryMatches, SyntaxError> {
        let grammar = query.grammar();
        let bounds = options.call().and(query_options.call());
        let language = self.language_within(grammar, &bounds)?;
        let ranges = options.wire_ranges(source)?;
        let fields = options.field_ids(&language);
        let range = query_options.range();
        let limits = query_options.limits();
        self.guard(grammar, source, Work::Query(query.key()), || {
            let mut lease = self.lease(Placement::Passing, &bounds)?;
            let request = ParseRequest {
                language: &language,
                source,
                ranges: &ranges,
                limits: &options.limits,
                fields: fields.as_deref(),
            };
            let (output, rows) = lease.guarded(&bounds, |instance| {
                let (handle, _) = instance.query(query.key())?;
                let output = instance.parse(&request, 0, true)?;
                let rows = match instance.run_query(
                    QueryKind::Matches,
                    output.tree,
                    handle,
                    query.info(),
                    0,
                    &range,
                    output.rows.len(),
                    &limits,
                ) {
                    Err(error) if error.poisons() => return Err(error),
                    rows => rows,
                };
                let dropped = instance.drop_tree(output.tree);
                let rows = rows?;
                dropped?;
                Ok((output, rows))
            })?;
            let QueryRows::Matches(matches) = rows else {
                return Err(SyntaxError::Refused(Status::InvalidInput));
            };
            Ok(QueryMatches {
                tree: SyntaxTree::new(language.clone(), output, fields.clone()),
                matches,
            })
        })
    }
}
