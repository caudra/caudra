#[path = "../../syntax-runtime/src/abi.rs"]
pub mod abi;
#[allow(unsafe_code)]
mod allocator;
#[allow(unsafe_code)]
mod exports;
mod grammars;

use std::cell::RefCell;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::hash::{BuildHasherDefault, Hasher};
use std::num::NonZeroU16;

use tree_sitter::{
    CaptureQuantifier, InputEdit, Node, Parser, Point as TsPoint, Query, QueryCapture, QueryCursor,
    QueryErrorKind as TsQueryErrorKind, QueryPredicateArg, Range as TsRange, StreamingIterator,
    Tree,
};

use abi::{
    Capture, DecodeError, Edit, Grammar, LanguageInfo, Limit, MAX_CAPTURES, MAX_HANDLES,
    MAX_INPUT_BYTES, MAX_NODES, MAX_QUERY_BYTES, NODE_ERROR, NODE_EXTRA, NODE_HAS_CHANGES,
    NODE_HAS_ERROR, NODE_MISSING, NODE_NAMED, NONE, Navigation, NodeRow, Override, Pattern, Point,
    Predicate, PredicateArg, Property, Quantifier, QueryError, QueryErrorKind, QueryInfo,
    QueryRange, Rows, SYMBOL_NAMED, SYMBOL_SUPERTYPE, SYMBOL_VISIBLE, Status, Symbol, begin_rows,
    children, decode_parse_input, encode_parse, end_rows, navigate,
};

/// A keep flag of `1` asks [`Guest::parse`] to keep the tree for edits, queries and S-expressions.
const KEEP: u32 = 1;
/// rustc-hash's multiplier and rotation. Node ids are guest addresses, so SipHash's flooding
/// resistance buys nothing and costs a hash per node on every parse.
const ID_HASH_MULTIPLIER: u64 = 0xf135_7aea_2e62_a9c5;
const ID_HASH_ROTATION: u32 = 26;

/// Flat node indexes by `Node::id`.
type Indexes = HashMap<usize, u32, BuildHasherDefault<IdHasher>>;

thread_local! {
    static GUEST: RefCell<Guest> = RefCell::default();
}

fn with<R>(operation: impl FnOnce(&mut Guest) -> R) -> R {
    GUEST.with_borrow_mut(operation)
}

/// Runs one status-returning export: output starts empty and stays empty on failure, except for
/// the error a query compilation reports.
fn call(operation: impl FnOnce(&mut Guest) -> Result<(), Status>) -> u32 {
    with(|guest| {
        guest.output.clear();
        let status = operation(guest).err().unwrap_or(Status::Ok);
        if !matches!(status, Status::Ok | Status::QueryError) {
            guest.output.clear();
        }
        status.code()
    })
}

fn wire(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(NONE)
}

fn address(pointer: *const u8) -> u32 {
    wire(pointer.addr())
}

fn point(point: TsPoint) -> Point {
    Point {
        row: wire(point.row),
        column: wire(point.column),
    }
}

fn ts_point(point: Point) -> TsPoint {
    TsPoint::new(point.row as usize, point.column as usize)
}

fn grammar(id: u32) -> Result<Grammar, Status> {
    Grammar::from_u32(id).ok_or(Status::UnknownGrammar)
}

struct SyntaxTree {
    grammar: Grammar,
    tree: Tree,
    source: Vec<u8>,
    /// `Node::id` to flat index, until the tree is edited.
    indexes: Option<Indexes>,
}

struct CompiledQuery {
    grammar: Grammar,
    query: Query,
}

/// Values by nonzero handle, reusing freed slots.
struct Slab<T> {
    entries: Vec<Option<T>>,
    free: Vec<usize>,
}

impl<T> Default for Slab<T> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            free: Vec::new(),
        }
    }
}

impl<T> Slab<T> {
    fn insert(&mut self, value: T) -> Result<u32, Status> {
        let index = match self.free.pop() {
            Some(index) => index,
            None if self.entries.len() < MAX_HANDLES as usize => {
                self.entries.push(None);
                self.entries.len() - 1
            }
            None => return Err(Status::TooManyHandles),
        };
        if let Some(slot) = self.entries.get_mut(index) {
            *slot = Some(value);
        }
        Ok(wire(index + 1))
    }

