//! A parsed tree as the validated node table the guest returned, with tree-sitter's `Node` and
//! `TreeCursor` methods over it, so migrating a caller is mostly a change of types.

use std::fmt;
use std::hash::{Hash, Hasher};
use std::num::NonZeroU16;
use std::ops::Range as StdRange;
use std::ptr;
use std::str::{self, Utf8Error};
use std::sync::Arc;

use crate::abi::{
    self, Grammar, LanguageInfo, NODE_ERROR, NODE_EXTRA, NODE_HAS_CHANGES, NODE_HAS_ERROR,
    NODE_MISSING, NODE_NAMED, NONE, Navigation, NodeRow, Override, ParseOutput, SYMBOL_NAMED,
    SYMBOL_SUPERTYPE, SYMBOL_VISIBLE,
};

/// tree-sitter's `Point`: a row and a byte column.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Point {
    pub row: usize,
    pub column: usize,
}

impl Point {
    #[must_use]
    pub const fn new(row: usize, column: usize) -> Self {
        Self { row, column }
    }

    fn wire(point: abi::Point) -> Self {
        Self::new(point.row as usize, point.column as usize)
    }
}

pub(crate) fn wire_usize(value: usize) -> Option<u32> {
    u32::try_from(value).ok()
}

pub(crate) fn wire_point(point: Point) -> Option<abi::Point> {
    Some(abi::Point {
        row: wire_usize(point.row)?,
        column: wire_usize(point.column)?,
    })
}

pub(crate) fn wire_range(range: &Range) -> Option<abi::Range> {
    Some(abi::Range {
        start_byte: wire_usize(range.start_byte)?,
        end_byte: wire_usize(range.end_byte)?,
        start: wire_point(range.start_point)?,
        end: wire_point(range.end_point)?,
    })
}

/// tree-sitter's `Range`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Range {
    pub start_byte: usize,
    pub end_byte: usize,
    pub start_point: Point,
    pub end_point: Point,
}

/// tree-sitter's `InputEdit`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InputEdit {
    pub start_byte: usize,
    pub old_end_byte: usize,
    pub new_end_byte: usize,
    pub start_position: Point,
    pub old_end_position: Point,
    pub new_end_position: Point,
}

/// A grammar's symbols and fields as the guest reported them, with tree-sitter's `Language`
/// lookups. Cloning shares them.
#[derive(Debug, Clone)]
pub struct Language {
    grammar: Grammar,
    info: Arc<LanguageInfo>,
}

impl Language {
    pub(crate) fn new(grammar: Grammar, info: LanguageInfo) -> Self {
        Self {
            grammar,
            info: Arc::new(info),
        }
    }

    #[must_use]
    pub fn grammar(&self) -> Grammar {
        self.grammar
    }

    pub(crate) fn info(&self) -> &LanguageInfo {
        &self.info
    }

    #[must_use]
    pub fn abi_version(&self) -> usize {
        self.info.abi_version as usize
    }

    #[must_use]
    pub fn node_kind_count(&self) -> usize {
        self.info.symbols.len()
    }

    #[must_use]
    pub fn node_kind_for_id(&self, id: u16) -> Option<&str> {
        self.info.kind(id)
    }

    #[must_use]
    pub fn node_kind_is_named(&self, id: u16) -> bool {
        self.symbol_flag(id, SYMBOL_NAMED)
    }

    #[must_use]
    pub fn node_kind_is_visible(&self, id: u16) -> bool {
        self.symbol_flag(id, SYMBOL_VISIBLE)
    }

    #[must_use]
    pub fn node_kind_is_supertype(&self, id: u16) -> bool {
        self.symbol_flag(id, SYMBOL_SUPERTYPE)
    }

    fn symbol_flag(&self, id: u16, flag: u32) -> bool {
        self.info.flags(id) & flag != 0
    }

    #[must_use]
    pub fn id_for_node_kind(&self, kind: &str, named: bool) -> u16 {
        self.info.id_for_node_kind(kind, named)
    }

    #[must_use]
    pub fn field_count(&self) -> usize {
        self.info.fields.len()
    }

    #[must_use]
    pub fn field_name_for_id(&self, field_id: u16) -> Option<&str> {
        self.info.field_name(field_id)
    }