    fn index(handle: u32) -> Option<usize> {
        (handle as usize).checked_sub(1)
    }

    fn get(&self, handle: u32) -> Option<&T> {
        self.entries.get(Self::index(handle)?)?.as_ref()
    }

    fn get_mut(&mut self, handle: u32) -> Option<&mut T> {
        self.entries.get_mut(Self::index(handle)?)?.as_mut()
    }

    fn remove(&mut self, handle: u32) -> Option<T> {
        let index = Self::index(handle)?;
        let value = self.entries.get_mut(index)?.take()?;
        self.free.push(index);
        Some(value)
    }
}

/// Hashes a `Node::id`, an address in the guest, with one multiplication.
#[derive(Default)]
struct IdHasher(u64);

impl Hasher for IdHasher {
    fn finish(&self) -> u64 {
        self.0.rotate_left(ID_HASH_ROTATION)
    }

    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.write_u64(u64::from(byte));
        }
    }

    fn write_u64(&mut self, value: u64) {
        self.0 = self.0.wrapping_add(value).wrapping_mul(ID_HASH_MULTIPLIER);
    }

    fn write_usize(&mut self, value: usize) {
        self.write_u64(value as u64);
    }
}

#[derive(Clone, Copy)]
enum QueryKind {
    Matches,
    Captures,
}

#[derive(Default)]
struct Guest {
    input: Vec<u8>,
    output: Vec<u8>,
    parsers: HashMap<Grammar, Parser>,
    trees: Slab<SyntaxTree>,
    queries: Slab<CompiledQuery>,
}

impl Guest {
    fn reserve_input(&mut self, len: u32) -> u32 {
        if len > MAX_INPUT_BYTES {
            return 0;
        }
        self.input.clear();
        self.input.resize(len as usize, 0);
        address(self.input.as_ptr())
    }

    fn language_info(&mut self, grammar_id: u32) -> Result<(), Status> {
        let language = grammars::language(grammar(grammar_id)?);
        let symbols = (0..language.node_kind_count())
            .map(|id| {
                let id = u16::try_from(id).map_err(|_| Status::OutputLimit)?;
                let name = language.node_kind_for_id(id).unwrap_or_default();
                let named = language.node_kind_is_named(id);
                let flags = [
                    (named, SYMBOL_NAMED),
                    (language.node_kind_is_visible(id), SYMBOL_VISIBLE),
                    (language.node_kind_is_supertype(id), SYMBOL_SUPERTYPE),
                ]
                .into_iter()
                .filter(|&(set, _)| set)
                .fold(0, |flags, (_, flag)| flags | flag);
                Ok(Symbol {
                    name: name.to_owned(),
                    flags,
                    named_lookup: language.id_for_node_kind(name, true),
                    anonymous_lookup: language.id_for_node_kind(name, false),
                })
            })
            .collect::<Result<Vec<_>, Status>>()?;
        let fields = (1..=language.field_count())
            .map(|id| {
                let id = u16::try_from(id).map_err(|_| Status::OutputLimit)?;
                Ok(language
                    .field_name_for_id(id)
                    .unwrap_or_default()
                    .to_owned())
            })
            .collect::<Result<Vec<_>, Status>>()?;
        let info = LanguageInfo {
            abi_version: wire(language.abi_version()),
            symbols,
            fields,
        };
        if !info.within_limits() {
            return Err(Status::OutputLimit);
        }
        info.encode(&mut self.output);
        Ok(())
    }

    fn parse(
        &mut self,
        grammar_id: u32,
        old_tree: u32,
        range_count: u32,
        field_count: u32,
        max_nodes: u32,
        keep: u32,
    ) -> Result<(), Status> {
        let grammar = grammar(grammar_id)?;
        let (ranges, fields, source) = decode_parse_input(&self.input, range_count, field_count)
            .map_err(|error| match error {
                DecodeError::Limit(Limit::Source) => Status::SourceTooLarge,
                _ => Status::InvalidInput,
            })?;
        let old = match old_tree {
            0 => None,
            handle => {
                let old = self.trees.get(handle).ok_or(Status::UnknownTree)?;
                if old.grammar != grammar {
                    return Err(Status::GrammarMismatch);
                }
                Some(&old.tree)
            }
        };
        let parser = match self.parsers.entry(grammar) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let mut parser = Parser::new();
                parser
                    .set_language(&grammars::language(grammar))
                    .map_err(|_| Status::LanguageRejected)?;
                entry.insert(parser)
            }
        };
        let ranges: Vec<TsRange> = ranges
            .iter()
            .map(|range| TsRange {
                start_byte: range.start_byte as usize,
                end_byte: range.end_byte as usize,
                start_point: ts_point(range.start),
                end_point: ts_point(range.end),
            })
            .collect();
        parser
            .set_included_ranges(&ranges)
            .map_err(|_| Status::InvalidRanges)?;
        let Some(tree) = parser.parse(source, old) else {
            parser.reset();
            return Err(Status::ParseFailed);
        };
        let node_count = tree.root_node().descendant_count();
        if node_count > max_nodes.min(MAX_NODES) as usize {
            return Err(Status::TooManyNodes);
        }
        let table = Table::flatten(&tree, node_count);
        let grammar_fields =
            u16::try_from(tree.language().field_count()).map_err(|_| Status::OutputLimit)?;
        let overrides = table.overrides(grammar_fields, fields);
        let Table {
            rows,
            nodes,
            indexes,
        } = table;
        drop(nodes);
        let handle = if keep == KEEP {
            let source = source.to_vec();
            self.trees.insert(SyntaxTree {
                grammar,
                tree,
                source,
                indexes: Some(indexes),
            })?
        } else {
            0
        };
        encode_parse(&mut self.output, handle, &rows, &overrides);
        Ok(())
    }

    fn edit(&mut self, handle: u32, edit: &Edit) -> Result<(), Status> {
        let entry = self.trees.get_mut(handle).ok_or(Status::UnknownTree)?;
        if !edit.is_ordered() {
            return Err(Status::InvalidEdit);
        }
        entry.tree.edit(&InputEdit {
            start_byte: edit.start_byte as usize,
            old_end_byte: edit.old_end_byte as usize,
            new_end_byte: edit.new_end_byte as usize,
            start_position: ts_point(edit.start),
            old_end_position: ts_point(edit.old_end),
            new_end_position: ts_point(edit.new_end),
        });
        entry.indexes = None;
        Ok(())
    }

    fn sexp(&mut self, handle: u32, node: u32) -> Result<(), Status> {
        let entry = self.trees.get(handle).ok_or(Status::UnknownTree)?;
        let indexes = entry.indexes.as_ref().ok_or(Status::NotFlattened)?;
        if node as usize >= indexes.len() {
            return Err(Status::UnknownNode);
        }
        let mut cursor = entry.tree.walk();
        cursor.goto_descendant(node as usize);
        self.output
            .extend_from_slice(cursor.node().to_sexp().as_bytes());
        Ok(())
    }

    fn query_new(&mut self, grammar_id: u32) -> Result<(), Status> {
        let grammar = grammar(grammar_id)?;
        if self.input.len() > MAX_QUERY_BYTES as usize {
            return Err(Status::InvalidInput);
        }
        let source = std::str::from_utf8(&self.input).map_err(|_| Status::InvalidInput)?;
        let query = match Query::new(&grammars::language(grammar), source) {
            Ok(query) => query,
            Err(error) => {
                QueryError {
                    kind: query_error_kind(&error.kind),
                    row: wire(error.row),
                    column: wire(error.column),
                    offset: wire(error.offset),
                    message: error.message,
                }
                .encode(&mut self.output);
                return Err(Status::QueryError);
            }
        };
        let mut info = QueryInfo {
            query: 0,
            capture_names: query
                .capture_names()
                .iter()
                .map(|&name| name.to_owned())
                .collect(),
            patterns: (0..query.pattern_count())
                .map(|index| pattern(&query, index))
                .collect(),
        };
        if !info.within_limits() {
            return Err(Status::OutputLimit);
        }
        info.query = self.queries.insert(CompiledQuery { grammar, query })?;
        info.encode(&mut self.output);
        Ok(())
    }

    fn disable_pattern(&mut self, handle: u32, pattern: u32) -> Result<(), Status> {
        let entry = self.queries.get_mut(handle).ok_or(Status::UnknownQuery)?;
        if pattern as usize >= entry.query.pattern_count() {
            return Err(Status::UnknownPattern);
        }
        entry.query.disable_pattern(pattern as usize);
        Ok(())
    }

    fn run_query(
        &mut self,
        kind: QueryKind,
        tree: u32,
        query: u32,
        node: u32,
        range: &QueryRange,
        max_captures: u32,
    ) -> Result<(), Status> {
        let entry = self.trees.get(tree).ok_or(Status::UnknownTree)?;
        let compiled = self.queries.get(query).ok_or(Status::UnknownQuery)?;
        if compiled.grammar != entry.grammar {
            return Err(Status::GrammarMismatch);
        }
        let indexes = entry.indexes.as_ref().ok_or(Status::NotFlattened)?;
        if node as usize >= indexes.len() {
            return Err(Status::UnknownNode);
        }
        if !range.is_ordered() {
            return Err(Status::InvalidInput);
        }
        let mut tree_cursor = entry.tree.walk();
        tree_cursor.goto_descendant(node as usize);
        let target = tree_cursor.node();
        let mut cursor = QueryCursor::new();
        cursor.set_byte_range(range.bytes.start as usize..range.bytes.end as usize);
        cursor.set_point_range(ts_point(range.points.start)..ts_point(range.points.end));
        let text = entry.source.as_slice();
        let rows = begin_rows(&mut self.output);
        let mut output = QueryOutput {
            out: &mut self.output,
            indexes,
            budget: max_captures.min(MAX_CAPTURES) as usize,
            rows,
            captures: Vec::new(),
        };
        match kind {
            QueryKind::Matches => {
                let mut matches = cursor.matches(&compiled.query, target, text);
                while let Some(found) = matches.next() {
                    output.push(None, found.id(), found.pattern_index, found.captures())?;
                }
            }
            QueryKind::Captures => {
                let mut captures = cursor.captures(&compiled.query, target, text);
                while let Some((found, position)) = captures.next() {
                    let position = Some(*position);
                    output.push(position, found.id(), found.pattern_index, found.captures())?;
                }
            }
        }
        output.finish();
        Ok(())
    }

    fn drop_tree(&mut self, handle: u32) -> Result<(), Status> {
        self.trees
            .remove(handle)
            .map(drop)
            .ok_or(Status::UnknownTree)
    }

    fn drop_query(&mut self, handle: u32) -> Result<(), Status> {
        self.queries
            .remove(handle)
            .map(drop)
            .ok_or(Status::UnknownQuery)
    }
}