    #[must_use]
    pub fn field_id_for_name(&self, field_name: impl AsRef<[u8]>) -> Option<NonZeroU16> {
        let name = str::from_utf8(field_name.as_ref()).ok()?;
        self.info.field_id(name).and_then(NonZeroU16::new)
    }
}

/// A parse result: every node a `TreeCursor` visits, in pre-order, checked by the decoder to form
/// one tree over the source it was parsed from.
pub struct SyntaxTree {
    language: Language,
    rows: Vec<NodeRow>,
    overrides: Vec<Override>,
    /// The field ids, sorted, whose lookups the guest checked, or `None` for every field.
    fields: Option<Vec<u16>>,
}

impl SyntaxTree {
    pub(crate) fn new(language: Language, output: ParseOutput, fields: Option<Vec<u16>>) -> Self {
        Self {
            language,
            rows: output.rows,
            overrides: output.overrides,
            fields,
        }
    }

    /// Flags a lookup of a field the tree was parsed without, which can miss native
    /// tree-sitter's answer.
    fn check_field(&self, field: u16) {
        let checked = self
            .fields
            .as_ref()
            .is_none_or(|fields| fields.binary_search(&field).is_ok());
        debug_assert!(
            checked,
            "field {field} of {} is not in the ParseOptions::fields this tree was parsed with",
            self.language.grammar.name()
        );
        if !checked {
            tracing::error!(
                grammar = self.language.grammar.name(),
                field = self.language.field_name_for_id(field),
                "a syntax tree was asked for a field it was parsed without"
            );
        }
    }

    pub(crate) fn rows(&self) -> &[NodeRow] {
        &self.rows
    }

    #[must_use]
    pub fn root_node(&self) -> Node<'_> {
        Node {
            tree: self,
            index: 0,
        }
    }

    #[must_use]
    pub fn walk(&self) -> TreeCursor<'_> {
        self.root_node().walk()
    }

    #[must_use]
    pub fn language(&self) -> &Language {
        &self.language
    }

    #[must_use]
    pub fn grammar(&self) -> Grammar {
        self.language.grammar
    }

    #[must_use]
    pub fn node_count(&self) -> usize {
        self.rows.len()
    }

    /// The node at a pre-order index, which is also its [`Node::id`].
    #[must_use]
    pub fn node(&self, index: usize) -> Option<Node<'_>> {
        let index = u32::try_from(index).ok()?;
        self.node_at(index)
    }

    fn node_at(&self, index: u32) -> Option<Node<'_>> {
        ((index as usize) < self.rows.len()).then_some(Node { tree: self, index })
    }

    fn row(&self, index: u32) -> &NodeRow {
        &self.rows[index as usize]
    }

    fn navigate(&self, node: u32, navigation: Navigation, field: u16) -> Option<Node<'_>> {
        let key = (node, navigation, field);
        let target = match self
            .overrides
            .binary_search_by(|entry| entry.key().cmp(&key))
        {
            Ok(found) => self.overrides[found].target,
            Err(_) => abi::navigate(&self.rows, node, navigation, field),
        };
        (target != NONE).then(|| self.node_at(target)).flatten()
    }
}

impl fmt::Debug for SyntaxTree {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SyntaxTree")
            .field("grammar", &self.language.grammar)
            .field("nodes", &self.rows.len())
            .finish()
    }
}

/// tree-sitter's `Node`, over a [`SyntaxTree`]'s table. Indexes into a validated table, so every
/// method is total.
#[derive(Clone, Copy)]
pub struct Node<'tree> {
    tree: &'tree SyntaxTree,
    index: u32,
}