/// A tree as the rows a `TreeCursor` visits in pre-order, with each row's native node.
struct Table<'tree> {
    rows: Vec<NodeRow>,
    nodes: Vec<Node<'tree>>,
    indexes: Indexes,
}

impl<'tree> Table<'tree> {
    fn flatten(tree: &'tree Tree, count: usize) -> Self {
        let mut table = Self {
            rows: Vec::with_capacity(count),
            nodes: Vec::with_capacity(count),
            indexes: Indexes::with_capacity_and_hasher(count, BuildHasherDefault::default()),
        };
        let mut cursor = tree.walk();
        let mut parents: Vec<(u32, Option<u32>)> = Vec::new();
        loop {
            let node = cursor.node();
            let index = wire(table.rows.len());
            let parent = match parents.last_mut() {
                Some((parent, last_child)) => {
                    if let Some(row) = last_child
                        .replace(index)
                        .and_then(|previous| table.rows.get_mut(previous as usize))
                    {
                        row.next_sibling = index;
                    }
                    *parent
                }
                None => NONE,
            };
            table.indexes.insert(node.id(), index);
            table.nodes.push(node);
            let child_count = node.child_count();
            let flags = [
                (node.is_named(), NODE_NAMED),
                (node.is_error(), NODE_ERROR),
                (node.is_missing(), NODE_MISSING),
                (node.is_extra(), NODE_EXTRA),
                (node.has_error(), NODE_HAS_ERROR),
                (node.has_changes(), NODE_HAS_CHANGES),
            ]
            .into_iter()
            .filter(|&(set, _)| set)
            .fold(0, |flags, (_, flag)| flags | flag);
            table.rows.push(NodeRow {
                kind: node.kind_id(),
                flags,
                field: cursor.field_id().map_or(0, NonZeroU16::get),
                parent,
                first_child: if child_count > 0 { index + 1 } else { NONE },
                next_sibling: NONE,
                child_count,
                start_byte: wire(node.start_byte()),
                end_byte: wire(node.end_byte()),
                start: point(node.start_position()),
                end: point(node.end_position()),
            });
            if cursor.goto_first_child() {
                parents.push((index, None));
                continue;
            }
            while !cursor.goto_next_sibling() {
                if !cursor.goto_parent() {
                    return table;
                }
                parents.pop();
            }
        }
    }