impl<'tree> Node<'tree> {
    fn row(&self) -> &'tree NodeRow {
        self.tree.row(self.index)
    }

    fn at(&self, index: u32) -> Option<Self> {
        (index != NONE).then(|| self.tree.node_at(index)).flatten()
    }

    fn children_indexes(&self) -> impl Iterator<Item = u32> + use<'tree> {
        abi::children(&self.tree.rows, self.index)
    }

    /// The node's pre-order index in its tree, unique among its tree's nodes.
    #[must_use]
    pub fn id(&self) -> usize {
        self.index as usize
    }

    #[must_use]
    pub fn tree(&self) -> &'tree SyntaxTree {
        self.tree
    }

    #[must_use]
    pub fn kind(&self) -> &'tree str {
        self.tree
            .language
            .info()
            .kind(self.row().kind)
            .unwrap_or_default()
    }

    #[must_use]
    pub fn kind_id(&self) -> u16 {
        self.row().kind
    }

    #[must_use]
    pub fn is_named(&self) -> bool {
        self.row().is(NODE_NAMED)
    }

    #[must_use]
    pub fn is_error(&self) -> bool {
        self.row().is(NODE_ERROR)
    }

    #[must_use]
    pub fn is_missing(&self) -> bool {
        self.row().is(NODE_MISSING)
    }

    #[must_use]
    pub fn is_extra(&self) -> bool {
        self.row().is(NODE_EXTRA)
    }

    #[must_use]
    pub fn has_error(&self) -> bool {
        self.row().is(NODE_HAS_ERROR)
    }

    #[must_use]
    pub fn has_changes(&self) -> bool {
        self.row().is(NODE_HAS_CHANGES)
    }

    #[must_use]
    pub fn start_byte(&self) -> usize {
        self.row().start_byte as usize
    }

    #[must_use]
    pub fn end_byte(&self) -> usize {
        self.row().end_byte as usize
    }

    #[must_use]
    pub fn byte_range(&self) -> StdRange<usize> {
        self.row().bytes()
    }

    #[must_use]
    pub fn start_position(&self) -> Point {
        Point::wire(self.row().start)
    }

    #[must_use]
    pub fn end_position(&self) -> Point {
        Point::wire(self.row().end)
    }

    #[must_use]
    pub fn range(&self) -> Range {
        Range {
            start_byte: self.start_byte(),
            end_byte: self.end_byte(),
            start_point: self.start_position(),
            end_point: self.end_position(),
        }
    }

    pub fn utf8_text<'source>(&self, source: &'source [u8]) -> Result<&'source str, Utf8Error> {
        str::from_utf8(source.get(self.byte_range()).unwrap_or_default())
    }

    #[must_use]
    pub fn parent(&self) -> Option<Self> {
        self.at(self.row().parent)
    }

    #[must_use]
    pub fn child_count(&self) -> u32 {
        self.row().child_count
    }

    #[must_use]
    pub fn child(&self, i: u32) -> Option<Self> {
        self.children_indexes()
            .nth(i as usize)
            .and_then(|index| self.at(index))
    }

    /// Counts the named children, as tree-sitter does, without descending into anonymous ones.
    #[must_use]
    pub fn named_child_count(&self) -> usize {
        self.children_indexes()
            .filter(|&index| self.tree.row(index).is(NODE_NAMED))
            .count()
    }

    /// tree-sitter's walk, which descends into an anonymous child that holds named nodes as if
    /// they were this node's own, though [`Self::named_child_count`] does not count them.
    #[must_use]
    pub fn named_child(&self, i: u32) -> Option<Self> {
        let mut parent = *self;
        let mut wanted = i as usize;
        'descend: loop {
            let mut index = 0;
            for child in parent.children_indexes().filter_map(|child| self.at(child)) {
                if child.is_named() {
                    if index == wanted {
                        return Some(child);
                    }
                    index += 1;
                } else {
                    let grandchildren = child.named_child_count();
                    if wanted - index < grandchildren {
                        parent = child;
                        wanted -= index;
                        continue 'descend;
                    }
                    index += grandchildren;
                }
            }
            return None;
        }
    }

    pub fn children(&self, cursor: &mut TreeCursor<'tree>) -> Children<'tree> {
        cursor.reset(*self);
        Children::new(*self, false, self.child_count() as usize)
    }

    pub fn named_children(&self, cursor: &mut TreeCursor<'tree>) -> Children<'tree> {
        cursor.reset(*self);
        Children::new(*self, true, self.named_child_count())
    }

    #[must_use]
    pub fn child_by_field_id(&self, field_id: u16) -> Option<Self> {
        if field_id == 0 {
            return None;
        }
        self.tree.check_field(field_id);
        self.tree
            .navigate(self.index, Navigation::ChildByField, field_id)
    }

    #[must_use]
    pub fn child_by_field_name(&self, field_name: impl AsRef<[u8]>) -> Option<Self> {
        let field = self.tree.language.field_id_for_name(field_name)?;
        self.child_by_field_id(field.get())
    }

    pub fn children_by_field_id(
        &self,
        field_id: NonZeroU16,
        cursor: &mut TreeCursor<'tree>,
    ) -> impl Iterator<Item = Self> + use<'tree> {
        self.children(cursor)
            .filter(move |child| child.row().field == field_id.get())
    }

    pub fn children_by_field_name(
        &self,
        field_name: &str,
        cursor: &mut TreeCursor<'tree>,
    ) -> impl Iterator<Item = Self> + use<'tree> {
        let field = self.tree.language.field_id_for_name(field_name);
        self.children(cursor)
            .filter(move |child| field.is_some_and(|field| child.row().field == field.get()))
    }

    #[must_use]
    pub fn field_name_for_child(&self, child_index: u32) -> Option<&'tree str> {
        let child = self.children_indexes().nth(child_index as usize)?;
        let row = self.tree.row(child);
        if row.is(NODE_EXTRA) {
            return None;
        }
        self.tree.language.info().field_name(row.field)
    }

    #[must_use]
    pub fn next_sibling(&self) -> Option<Self> {
        self.tree.navigate(self.index, Navigation::NextSibling, 0)
    }

    #[must_use]
    pub fn prev_sibling(&self) -> Option<Self> {
        self.tree.navigate(self.index, Navigation::PrevSibling, 0)
    }

    #[must_use]
    pub fn next_named_sibling(&self) -> Option<Self> {
        self.tree
            .navigate(self.index, Navigation::NextNamedSibling, 0)
    }

    #[must_use]
    pub fn prev_named_sibling(&self) -> Option<Self> {
        self.tree
            .navigate(self.index, Navigation::PrevNamedSibling, 0)
    }

    /// This node and every node below it.
    #[must_use]
    pub fn descendant_count(&self) -> usize {
        let mut node = self.index;
        loop {
            let row = self.tree.row(node);
            if row.next_sibling != NONE {
                return (row.next_sibling - self.index) as usize;
            }
            if row.parent == NONE {
                return self.tree.rows.len() - self.index as usize;
            }
            node = row.parent;
        }
    }

    /// tree-sitter's search by byte range for the child of this node that is `descendant` or
    /// holds it: the first child that is `descendant`, or that has children and reaches past its
    /// end, unless a child starting after it comes first. That can be a child that does not hold
    /// `descendant`, or `None` for this node itself.
    #[must_use]
    pub fn child_with_descendant(&self, descendant: Self) -> Option<Self> {
        if !ptr::eq(self.tree, descendant.tree) {
            return None;
        }
        let (start, end) = (descendant.start_byte(), descendant.end_byte());
        let empty = start == end;
        let reaches_past = |node: &Self| {
            if empty {
                node.end_byte() > end
            } else {
                node.end_byte() >= end
            }
        };
        // For an empty descendant, tree-sitter first searches inside a child that ends at or past
        // it, and judges the child itself only when that search finds nothing. `path` holds the
        // children being searched, outermost first, so the walk needs no recursion: a find at any
        // depth answers with the outermost.
        let mut path: Vec<Self> = Vec::new();
        let mut current = self.at(self.row().first_child);
        loop {
            let found = match current {
                Some(child) if child.start_byte() <= start => {
                    let has_children = child.child_count() > 0;
                    if child == descendant || (has_children && !empty && reaches_past(&child)) {
                        Some(child)
                    } else if has_children && empty && child.end_byte() >= end {
                        path.push(child);
                        current = child.at(child.row().first_child);
                        continue;
                    } else {
                        current = child.at(child.row().next_sibling);
                        continue;
                    }
                }
                _ => None,
            };
            if let Some(child) = found {
                return Some(path.first().copied().unwrap_or(child));
            }
            let searched = path.pop()?;
            if reaches_past(&searched) {
                return Some(path.first().copied().unwrap_or(searched));
            }
            current = searched.at(searched.row().next_sibling);
        }
    }

    #[must_use]
    pub fn descendant_for_byte_range(&self, start: usize, end: usize) -> Option<Self> {
        self.descendant_for(start..end, false, Self::byte_range)
    }

    #[must_use]
    pub fn named_descendant_for_byte_range(&self, start: usize, end: usize) -> Option<Self> {
        self.descendant_for(start..end, true, Self::byte_range)
    }

    #[must_use]
    pub fn descendant_for_point_range(&self, start: Point, end: Point) -> Option<Self> {
        self.descendant_for(start..end, false, Self::point_range)
    }

    #[must_use]
    pub fn named_descendant_for_point_range(&self, start: Point, end: Point) -> Option<Self> {
        self.descendant_for(start..end, true, Self::point_range)
    }

    fn point_range(&self) -> StdRange<Point> {
        self.start_position()..self.end_position()
    }

    /// tree-sitter's descent: into the first child reaching from the range's start to its end
    /// (an empty child may end at the start), keeping the deepest relevant node. tree-sitter walks
    /// hidden nodes too, which the table leaves out, so for an empty range where a hidden
    /// zero-width node or a hidden node ending there sits, it can answer another node touching
    /// the position: often an ancestor of this answer, sometimes a sibling.
    fn descendant_for<T: Ord + Copy>(
        &self,
        range: StdRange<T>,
        named: bool,
        bounds: fn(&Self) -> StdRange<T>,
    ) -> Option<Self> {
        if range.start > range.end {
            return None;
        }
        let mut node = *self;
        let mut found = *self;
        'descend: loop {
            for child in node.children_indexes().filter_map(|index| self.at(index)) {
                let span = bounds(&child);
                if span.end < range.end {
                    continue;
                }
                let empty = span.start == span.end;
                if if empty {
                    span.end < range.start
                } else {
                    span.end <= range.start
                } {
                    continue;
                }
                if range.start < span.start {
                    break;
                }
                node = child;
                if !named || child.is_named() {
                    found = child;
                }
                continue 'descend;
            }
            return Some(found);
        }
    }

    #[must_use]
    pub fn walk(&self) -> TreeCursor<'tree> {
        TreeCursor {
            tree: self.tree,
            root: self.index,
            current: self.index,
            depth: 0,
        }
    }
}

impl PartialEq for Node<'_> {
    fn eq(&self, other: &Self) -> bool {
        ptr::eq(self.tree, other.tree) && self.index == other.index
    }
}

impl Eq for Node<'_> {}

impl Hash for Node<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        ptr::hash(self.tree, state);
        self.index.hash(state);
    }
}

impl fmt::Debug for Node<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{{Node {} {:?} - {:?}}}",
            self.kind(),
            self.start_position(),
            self.end_position()
        )
    }
}

/// A node's children, or its named children, in order.
#[derive(Clone)]
pub struct Children<'tree> {
    tree: &'tree SyntaxTree,
    next: u32,
    remaining: usize,
    named: bool,
}

impl<'tree> Children<'tree> {
    fn new(parent: Node<'tree>, named: bool, count: usize) -> Self {
        Self {
            tree: parent.tree,
            next: parent.row().first_child,
            remaining: count,
            named,
        }
    }
}

impl<'tree> Iterator for Children<'tree> {
    type Item = Node<'tree>;

    fn next(&mut self) -> Option<Self::Item> {
        while self.remaining > 0 {
            let node = self.tree.node_at(self.next)?;
            self.next = node.row().next_sibling;
            if !self.named || node.is_named() {
                self.remaining -= 1;
                return Some(node);
            }
        }
        None
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl ExactSizeIterator for Children<'_> {}

/// tree-sitter's `TreeCursor`, rooted at the node it was made from or last reset to.
#[derive(Clone)]
pub struct TreeCursor<'tree> {
    tree: &'tree SyntaxTree,
    root: u32,
    current: u32,
    depth: u32,
}

impl<'tree> TreeCursor<'tree> {
    #[must_use]
    pub fn node(&self) -> Node<'tree> {
        Node {
            tree: self.tree,
            index: self.current,
        }
    }