    fn index(&self, node: Option<Node<'tree>>) -> Option<u32> {
        match node {
            Some(node) => self.indexes.get(&node.id()).copied(),
            None => Some(NONE),
        }
    }

    /// Native answers that differ from the table's rules. Field lookups are checked for each of
    /// `fields`, or every field of the grammar when `None`, on every node with children, since a
    /// field inherited through a child that aliases a hidden rule finds a node below that child,
    /// which no child reports; native tree-sitter answers a field its node's production lacks
    /// without looking at the children. Sibling calls are checked only among children where
    /// native tree-sitter's position-based walk can differ from the sibling chain: next to a
    /// zero-width child, or an anonymous child holding named nodes, which named lookups descend
    /// into.
    fn overrides(&self, field_count: u16, fields: Option<Vec<u16>>) -> Vec<Override> {
        let rows = self.rows.as_slice();
        let checked = match fields {
            Some(mut fields) => {
                fields.retain(|&field| field <= field_count);
                fields.sort_unstable();
                fields.dedup();
                fields
            }
            None => (1..=field_count).collect(),
        };
        let mut overrides = Vec::new();
        let mut first_in_field = vec![NONE; usize::from(field_count) + 1];
        let mut filled = Vec::new();
        for ((node, native), row) in (0..).zip(&self.nodes).zip(rows) {
            if row.child_count == 0 {
                continue;
            }
            for child in children(rows, node) {
                let field = rows.get(child as usize).map_or(0, |child| child.field);
                if let Some(first) = first_in_field.get_mut(usize::from(field))
                    && field != 0
                    && *first == NONE
                {
                    *first = child;
                    filled.push(field);
                }
            }
            for &field in &checked {
                let table = first_in_field
                    .get(usize::from(field))
                    .copied()
                    .unwrap_or(NONE);
                if let Some(target) = self.index(native.child_by_field_id(field))
                    && target != table
                {
                    overrides.push(Override {
                        node,
                        navigation: Navigation::ChildByField,
                        field,
                        target,
                    });
                }
            }
            for field in filled.drain(..) {
                if let Some(first) = first_in_field.get_mut(usize::from(field)) {
                    *first = NONE;
                }
            }
            if children(rows, node).any(|child| self.irregular(child)) {
                for child in children(rows, node) {
                    self.sibling_overrides(child, &mut overrides);
                }
            }
        }
        overrides.sort_unstable_by_key(Override::key);
        overrides
    }

    fn irregular(&self, node: u32) -> bool {
        let rows = self.rows.as_slice();
        rows.get(node as usize).is_some_and(|row| {
            row.start_byte == row.end_byte
                || (!row.is(NODE_NAMED)
                    && children(rows, node).any(|child| {
                        rows.get(child as usize)
                            .is_some_and(|row| row.is(NODE_NAMED))
                    }))
        })
    }

    fn sibling_overrides(&self, node: u32, overrides: &mut Vec<Override>) {
        let Some(native) = self.nodes.get(node as usize) else {
            return;
        };
        for navigation in Navigation::SIBLINGS {
            let answer = match navigation {
                Navigation::NextSibling => native.next_sibling(),
                Navigation::PrevSibling => native.prev_sibling(),
                Navigation::NextNamedSibling => native.next_named_sibling(),
                Navigation::PrevNamedSibling => native.prev_named_sibling(),
                Navigation::ChildByField => continue,
            };
            if let Some(target) = self.index(answer)
                && target != navigate(&self.rows, node, navigation, 0)
            {
                overrides.push(Override {
                    node,
                    navigation,
                    field: 0,
                    target,
                });
            }
        }
    }
}

/// Query results as rows of flat node indexes, failing past the caller's capture budget.
struct QueryOutput<'a> {
    out: &'a mut Vec<u8>,
    indexes: &'a Indexes,
    budget: usize,
    rows: Rows,
    captures: Vec<Capture>,
}

impl QueryOutput<'_> {
    fn push(
        &mut self,
        position: Option<usize>,
        id: u32,
        pattern: usize,
        found: &[QueryCapture<'_>],
    ) -> Result<(), Status> {
        self.captures.clear();
        for capture in found {
            let node = *self
                .indexes
                .get(&capture.node.id())
                .ok_or(Status::UnknownNode)?;
            self.captures.push(Capture {
                index: capture.index,
                node,
            });
        }
        self.budget = self
            .budget
            .checked_sub(self.captures.len())
            .ok_or(Status::OutputLimit)?;
        if self.rows.count() >= MAX_CAPTURES {
            return Err(Status::OutputLimit);
        }
        let pattern = wire(pattern);
        match position {
            Some(position) => {
                let position = wire(position);
                self.rows
                    .push_capture(self.out, position, id, pattern, &self.captures);
            }
            None => self.rows.push_match(self.out, id, pattern, &self.captures),
        }
        Ok(())
    }

    fn finish(self) {
        end_rows(self.out, self.rows);
    }
}

fn pattern(query: &Query, index: usize) -> Pattern {
    Pattern {
        start_byte: wire(query.start_byte_for_pattern(index)),
        quantifiers: query
            .capture_quantifiers(index)
            .iter()
            .map(|quantifier| match quantifier {
                CaptureQuantifier::Zero => Quantifier::Zero,
                CaptureQuantifier::ZeroOrOne => Quantifier::ZeroOrOne,
                CaptureQuantifier::ZeroOrMore => Quantifier::ZeroOrMore,
                CaptureQuantifier::One => Quantifier::One,
                CaptureQuantifier::OneOrMore => Quantifier::OneOrMore,
            })
            .collect(),
        properties: query
            .property_settings(index)
            .iter()
            .map(|property| Property {
                key: property.key.to_string(),
                value: property.value.as_deref().map(str::to_owned),
                capture: property.capture_id.map(wire),
            })
            .collect(),
        predicates: query
            .general_predicates(index)
            .iter()
            .map(|predicate| Predicate {
                operator: predicate.operator.to_string(),
                args: predicate
                    .args
                    .iter()
                    .map(|arg| match arg {
                        QueryPredicateArg::Capture(index) => PredicateArg::Capture(*index),
                        QueryPredicateArg::String(text) => PredicateArg::String(text.to_string()),
                    })
                    .collect(),
            })
            .collect(),
    }
}

fn query_error_kind(kind: &TsQueryErrorKind) -> QueryErrorKind {
    match kind {
        TsQueryErrorKind::Syntax => QueryErrorKind::Syntax,
        TsQueryErrorKind::NodeType => QueryErrorKind::NodeType,
        TsQueryErrorKind::Field => QueryErrorKind::Field,
        TsQueryErrorKind::Capture => QueryErrorKind::Capture,
        TsQueryErrorKind::Predicate => QueryErrorKind::Predicate,
        TsQueryErrorKind::Structure => QueryErrorKind::Structure,
        TsQueryErrorKind::Language => QueryErrorKind::Language,
    }
}