    /// The field the current node fills in its parent; `None` at the cursor's root.
    #[must_use]
    pub fn field_id(&self) -> Option<NonZeroU16> {
        if self.current == self.root {
            return None;
        }
        NonZeroU16::new(self.tree.row(self.current).field)
    }

    #[must_use]
    pub fn field_name(&self) -> Option<&'tree str> {
        let field = self.field_id()?;
        self.tree.language.info().field_name(field.get())
    }

    #[must_use]
    pub fn depth(&self) -> u32 {
        self.depth
    }

    pub fn goto_first_child(&mut self) -> bool {
        let first = self.tree.row(self.current).first_child;
        if first == NONE {
            return false;
        }
        self.current = first;
        self.depth += 1;
        true
    }

    pub fn goto_next_sibling(&mut self) -> bool {
        if self.current == self.root {
            return false;
        }
        let next = self.tree.row(self.current).next_sibling;
        if next == NONE {
            return false;
        }
        self.current = next;
        true
    }

    pub fn goto_parent(&mut self) -> bool {
        if self.current == self.root {
            return false;
        }
        self.current = self.tree.row(self.current).parent;
        self.depth -= 1;
        true
    }

    pub fn reset(&mut self, node: Node<'tree>) {
        *self = node.walk();
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{Language, SyntaxTree};
    use crate::abi::{self, Grammar, LanguageInfo, NONE, NodeRow, ParseOutput};

    /// Nested past any native stack a recursive walk could use.
    const DEEP_NESTING: u32 = 200_000;

    /// A tree from `(parent, start_byte, end_byte)` in pre-order, sibling links derived.
    fn tree(nodes: &[(u32, u32, u32)]) -> SyntaxTree {
        let mut rows: Vec<NodeRow> = nodes
            .iter()
            .map(|&(parent, start_byte, end_byte)| NodeRow {
                kind: 0,
                flags: 0,
                field: 0,
                parent,
                first_child: NONE,
                next_sibling: NONE,
                child_count: 0,
                start_byte,
                end_byte,
                start: abi::Point::default(),
                end: abi::Point::default(),
            })
            .collect();
        let mut last_child: Vec<u32> = vec![NONE; rows.len()];
        for index in 1..rows.len() {
            let parent = rows[index].parent as usize;
            let index = index as u32;
            match last_child[parent] {
                NONE => rows[parent].first_child = index,
                previous => rows[previous as usize].next_sibling = index,
            }
            last_child[parent] = index;
            rows[parent].child_count += 1;
        }
        let info = LanguageInfo {
            abi_version: 15,
            symbols: Vec::new(),
            fields: Vec::new(),
        };
        SyntaxTree::new(
            Language::new(Grammar::Json, info),
            ParseOutput {
                tree: 0,
                rows,
                overrides: Vec::new(),
            },
            None,
        )
    }

    #[test]
    fn child_with_descendant_walks_any_depth_of_zero_width_nesting() {
        let mut nodes = vec![(NONE, 0, 1)];
        nodes.extend((0..DEEP_NESTING).map(|parent| (parent, 0, 1)));
        nodes.push((DEEP_NESTING, 1, 1));
        let tree = tree(&nodes);
        let root = tree.root_node();
        let deepest = tree.node(nodes.len() - 1).expect("the empty leaf");
        assert_eq!(root.child_with_descendant(deepest), tree.node(1));
    }

    // root [0,2): a [0,1) holding a1 [0,1), then b [1,2) holding the empty e [1,1) and f [1,2).
    #[test_case(4, Some(3); "empty_descendant_after_a_fruitless_search")]
    #[test_case(5, Some(3); "the_child_reaching_its_end")]
    #[test_case(2, Some(1); "inside_the_first_child")]
    #[test_case(0, None; "the_node_itself")]
    fn child_with_descendant_matches_tree_sitter(descendant: usize, expected: Option<usize>) {
        let tree = tree(&[
            (NONE, 0, 2),
            (0, 0, 1),
            (1, 0, 1),
            (0, 1, 2),
            (3, 1, 1),
            (3, 1, 2),
        ]);
        let descendant = tree.node(descendant).expect("a node of the tree");
        assert_eq!(
            tree.root_node().child_with_descendant(descendant),
            expected.and_then(|index| tree.node(index))
        );
    }
}
