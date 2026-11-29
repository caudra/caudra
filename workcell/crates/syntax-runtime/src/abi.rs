//! Wire contract between the syntax guest (`workcell/crates/syntax-guest`) and its host runtime.
//!
//! The guest includes this file with `#[path]`, so both sides compile the same grammar ids,
//! status codes, limits and layouts. It has no dependencies and no `unsafe`: the guest writes with
//! the encoders, and the host reads with the decoders, which are total over arbitrary bytes.
//!
//! # Wire format
//!
//! Every number is a little-endian `u32`. A string is its byte length followed by that many UTF-8
//! bytes, unpadded. A point is `row, column`, the column counted in bytes. A range is
//! `start_byte, end_byte, start point, end point`. [`NONE`] marks an absent index.
//!
//! # Calling convention
//!
//! Input goes through one guest-owned buffer: the host calls [`export::INPUT_RESERVE`] with a
//! length, writes that many bytes at the address it returns, then makes the call that reads them.
//! Results go to one guest-owned output buffer that every call clears first. The host copies
//! [`export::OUTPUT_LEN`] bytes from [`export::OUTPUT_PTR`] before its next call.
//!
//! Every other export returns a [`Status`]. Output is empty unless the status is [`Status::Ok`],
//! or [`Status::QueryError`], whose output is a [`QueryError`]. Tree and query handles are
//! nonzero.
//!
//! Node indexes are positions in the table [`export::PARSE`] returns: every node a `TreeCursor`
//! visits, in pre-order, which is also tree-sitter's descendant index. Calls that take or return
//! node indexes need a tree that was not edited since it was parsed.
//!
//! # Navigation
//!
//! The table holds the tree a `TreeCursor` walks, and most of tree-sitter's `Node` navigation is a
//! rule over it: [`next_sibling`], [`prev_sibling`] and [`child_by_field`]. Native tree-sitter
//! answers some calls from the hidden nodes the table leaves out instead: sibling calls next to
//! zero-width nodes, and field lookups through hidden rules. For every node where the two differ,
//! the guest computes the native answer and sends it as an [`Override`].

use std::fmt;
use std::ops::Range as StdRange;

/// Raised when any layout or export changes; the host refuses a guest that reports another.
pub const VERSION: u32 = 4;

pub const NONE: u32 = u32::MAX;
/// [`export::PARSE`]'s `field_count` that checks every field of the grammar.
pub const ALL_FIELDS: u32 = u32::MAX;
/// tree-sitter's `ts_builtin_sym_error`, the kind id of every `ERROR` node.
pub const ERROR_SYMBOL: u16 = u16::MAX;
pub const ERROR_KIND: &str = "ERROR";
pub const ERROR_REPEAT_SYMBOL: u16 = u16::MAX - 1;
pub const ERROR_REPEAT_KIND: &str = "_ERROR";

pub const MAX_SOURCE_BYTES: u32 = 16 * 1024 * 1024;
pub const MAX_RANGES: u32 = 4096;
pub const MAX_QUERY_BYTES: u32 = 1024 * 1024;
pub const MAX_INPUT_BYTES: u32 =
    MAX_SOURCE_BYTES + MAX_RANGES * RANGE_BYTES + MAX_FIELDS * WORD as u32;
pub const MAX_NODES: u32 = 1 << 20;
pub const MAX_DEPTH: u32 = 1 << 16;
pub const MAX_CAPTURES: u32 = 1 << 20;
pub const MAX_HANDLES: u32 = 4096;
pub const MAX_SYMBOLS: u32 = u16::MAX as u32;
pub const MAX_FIELDS: u32 = u16::MAX as u32;
pub const MAX_STRING_BYTES: u32 = 64 * 1024;
pub const MAX_PATTERNS: u32 = 1 << 16;
pub const MAX_QUERY_CAPTURES: u32 = 4096;
pub const MAX_PREDICATES: u32 = 1024;
pub const MAX_PREDICATE_ARGS: u32 = 1024;
pub const MAX_PROPERTIES: u32 = 1024;

const WORD: usize = 4;
pub const RANGE_WORDS: u32 = 6;
pub const RANGE_BYTES: u32 = RANGE_WORDS * WORD as u32;
pub const NODE_WORDS: u32 = 13;
pub const NODE_BYTES: u32 = NODE_WORDS * WORD as u32;
pub const OVERRIDE_WORDS: u32 = 4;
pub const OVERRIDE_BYTES: u32 = OVERRIDE_WORDS * WORD as u32;
/// The tree handle, the row count and the override count.
const PARSE_HEADER_WORDS: usize = 3;
const CAPTURE_BYTES: usize = 2 * WORD;
const MATCH_HEADER_BYTES: usize = 3 * WORD;
const SYMBOL_MIN_BYTES: usize = 4 * WORD;
const PATTERN_MIN_BYTES: usize = 3 * WORD;
const STRING_MIN_BYTES: usize = WORD;

pub const NODE_NAMED: u32 = 1;
pub const NODE_ERROR: u32 = 1 << 1;
pub const NODE_MISSING: u32 = 1 << 2;
pub const NODE_EXTRA: u32 = 1 << 3;
pub const NODE_HAS_ERROR: u32 = 1 << 4;
pub const NODE_HAS_CHANGES: u32 = 1 << 5;
const NODE_FLAGS: u32 =
    NODE_NAMED | NODE_ERROR | NODE_MISSING | NODE_EXTRA | NODE_HAS_ERROR | NODE_HAS_CHANGES;

pub const SYMBOL_NAMED: u32 = 1;
pub const SYMBOL_VISIBLE: u32 = 1 << 1;
pub const SYMBOL_SUPERTYPE: u32 = 1 << 2;
const SYMBOL_FLAGS: u32 = SYMBOL_NAMED | SYMBOL_VISIBLE | SYMBOL_SUPERTYPE;

const ARG_CAPTURE: u32 = 0;
const ARG_STRING: u32 = 1;
const ABSENT: u32 = 0;
const PRESENT: u32 = 1;

/// Export names and signatures. Every parameter and result is an `i32` carrying a `u32`.
pub mod export {
    /// `() -> u32`: the guest's [`super::VERSION`].
    pub const ABI_VERSION: &str = "abi_version";
    /// `(len) -> ptr`: sizes the input buffer to `len` bytes and returns its address, or `0` when
    /// `len` exceeds [`super::MAX_INPUT_BYTES`]. Valid until the next reserve.
    pub const INPUT_RESERVE: &str = "input_reserve";
    /// `() -> ptr`: the address of the last call's output.
    pub const OUTPUT_PTR: &str = "output_ptr";
    /// `() -> len`: the byte length of the last call's output.
    pub const OUTPUT_LEN: &str = "output_len";
    /// `(grammar) -> status`, output [`super::LanguageInfo`].
    pub const LANGUAGE_INFO: &str = "language_info";
    /// `(grammar, old_tree, range_count, field_count, max_nodes, keep) -> status`, output what
    /// [`super::decode_parse`] reads: the tree handle, `0` unless `keep` is `1`, then the node
    /// table, then the [`super::Override`]s.
    ///
    /// Input is `range_count` ranges, then `field_count` field ids unless it is
    /// [`super::ALL_FIELDS`], then the source. No ranges parses the whole source. Field lookups
    /// get overrides for the listed fields only, or for every field under
    /// [`super::ALL_FIELDS`].
    /// `old_tree` is `0`, or an edited tree of the same grammar to reparse incrementally against;
    /// it stays alive. Fails with [`super::Status::TooManyNodes`] past `max_nodes` or
    /// [`super::MAX_NODES`].
    pub const PARSE: &str = "parse";
    /// `(tree, start_byte, old_end_byte, new_end_byte, start_row, start_column, old_end_row,
    /// old_end_column, new_end_row, new_end_column) -> status`: tree-sitter's `Tree::edit`.
    /// Its node indexes stay unusable until a parse against it returns a new tree.
    pub const EDIT: &str = "edit";
    /// `(tree, node) -> status`, output the node's S-expression as UTF-8 (`Node::to_sexp`).
    pub const SEXP: &str = "sexp";
    /// `(grammar) -> status`, input the query source, output [`super::QueryInfo`], or a
    /// [`super::QueryError`] with [`super::Status::QueryError`].
    pub const QUERY_NEW: &str = "query_new";
    /// `(query, pattern) -> status`: `Query::disable_pattern`.
    pub const QUERY_DISABLE_PATTERN: &str = "query_disable_pattern";
    /// `(tree, query, node, start_byte, end_byte, start_row, start_column, end_row, end_column,
    /// max_captures) -> status`, output the [`super::Match`] rows `QueryCursor::matches` yields
    /// under `node` within both ranges, text predicates applied. More than `max_captures`
    /// captures in total fails with [`super::Status::OutputLimit`].
    pub const MATCHES: &str = "matches";
    /// Same parameters as [`MATCHES`], output the [`super::CaptureEvent`] rows
    /// `QueryCursor::captures` yields.
    pub const CAPTURES: &str = "captures";
    /// `(tree) -> status`.
    pub const DROP_TREE: &str = "drop_tree";
    /// `(query) -> status`.
    pub const DROP_QUERY: &str = "drop_query";
    /// `() -> u32`: bytes the guest's allocator has handed out and not taken back, saturating.
    pub const HEAP_BYTES: &str = "heap_bytes";
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum Grammar {
    Astro = 0,
    Bash = 1,
    C = 2,
    CSharp = 3,
    Cmake = 4,
    Containerfile = 5,
    Cpp = 6,
    Css = 7,
    Cuda = 8,
    Dart = 9,
    Elixir = 10,
    Gleam = 11,
    Go = 12,
    Hcl = 13,
    Html = 14,
    Java = 15,
    JavaScript = 16,
    Json = 17,
    Kotlin = 18,
    Lua = 19,
    Make = 20,
    Markdown = 21,
    Nix = 22,
    ObjectiveC = 23,
    Php = 24,
    Proto = 25,
    Python = 26,
    Ruby = 27,
    Rust = 28,
    Scala = 29,
    Sql = 30,
    Starlark = 31,
    Swift = 32,
    TlaPlus = 33,
    Toml = 34,
    TypeScript = 35,
    Tsx = 36,
    Xml = 37,
    Yaml = 38,
    Zig = 39,
    Typst = 40,
}

impl Grammar {
    pub const ALL: [Self; 41] = [
        Self::Astro,
        Self::Bash,
        Self::C,
        Self::CSharp,
        Self::Cmake,
        Self::Containerfile,
        Self::Cpp,
        Self::Css,
        Self::Cuda,
        Self::Dart,
        Self::Elixir,
        Self::Gleam,
        Self::Go,
        Self::Hcl,
        Self::Html,
        Self::Java,
        Self::JavaScript,
        Self::Json,
        Self::Kotlin,
        Self::Lua,
        Self::Make,
        Self::Markdown,
        Self::Nix,
        Self::ObjectiveC,
        Self::Php,
        Self::Proto,
        Self::Python,
        Self::Ruby,
        Self::Rust,
        Self::Scala,
        Self::Sql,
        Self::Starlark,
        Self::Swift,
        Self::TlaPlus,
        Self::Toml,
        Self::TypeScript,
        Self::Tsx,
        Self::Xml,
        Self::Yaml,
        Self::Zig,
        Self::Typst,
    ];

    pub fn from_u32(id: u32) -> Option<Self> {
        Self::ALL.get(usize::try_from(id).ok()?).copied()
    }

    pub fn id(self) -> u32 {
        self as u32
    }

    /// The grammar crate's language constant this id stands for, as `crate::CONSTANT`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Astro => "astro",
            Self::Bash => "bash",
            Self::C => "c",
            Self::CSharp => "c_sharp",
            Self::Cmake => "cmake",
            Self::Containerfile => "containerfile",
            Self::Cpp => "cpp",
            Self::Css => "css",
            Self::Cuda => "cuda",
            Self::Dart => "dart",
            Self::Elixir => "elixir",
            Self::Gleam => "gleam",
            Self::Go => "go",
            Self::Hcl => "hcl",
            Self::Html => "html",
            Self::Java => "java",
            Self::JavaScript => "javascript",
            Self::Json => "json",
            Self::Kotlin => "kotlin",
            Self::Lua => "lua",
            Self::Make => "make",
            Self::Markdown => "markdown",
            Self::Nix => "nix",
            Self::ObjectiveC => "objc",
            Self::Php => "php",
            Self::Proto => "proto",
            Self::Python => "python",
            Self::Ruby => "ruby",
            Self::Rust => "rust",
            Self::Scala => "scala",
            Self::Sql => "sql",
            Self::Starlark => "starlark",
            Self::Swift => "swift",
            Self::TlaPlus => "tlaplus",
            Self::Toml => "toml",
            Self::TypeScript => "typescript",
            Self::Tsx => "tsx",
            Self::Xml => "xml",
            Self::Yaml => "yaml",
            Self::Zig => "zig",
            Self::Typst => "typst",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum Status {
    Ok = 0,
    UnknownGrammar = 1,
    /// tree-sitter refused the grammar, so its ABI is outside the runtime's range.
    LanguageRejected = 2,
    InvalidInput = 3,
    SourceTooLarge = 4,
    InvalidRanges = 5,
    TooManyNodes = 6,
    ParseFailed = 7,
    UnknownTree = 8,
    UnknownQuery = 9,
    UnknownNode = 10,
    UnknownPattern = 11,
    /// The tree was edited since its node indexes were handed out.
    NotFlattened = 12,
    GrammarMismatch = 13,
    InvalidEdit = 14,
    QueryError = 15,
    OutputLimit = 16,
    TooManyHandles = 17,
}

impl Status {
    const ALL: [Self; 18] = [
        Self::Ok,
        Self::UnknownGrammar,
        Self::LanguageRejected,
        Self::InvalidInput,
        Self::SourceTooLarge,
        Self::InvalidRanges,
        Self::TooManyNodes,
        Self::ParseFailed,
        Self::UnknownTree,
        Self::UnknownQuery,
        Self::UnknownNode,
        Self::UnknownPattern,
        Self::NotFlattened,
        Self::GrammarMismatch,
        Self::InvalidEdit,
        Self::QueryError,
        Self::OutputLimit,
        Self::TooManyHandles,
    ];

    pub fn from_u32(code: u32) -> Option<Self> {
        Self::ALL.get(usize::try_from(code).ok()?).copied()
    }

    pub fn code(self) -> u32 {
        self as u32
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Point {
    pub row: u32,
    pub column: u32,
}

impl Point {
    pub const MAX: Self = Self {
        row: u32::MAX,
        column: u32::MAX,
    };
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Range {
    pub start_byte: u32,
    pub end_byte: u32,
    pub start: Point,
    pub end: Point,
}

/// tree-sitter's `InputEdit`, in the order [`export::EDIT`] takes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edit {
    pub start_byte: u32,
    pub old_end_byte: u32,
    pub new_end_byte: u32,
    pub start: Point,
    pub old_end: Point,
    pub new_end: Point,
}

impl Edit {
    pub fn is_ordered(&self) -> bool {
        self.start_byte <= self.old_end_byte.min(self.new_end_byte)
            && self.start <= self.old_end.min(self.new_end)
    }

    /// The `edit` parameters after the tree handle.
    pub fn params(&self) -> [u32; 9] {
        [
            self.start_byte,
            self.old_end_byte,
            self.new_end_byte,
            self.start.row,
            self.start.column,
            self.old_end.row,
            self.old_end.column,
            self.new_end.row,
            self.new_end.column,
        ]
    }
}

/// Where a query runs: tree-sitter's `set_byte_range` and `set_point_range` together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryRange {
    pub bytes: StdRange<u32>,
    pub points: StdRange<Point>,
}

impl QueryRange {
    pub const ALL: Self = Self {
        bytes: 0..u32::MAX,
        points: Point { row: 0, column: 0 }..Point::MAX,
    };

    pub fn is_ordered(&self) -> bool {
        self.bytes.start <= self.bytes.end && self.points.start <= self.points.end
    }

    /// The `matches` and `captures` parameters between `node` and `max_captures`.
    pub fn params(&self) -> [u32; 6] {
        [
            self.bytes.start,
            self.bytes.end,
            self.points.start.row,
            self.points.start.column,
            self.points.end.row,
            self.points.end.column,
        ]
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Symbol {
    pub name: String,
    pub flags: u32,
    /// `Language::id_for_node_kind(name, true)`, so the host answers that lookup exactly.
    pub named_lookup: u16,
    /// `Language::id_for_node_kind(name, false)`.
    pub anonymous_lookup: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageInfo {
    pub abi_version: u32,
    /// Every id below `Language::node_kind_count`, aliases included.
    pub symbols: Vec<Symbol>,
    /// Field ids start at 1: `fields[0]` is field 1.
    pub fields: Vec<String>,
}

impl LanguageInfo {
    pub fn kind(&self, id: u16) -> Option<&str> {
        match id {
            ERROR_SYMBOL => Some(ERROR_KIND),
            ERROR_REPEAT_SYMBOL => Some(ERROR_REPEAT_KIND),
            _ => self
                .symbols
                .get(usize::from(id))
                .map(|symbol| symbol.name.as_str()),
        }
    }

    /// The `SYMBOL_*` flags of a symbol, including tree-sitter's two built-in error symbols.
    pub fn flags(&self, id: u16) -> u32 {
        match id {
            ERROR_SYMBOL => SYMBOL_NAMED | SYMBOL_VISIBLE,
            ERROR_REPEAT_SYMBOL => 0,
            _ => self
                .symbols
                .get(usize::from(id))
                .map_or(0, |symbol| symbol.flags),
        }
    }

    pub fn field_name(&self, id: u16) -> Option<&str> {
        let index = usize::from(id).checked_sub(1)?;
        self.fields.get(index).map(String::as_str)
    }

    pub fn field_id(&self, name: &str) -> Option<u16> {
        let index = self.fields.iter().position(|field| field == name)?;
        u16::try_from(index + 1).ok()
    }

    /// `Language::id_for_node_kind`, including the `strncmp` against `ERROR` it starts with for
    /// named kinds, which every prefix of `ERROR` passes.
    pub fn id_for_node_kind(&self, kind: &str, named: bool) -> u16 {
        if named && strncmp_error(kind) {
            return ERROR_SYMBOL;
        }
        self.symbols
            .iter()
            .find(|symbol| symbol.name == kind)
            .map_or(0, |symbol| {
                if named {
                    symbol.named_lookup
                } else {
                    symbol.anonymous_lookup
                }
            })
    }

    /// Whether [`decode_language_info`] accepts it.
    pub fn within_limits(&self) -> bool {
        self.symbols.len() <= MAX_SYMBOLS as usize
            && self.fields.len() <= MAX_FIELDS as usize
            && self.symbols.iter().all(|symbol| fits(&symbol.name))
            && self.fields.iter().all(|field| fits(field))
    }

    pub fn encode(&self, out: &mut Vec<u8>) {
        put(out, self.abi_version);
        put_len(out, self.symbols.len());
        for symbol in &self.symbols {
            put(out, symbol.flags);
            put(out, u32::from(symbol.named_lookup));
            put(out, u32::from(symbol.anonymous_lookup));
            put_str(out, &symbol.name);
        }
        put_len(out, self.fields.len());
        for field in &self.fields {
            put_str(out, field);
        }
    }
}

/// One row of the node table, in wire order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeRow {
    /// `Node::kind_id`: a symbol id, or [`ERROR_SYMBOL`].
    pub kind: u16,
    /// `NODE_*` bits.
    pub flags: u32,
    /// The field this node fills in its parent (`TreeCursor::field_id`), `0` for none.
    pub field: u16,
    pub parent: u32,
    pub first_child: u32,
    pub next_sibling: u32,
    pub child_count: u32,
    pub start_byte: u32,
    pub end_byte: u32,
    pub start: Point,
    pub end: Point,
}

impl NodeRow {
    pub fn is(&self, flag: u32) -> bool {
        self.flags & flag != 0
    }

    pub fn bytes(&self) -> StdRange<usize> {
        self.start_byte as usize..self.end_byte as usize
    }

    pub fn encode(&self, out: &mut Vec<u8>) {
        for word in [
            u32::from(self.kind),
            self.flags,
            u32::from(self.field),
            self.parent,
            self.first_child,
            self.next_sibling,
            self.child_count,
            self.start_byte,
            self.end_byte,
            self.start.row,
            self.start.column,
            self.end.row,
            self.end.column,
        ] {
            put(out, word);
        }
    }
}

/// Which `Node` method an [`Override`] answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u32)]
pub enum Navigation {
    NextSibling = 0,
    PrevSibling = 1,
    NextNamedSibling = 2,
    PrevNamedSibling = 3,
    /// `child_by_field_id`, for the override's field.
    ChildByField = 4,
}

impl Navigation {
    pub const SIBLINGS: [Self; 4] = [
        Self::NextSibling,
        Self::PrevSibling,
        Self::NextNamedSibling,
        Self::PrevNamedSibling,
    ];
    const ALL: [Self; 5] = [
        Self::NextSibling,
        Self::PrevSibling,
        Self::NextNamedSibling,
        Self::PrevNamedSibling,
        Self::ChildByField,
    ];

    pub fn from_u32(value: u32) -> Option<Self> {
        Self::ALL.get(usize::try_from(value).ok()?).copied()
    }
}

/// Native tree-sitter's answer for one node and method where the table's rule gives another.
/// Overrides are sorted by `node`, then `navigation`, then `field`, without duplicates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Override {
    pub node: u32,
    pub navigation: Navigation,
    /// The field id for [`Navigation::ChildByField`], else `0`.
    pub field: u16,
    /// The node index, or [`NONE`].
    pub target: u32,
}

impl Override {
    pub fn key(&self) -> (u32, Navigation, u16) {
        (self.node, self.navigation, self.field)
    }

    pub fn encode(&self, out: &mut Vec<u8>) {
        for word in [
            self.node,
            self.navigation as u32,
            u32::from(self.field),
            self.target,
        ] {
            put(out, word);
        }
    }
}

/// Writes [`export::PARSE`] output.
pub fn encode_parse(out: &mut Vec<u8>, tree: u32, rows: &[NodeRow], overrides: &[Override]) {
    out.reserve(
        PARSE_HEADER_WORDS * WORD
            + rows.len() * NODE_BYTES as usize
            + overrides.len() * OVERRIDE_BYTES as usize,
    );
    put(out, tree);
    put_len(out, rows.len());
    for row in rows {
        row.encode(out);
    }
    put_len(out, overrides.len());
    for entry in overrides {
        entry.encode(out);
    }
}

/// The children of `node`, first to last, along the table's sibling chain.
pub fn children(rows: &[NodeRow], node: u32) -> impl Iterator<Item = u32> + '_ {
    let first = rows.get(node as usize).map_or(NONE, |row| row.first_child);
    std::iter::successors((first != NONE).then_some(first), |&child| {
        rows.get(child as usize)
            .map(|row| row.next_sibling)
            .filter(|&next| next != NONE)
    })
}

fn named_or_any(rows: &[NodeRow], node: u32, named: bool) -> bool {
    !named
        || rows
            .get(node as usize)
            .is_some_and(|row| row.is(NODE_NAMED))
}

/// The table's rule for `Node::next_sibling` (`named` false) and `Node::next_named_sibling`.
pub fn next_sibling(rows: &[NodeRow], node: u32, named: bool) -> u32 {
    let next = |index: u32| {
        rows.get(index as usize)
            .map(|row| row.next_sibling)
            .filter(|&next| next != NONE)
    };
    std::iter::successors(next(node), |&sibling| next(sibling))
        .find(|&sibling| named_or_any(rows, sibling, named))
        .unwrap_or(NONE)
}

/// The table's rule for `Node::prev_sibling` (`named` false) and `Node::prev_named_sibling`.
pub fn prev_sibling(rows: &[NodeRow], node: u32, named: bool) -> u32 {
    let parent = rows.get(node as usize).map_or(NONE, |row| row.parent);
    children(rows, parent)
        .take_while(|&sibling| sibling != node)
        .filter(|&sibling| named_or_any(rows, sibling, named))
        .last()
        .unwrap_or(NONE)
}

/// The table's rule for `Node::child_by_field_id`: the first child the cursor reports in `field`.
pub fn child_by_field(rows: &[NodeRow], node: u32, field: u16) -> u32 {
    children(rows, node)
        .find(|&child| {
            rows.get(child as usize)
                .is_some_and(|row| row.field == field)
        })
        .unwrap_or(NONE)
}

/// The table's rule for `navigation` from `node`.
pub fn navigate(rows: &[NodeRow], node: u32, navigation: Navigation, field: u16) -> u32 {
    match navigation {
        Navigation::NextSibling => next_sibling(rows, node, false),
        Navigation::PrevSibling => prev_sibling(rows, node, false),
        Navigation::NextNamedSibling => next_sibling(rows, node, true),
        Navigation::PrevNamedSibling => prev_sibling(rows, node, true),
        Navigation::ChildByField => child_by_field(rows, node, field),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum Quantifier {
    Zero = 0,
    ZeroOrOne = 1,
    ZeroOrMore = 2,
    One = 3,
    OneOrMore = 4,
}

impl Quantifier {
    const ALL: [Self; 5] = [
        Self::Zero,
        Self::ZeroOrOne,
        Self::ZeroOrMore,
        Self::One,
        Self::OneOrMore,
    ];

    pub fn from_u32(value: u32) -> Option<Self> {
        Self::ALL.get(usize::try_from(value).ok()?).copied()
    }
}

/// A `#set!` property (`Query::property_settings`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Property {
    pub key: String,
    pub value: Option<String>,
    pub capture: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PredicateArg {
    Capture(u32),
    String(String),
}

/// A predicate tree-sitter leaves to the caller (`Query::general_predicates`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Predicate {
    pub operator: String,
    pub args: Vec<PredicateArg>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pattern {
    pub start_byte: u32,
    /// One per capture name: `Query::capture_quantifiers`.
    pub quantifiers: Vec<Quantifier>,
    pub properties: Vec<Property>,
    pub predicates: Vec<Predicate>,
}

impl Pattern {
    fn within_limits(&self) -> bool {
        self.properties.len() <= MAX_PROPERTIES as usize
            && self.predicates.len() <= MAX_PREDICATES as usize
            && self
                .properties
                .iter()
                .all(|property| fits(&property.key) && property.value.as_deref().is_none_or(fits))
            && self.predicates.iter().all(|predicate| {
                fits(&predicate.operator)
                    && predicate.args.len() <= MAX_PREDICATE_ARGS as usize
                    && predicate.args.iter().all(|arg| match arg {
                        PredicateArg::Capture(_) => true,
                        PredicateArg::String(text) => fits(text),
                    })
            })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryInfo {
    pub query: u32,
    pub capture_names: Vec<String>,
    pub patterns: Vec<Pattern>,
}

impl QueryInfo {
    /// Whether [`decode_query_info`] accepts it, given that tree-sitter compiled it.
    pub fn within_limits(&self) -> bool {
        self.capture_names.len() <= MAX_QUERY_CAPTURES as usize
            && self.patterns.len() <= MAX_PATTERNS as usize
            && self.capture_names.iter().all(|name| fits(name))
            && self.patterns.iter().all(Pattern::within_limits)
    }

    pub fn encode(&self, out: &mut Vec<u8>) {
        put(out, self.query);
        put_len(out, self.capture_names.len());
        for name in &self.capture_names {
            put_str(out, name);
        }
        put_len(out, self.patterns.len());
        for pattern in &self.patterns {
            put(out, pattern.start_byte);
            for &quantifier in &pattern.quantifiers {
                put(out, quantifier as u32);
            }
            put_len(out, pattern.properties.len());
            for property in &pattern.properties {
                put_str(out, &property.key);
                match &property.value {
                    Some(value) => {
                        put(out, PRESENT);
                        put_str(out, value);
                    }
                    None => put(out, ABSENT),
                }
                put(out, property.capture.unwrap_or(NONE));
            }
            put_len(out, pattern.predicates.len());
            for predicate in &pattern.predicates {
                put_str(out, &predicate.operator);
                put_len(out, predicate.args.len());
                for arg in &predicate.args {
                    match arg {
                        PredicateArg::Capture(index) => {
                            put(out, ARG_CAPTURE);
                            put(out, *index);
                        }
                        PredicateArg::String(text) => {
                            put(out, ARG_STRING);
                            put_str(out, text);
                        }
                    }
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum QueryErrorKind {
    Syntax = 0,
    NodeType = 1,
    Field = 2,
    Capture = 3,
    Predicate = 4,
    Structure = 5,
    Language = 6,
}

impl QueryErrorKind {
    const ALL: [Self; 7] = [
        Self::Syntax,
        Self::NodeType,
        Self::Field,
        Self::Capture,
        Self::Predicate,
        Self::Structure,
        Self::Language,
    ];

    pub fn from_u32(value: u32) -> Option<Self> {
        Self::ALL.get(usize::try_from(value).ok()?).copied()
    }
}

/// tree-sitter's `QueryError`, for the caller's error message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryError {
    pub kind: QueryErrorKind,
    pub row: u32,
    pub column: u32,
    pub offset: u32,
    pub message: String,
}

impl QueryError {
    pub fn encode(&self, out: &mut Vec<u8>) {
        put(out, self.kind as u32);
        put(out, self.row);
        put(out, self.column);
        put(out, self.offset);
        put_str(out, &self.message);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capture {
    /// Index into [`QueryInfo::capture_names`].
    pub index: u32,
    pub node: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
    /// `QueryMatch::id`, shared by the events [`export::CAPTURES`] yields for one match.
    pub id: u32,
    pub pattern: u32,
    pub captures: Vec<Capture>,
}

/// One item of `QueryCursor::captures`: the match, and which of its captures this event is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureEvent {
    pub position: u32,
    pub matched: Match,
}

/// Rows written between [`begin_rows`] and [`end_rows`].
pub struct Rows {
    start: usize,
    count: u32,
}

pub fn begin_rows(out: &mut Vec<u8>) -> Rows {
    let start = out.len();
    put(out, 0);
    Rows { start, count: 0 }
}

impl Rows {
    pub fn count(&self) -> u32 {
        self.count
    }

    pub fn push_match(&mut self, out: &mut Vec<u8>, id: u32, pattern: u32, captures: &[Capture]) {
        put(out, id);
        put(out, pattern);
        put_len(out, captures.len());
        for capture in captures {
            put(out, capture.index);
            put(out, capture.node);
        }
        self.count += 1;
    }

    pub fn push_capture(
        &mut self,
        out: &mut Vec<u8>,
        position: u32,
        id: u32,
        pattern: u32,
        captures: &[Capture],
    ) {
        put(out, position);
        self.push_match(out, id, pattern, captures);
    }
}

pub fn end_rows(out: &mut [u8], rows: Rows) {
    if let Some(slot) = out.get_mut(rows.start..rows.start + WORD) {
        slot.copy_from_slice(&rows.count.to_le_bytes());
    }
}

pub fn encode_ranges(ranges: &[Range], out: &mut Vec<u8>) {
    for range in ranges {
        for word in [
            range.start_byte,
            range.end_byte,
            range.start.row,
            range.start.column,
            range.end.row,
            range.end.column,
        ] {
            put(out, word);
        }
    }
}

/// Writes the field ids [`export::PARSE`] reads after the ranges.
pub fn encode_fields(fields: &[u16], out: &mut Vec<u8>) {
    for &field in fields {
        put(out, u32::from(field));
    }
}

/// [`export::PARSE`] input: its ranges, the fields whose lookups it checks (`None` for every
/// field), and the source.
pub type ParseInput<'a> = (Vec<Range>, Option<Vec<u16>>, &'a [u8]);

/// Splits [`export::PARSE`] input into its ranges, fields and source.
pub fn decode_parse_input(
    input: &[u8],
    range_count: u32,
    field_count: u32,
) -> Result<ParseInput<'_>, DecodeError> {
    if range_count > MAX_RANGES {
        return Err(DecodeError::Limit(Limit::Ranges));
    }
    let listed = (field_count != ALL_FIELDS).then_some(field_count);
    if listed.is_some_and(|count| count > MAX_FIELDS) {
        return Err(DecodeError::Limit(Limit::Fields));
    }
    let count = range_count as usize;
    let words = count * RANGE_WORDS as usize + listed.unwrap_or(0) as usize;
    if words * WORD > input.len() {
        return Err(DecodeError::Truncated);
    }
    let mut reader = Reader::new(input);
    let mut ranges = Vec::with_capacity(count);
    for _ in 0..count {
        ranges.push(Range {
            start_byte: reader.u32()?,
            end_byte: reader.u32()?,
            start: reader.point()?,
            end: reader.point()?,
        });
    }
    let fields = listed
        .map(|count| {
            (0..count)
                .map(|_| {
                    u16::try_from(reader.u32()?)
                        .ok()
                        .filter(|&field| field != 0)
                        .ok_or(DecodeError::Invalid(Violation::Field))
                })
                .collect::<Result<Vec<_>, _>>()
        })
        .transpose()?;
    let source = reader.rest();
    if source.len() > MAX_SOURCE_BYTES as usize {
        return Err(DecodeError::Limit(Limit::Source));
    }
    Ok((ranges, fields, source))
}

/// The host's bounds on one decoded result, clamped to the ABI's own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    pub max_nodes: u32,
    /// Ancestors above the deepest node; the root sits at depth 0.
    pub max_depth: u32,
    pub max_captures: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self::MAX
    }
}

impl Limits {
    pub const MAX: Self = Self {
        max_nodes: MAX_NODES,
        max_depth: MAX_DEPTH,
        max_captures: MAX_CAPTURES,
    };

    fn nodes(&self) -> u32 {
        self.max_nodes.min(MAX_NODES)
    }

    fn depth(&self) -> u32 {
        self.max_depth.min(MAX_DEPTH)
    }

    fn captures(&self) -> u32 {
        self.max_captures.min(MAX_CAPTURES)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Limit {
    Source,
    Ranges,
    Nodes,
    Depth,
    Captures,
    Symbols,
    Fields,
    String,
    Patterns,
    QueryCaptures,
    Properties,
    Predicates,
    PredicateArgs,
    Overrides,
}

/// A rule a structurally complete result broke.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Violation {
    TreeHandle,
    QueryHandle,
    EmptyTable,
    NodeCount,
    SymbolFlags,
    SymbolLookup,
    NodeFlags,
    Kind,
    ErrorFlag,
    Field,
    Root,
    PreOrder,
    FirstChild,
    NextSibling,
    ChildCount,
    ByteRange,
    CharBoundary,
    Nesting,
    SiblingOrder,
    Point,
    Quantifier,
    PatternStart,
    OptionTag,
    PropertyCapture,
    ArgumentTag,
    ArgumentCapture,
    QueryErrorKind,
    MatchPattern,
    MatchCapture,
    MatchNode,
    CapturePosition,
    OverrideNode,
    OverrideField,
    OverrideTarget,
    OverrideOrder,
    Navigation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeError {
    Truncated,
    TrailingBytes,
    InvalidUtf8,
    Limit(Limit),
    Invalid(Violation),
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => f.write_str("the syntax guest's output ends early"),
            Self::TrailingBytes => f.write_str("the syntax guest's output has trailing bytes"),
            Self::InvalidUtf8 => f.write_str("the syntax guest's output holds a non-UTF-8 string"),
            Self::Limit(limit) => {
                write!(f, "the syntax guest's output exceeds the {limit:?} limit")
            }
            Self::Invalid(violation) => {
                write!(f, "the syntax guest's output breaks the {violation:?} rule")
            }
        }
    }
}

impl std::error::Error for DecodeError {}

pub fn decode_language_info(bytes: &[u8]) -> Result<LanguageInfo, DecodeError> {
    let mut reader = Reader::new(bytes);
    let abi_version = reader.u32()?;
    let symbol_count = reader.count(MAX_SYMBOLS, Limit::Symbols, SYMBOL_MIN_BYTES)?;
    let mut symbols = Vec::with_capacity(symbol_count);
    for _ in 0..symbol_count {
        let flags = reader.u32()?;
        if flags & !SYMBOL_FLAGS != 0 {
            return Err(DecodeError::Invalid(Violation::SymbolFlags));
        }
        let mut lookup = || {
            let id = reader.u32()?;
            u16::try_from(id)
                .ok()
                .filter(|&id| usize::from(id) < symbol_count || id == ERROR_SYMBOL)
                .ok_or(DecodeError::Invalid(Violation::SymbolLookup))
        };
        let named_lookup = lookup()?;
        let anonymous_lookup = lookup()?;
        symbols.push(Symbol {
            name: reader.string()?,
            flags,
            named_lookup,
            anonymous_lookup,
        });
    }
    let field_count = reader.count(MAX_FIELDS, Limit::Fields, STRING_MIN_BYTES)?;
    let mut fields = Vec::with_capacity(field_count);
    for _ in 0..field_count {
        fields.push(reader.string()?);
    }
    reader.finish()?;
    Ok(LanguageInfo {
        abi_version,
        symbols,
        fields,
    })
}

/// [`export::PARSE`] output, validated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseOutput {
    /// `0` when the call did not keep the tree.
    pub tree: u32,
    pub rows: Vec<NodeRow>,
    pub overrides: Vec<Override>,
}

/// Reads [`export::PARSE`] output: the node table as [`decode_nodes`] checks it, then overrides
/// sorted without duplicates, each naming nodes of the table, a field of `language` exactly when
/// it answers [`Navigation::ChildByField`], and for that navigation a descendant of its node. A
/// sibling override names a node of the same parent, after its node for the next sibling and
/// before it for the previous, or a zero-width node on its edge. Native tree-sitter can answer
/// those in a cycle among missing nodes, so a caller following siblings bounds its walk.
pub fn decode_parse(
    bytes: &[u8],
    source: &[u8],
    language: &LanguageInfo,
    limits: &Limits,
) -> Result<ParseOutput, DecodeError> {
    let mut reader = Reader::new(bytes);
    let tree = reader.u32()?;
    let rows = read_nodes(&mut reader, source, language, limits)?;
    let limit = rows.len().saturating_mul(Navigation::ALL.len());
    let count = reader.count(
        u32::try_from(limit).unwrap_or(u32::MAX),
        Limit::Overrides,
        OVERRIDE_BYTES as usize,
    )?;
    let mut overrides: Vec<Override> = Vec::with_capacity(count);
    let mut subtree_ends = None;
    for _ in 0..count {
        let entry = reader.override_entry()?;
        check_override(&entry, &rows, language, &mut subtree_ends)?;
        if overrides
            .last()
            .is_some_and(|last| last.key() >= entry.key())
        {
            return Err(DecodeError::Invalid(Violation::OverrideOrder));
        }
        overrides.push(entry);
    }
    reader.finish()?;
    Ok(ParseOutput {
        tree,
        rows,
        overrides,
    })
}

/// `subtree_ends` is computed on the first field override and kept for the rest.
fn check_override(
    entry: &Override,
    rows: &[NodeRow],
    language: &LanguageInfo,
    subtree_ends: &mut Option<Vec<u32>>,
) -> Result<(), DecodeError> {
    let node = rows
        .get(entry.node as usize)
        .ok_or(DecodeError::Invalid(Violation::OverrideNode))?;
    let is_field = entry.navigation == Navigation::ChildByField;
    let field_valid = if is_field {
        entry.field != 0 && usize::from(entry.field) <= language.fields.len()
    } else {
        entry.field == 0
    };
    if !field_valid {
        return Err(DecodeError::Invalid(Violation::OverrideField));
    }
    if entry.target == NONE {
        return Ok(());
    }
    let target = rows
        .get(entry.target as usize)
        .ok_or(DecodeError::Invalid(Violation::OverrideTarget))?;
    // Native tree-sitter walks by position, so beside zero-width siblings it can answer one on the
    // node's own edge from the other side of the node.
    let empty_at = |offset: u32| target.start_byte == offset && target.end_byte == offset;
    let valid = match entry.navigation {
        Navigation::NextSibling | Navigation::NextNamedSibling => {
            target.parent == node.parent && (entry.target > entry.node || empty_at(node.end_byte))
        }
        Navigation::PrevSibling | Navigation::PrevNamedSibling => {
            target.parent == node.parent && (entry.target < entry.node || empty_at(node.start_byte))
        }
        Navigation::ChildByField => {
            let ends = subtree_ends.get_or_insert_with(|| subtree_ends_of(rows));
            entry.target > entry.node && entry.target < ends[entry.node as usize]
        }
    };
    if !valid {
        return Err(DecodeError::Invalid(Violation::OverrideTarget));
    }
    Ok(())
}

/// For each node of a validated pre-order table, the index just past its last descendant.
fn subtree_ends_of(rows: &[NodeRow]) -> Vec<u32> {
    let mut ends: Vec<u32> = (1..=rows.len() as u32).collect();
    for index in (1..rows.len()).rev() {
        let parent = rows[index].parent as usize;
        ends[parent] = ends[parent].max(ends[index]);
    }
    ends
}

/// Reads a node table and checks it describes one tree over `source`: pre-order, parents before
/// children, sibling chains and child counts consistent, byte ranges inside `source` and nested
/// in their parent, on character boundaries when `source` is UTF-8, siblings in order, points
/// matching the bytes, ids within `language`.
///
/// Points are checked against `source`'s lines, so parses with included ranges must pass ranges
/// whose points match their bytes.
pub fn decode_nodes(
    bytes: &[u8],
    source: &[u8],
    language: &LanguageInfo,
    limits: &Limits,
) -> Result<Vec<NodeRow>, DecodeError> {
    let mut reader = Reader::new(bytes);
    let rows = read_nodes(&mut reader, source, language, limits)?;
    reader.finish()?;
    Ok(rows)
}

fn read_nodes(
    reader: &mut Reader<'_>,
    source: &[u8],
    language: &LanguageInfo,
    limits: &Limits,
) -> Result<Vec<NodeRow>, DecodeError> {
    let count = reader.count(limits.nodes(), Limit::Nodes, NODE_BYTES as usize)?;
    if count == 0 {
        return Err(DecodeError::Invalid(Violation::EmptyTable));
    }
    let mut rows = Vec::with_capacity(count);
    for _ in 0..count {
        rows.push(reader.node()?);
    }
    let lines = Lines::new(source)?;
    let mut stack: Vec<Frame> = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        check_node(row, &lines, language)?;
        let index = index as u32;
        if index == 0 {
            if row.parent != NONE || row.field != 0 || row.next_sibling != NONE {
                return Err(DecodeError::Invalid(Violation::Root));
            }
        } else {
            attach(&rows, &mut stack, index, row)?;
        }
        stack.push(Frame {
            node: index,
            children: 0,
            last_child: None,
        });
        if stack.len() - 1 > limits.depth() as usize {
            return Err(DecodeError::Limit(Limit::Depth));
        }
    }
    while let Some(frame) = stack.pop() {
        close(&rows, frame)?;
    }
    Ok(rows)
}

struct Frame {
    node: u32,
    children: u32,
    last_child: Option<u32>,
}

fn row(rows: &[NodeRow], index: u32) -> Result<&NodeRow, DecodeError> {
    rows.get(index as usize)
        .ok_or(DecodeError::Invalid(Violation::PreOrder))
}

fn check_node(
    row: &NodeRow,
    lines: &Lines<'_>,
    language: &LanguageInfo,
) -> Result<(), DecodeError> {
    if row.flags & !NODE_FLAGS != 0 {
        return Err(DecodeError::Invalid(Violation::NodeFlags));
    }
    let is_error = row.kind == ERROR_SYMBOL;
    if !is_error && usize::from(row.kind) >= language.symbols.len() {
        return Err(DecodeError::Invalid(Violation::Kind));
    }
    if is_error != row.is(NODE_ERROR) {
        return Err(DecodeError::Invalid(Violation::ErrorFlag));
    }
    if usize::from(row.field) > language.fields.len() {
        return Err(DecodeError::Invalid(Violation::Field));
    }
    if row.start_byte > row.end_byte || row.end_byte as usize > lines.len {
        return Err(DecodeError::Invalid(Violation::ByteRange));
    }
    if !lines.char_boundary(row.start_byte) || !lines.char_boundary(row.end_byte) {
        return Err(DecodeError::Invalid(Violation::CharBoundary));
    }
    if lines.point(row.start_byte) != Some(row.start) || lines.point(row.end_byte) != Some(row.end)
    {
        return Err(DecodeError::Invalid(Violation::Point));
    }
    Ok(())
}

fn attach(
    rows: &[NodeRow],
    stack: &mut Vec<Frame>,
    index: u32,
    node: &NodeRow,
) -> Result<(), DecodeError> {
    let open = stack
        .binary_search_by_key(&node.parent, |frame| frame.node)
        .is_ok();
    if !open {
        return Err(DecodeError::Invalid(Violation::PreOrder));
    }
    loop {
        let top = stack
            .last()
            .ok_or(DecodeError::Invalid(Violation::PreOrder))?;
        if top.node == node.parent {
            break;
        }
        if let Some(frame) = stack.pop() {
            close(rows, frame)?;
        }
    }
    let frame = stack
        .last_mut()
        .ok_or(DecodeError::Invalid(Violation::PreOrder))?;
    let parent = row(rows, frame.node)?;
    if node.start_byte < parent.start_byte || node.end_byte > parent.end_byte {
        return Err(DecodeError::Invalid(Violation::Nesting));
    }
    match frame.last_child {
        Some(previous) => {
            let previous = row(rows, previous)?;
            if previous.next_sibling != index {
                return Err(DecodeError::Invalid(Violation::NextSibling));
            }
            if previous.end_byte > node.start_byte {
                return Err(DecodeError::Invalid(Violation::SiblingOrder));
            }
        }
        None if parent.first_child != index => {
            return Err(DecodeError::Invalid(Violation::FirstChild));
        }
        None => {}
    }
    frame.children += 1;
    frame.last_child = Some(index);
    Ok(())
}

fn close(rows: &[NodeRow], frame: Frame) -> Result<(), DecodeError> {
    let node = row(rows, frame.node)?;
    if node.child_count != frame.children {
        return Err(DecodeError::Invalid(Violation::ChildCount));
    }
    match frame.last_child {
        Some(last) if row(rows, last)?.next_sibling != NONE => {
            Err(DecodeError::Invalid(Violation::NextSibling))
        }
        None if node.first_child != NONE => Err(DecodeError::Invalid(Violation::FirstChild)),
        _ => Ok(()),
    }
}

/// Line starts of a source, to check that every point matches its byte offset, and the source as
/// text when it is UTF-8, whose callers slice it at node offsets.
struct Lines<'source> {
    starts: Vec<u32>,
    len: usize,
    text: Option<&'source str>,
}

impl<'source> Lines<'source> {
    fn new(source: &'source [u8]) -> Result<Self, DecodeError> {
        if source.len() > MAX_SOURCE_BYTES as usize {
            return Err(DecodeError::Limit(Limit::Source));
        }
        let starts = std::iter::once(0)
            .chain(
                source
                    .iter()
                    .enumerate()
                    .filter(|&(_, &byte)| byte == b'\n')
                    .map(|(index, _)| index as u32 + 1),
            )
            .collect();
        Ok(Self {
            starts,
            len: source.len(),
            text: std::str::from_utf8(source).ok(),
        })
    }

    /// Whether `byte` splits no character of a UTF-8 source; any offset of another source.
    fn char_boundary(&self, byte: u32) -> bool {
        self.text
            .is_none_or(|text| text.is_char_boundary(byte as usize))
    }

    fn point(&self, byte: u32) -> Option<Point> {
        let row = self
            .starts
            .partition_point(|&start| start <= byte)
            .checked_sub(1)?;
        let start = *self.starts.get(row)?;
        Some(Point {
            row: u32::try_from(row).ok()?,
            column: byte - start,
        })
    }
}

pub fn decode_query_info(bytes: &[u8], query_source_len: usize) -> Result<QueryInfo, DecodeError> {
    let mut reader = Reader::new(bytes);
    let query = reader.u32()?;
    if query == 0 {
        return Err(DecodeError::Invalid(Violation::QueryHandle));
    }
    let capture_count = reader.count(MAX_QUERY_CAPTURES, Limit::QueryCaptures, STRING_MIN_BYTES)?;
    let mut capture_names = Vec::with_capacity(capture_count);
    for _ in 0..capture_count {
        capture_names.push(reader.string()?);
    }
    let pattern_bytes = PATTERN_MIN_BYTES + capture_count * WORD;
    let pattern_count = reader.count(MAX_PATTERNS, Limit::Patterns, pattern_bytes)?;
    let mut patterns = Vec::with_capacity(pattern_count);
    for _ in 0..pattern_count {
        patterns.push(reader.pattern(capture_count, query_source_len)?);
    }
    reader.finish()?;
    Ok(QueryInfo {
        query,
        capture_names,
        patterns,
    })
}

pub fn decode_query_error(bytes: &[u8]) -> Result<QueryError, DecodeError> {
    let mut reader = Reader::new(bytes);
    let kind = QueryErrorKind::from_u32(reader.u32()?)
        .ok_or(DecodeError::Invalid(Violation::QueryErrorKind))?;
    let error = QueryError {
        kind,
        row: reader.u32()?,
        column: reader.u32()?,
        offset: reader.u32()?,
        message: reader.string()?,
    };
    reader.finish()?;
    Ok(error)
}

pub fn decode_matches(
    bytes: &[u8],
    query: &QueryInfo,
    node_count: usize,
    limits: &Limits,
) -> Result<Vec<Match>, DecodeError> {
    let mut reader = Reader::new(bytes);
    let mut budget = limits.captures() as usize;
    let count = reader.count(MAX_CAPTURES, Limit::Captures, MATCH_HEADER_BYTES)?;
    let mut matches = Vec::with_capacity(count);
    for _ in 0..count {
        matches.push(reader.matched(query, node_count, &mut budget)?);
    }
    reader.finish()?;
    Ok(matches)
}

pub fn decode_captures(
    bytes: &[u8],
    query: &QueryInfo,
    node_count: usize,
    limits: &Limits,
) -> Result<Vec<CaptureEvent>, DecodeError> {
    let mut reader = Reader::new(bytes);
    let mut budget = limits.captures() as usize;
    let count = reader.count(MAX_CAPTURES, Limit::Captures, MATCH_HEADER_BYTES + WORD)?;
    let mut events = Vec::with_capacity(count);
    for _ in 0..count {
        let position = reader.u32()?;
        let matched = reader.matched(query, node_count, &mut budget)?;
        if position as usize >= matched.captures.len() {
            return Err(DecodeError::Invalid(Violation::CapturePosition));
        }
        events.push(CaptureEvent { position, matched });
    }
    reader.finish()?;
    Ok(events)
}

/// Reads [`export::SEXP`] output.
pub fn decode_text(bytes: &[u8], max_bytes: usize) -> Result<String, DecodeError> {
    if bytes.len() > max_bytes {
        return Err(DecodeError::Limit(Limit::String));
    }
    String::from_utf8(bytes.to_vec()).map_err(|_| DecodeError::InvalidUtf8)
}

struct Reader<'a> {
    bytes: &'a [u8],
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes }
    }

    fn u32(&mut self) -> Result<u32, DecodeError> {
        let (word, rest) = self
            .bytes
            .split_first_chunk::<WORD>()
            .ok_or(DecodeError::Truncated)?;
        self.bytes = rest;
        Ok(u32::from_le_bytes(*word))
    }

    /// A count of items at least `item_bytes` long each, which the remaining bytes must be able
    /// to hold, so a forged count never sizes an allocation.
    fn count(
        &mut self,
        limit: u32,
        exceeded: Limit,
        item_bytes: usize,
    ) -> Result<usize, DecodeError> {
        let count = self.u32()?;
        if count > limit {
            return Err(DecodeError::Limit(exceeded));
        }
        let count = count as usize;
        match count.checked_mul(item_bytes) {
            Some(needed) if needed <= self.bytes.len() => Ok(count),
            _ => Err(DecodeError::Truncated),
        }
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], DecodeError> {
        let (head, rest) = self
            .bytes
            .split_at_checked(len)
            .ok_or(DecodeError::Truncated)?;
        self.bytes = rest;
        Ok(head)
    }

    fn string(&mut self) -> Result<String, DecodeError> {
        let len = self.u32()?;
        if len > MAX_STRING_BYTES {
            return Err(DecodeError::Limit(Limit::String));
        }
        let bytes = self.take(len as usize)?;
        std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|_| DecodeError::InvalidUtf8)
    }

    fn point(&mut self) -> Result<Point, DecodeError> {
        Ok(Point {
            row: self.u32()?,
            column: self.u32()?,
        })
    }

    fn id16(&mut self, violation: Violation) -> Result<u16, DecodeError> {
        u16::try_from(self.u32()?).map_err(|_| DecodeError::Invalid(violation))
    }

    fn node(&mut self) -> Result<NodeRow, DecodeError> {
        Ok(NodeRow {
            kind: self.id16(Violation::Kind)?,
            flags: self.u32()?,
            field: self.id16(Violation::Field)?,
            parent: self.u32()?,
            first_child: self.u32()?,
            next_sibling: self.u32()?,
            child_count: self.u32()?,
            start_byte: self.u32()?,
            end_byte: self.u32()?,
            start: self.point()?,
            end: self.point()?,
        })
    }

    fn override_entry(&mut self) -> Result<Override, DecodeError> {
        let node = self.u32()?;
        let navigation =
            Navigation::from_u32(self.u32()?).ok_or(DecodeError::Invalid(Violation::Navigation))?;
        Ok(Override {
            node,
            navigation,
            field: self.id16(Violation::OverrideField)?,
            target: self.u32()?,
        })
    }

    fn pattern(
        &mut self,
        capture_count: usize,
        query_source_len: usize,
    ) -> Result<Pattern, DecodeError> {
        let start_byte = self.u32()?;
        if start_byte as usize > query_source_len {
            return Err(DecodeError::Invalid(Violation::PatternStart));
        }
        let mut quantifiers = Vec::with_capacity(capture_count);
        for _ in 0..capture_count {
            let quantifier = Quantifier::from_u32(self.u32()?)
                .ok_or(DecodeError::Invalid(Violation::Quantifier))?;
            quantifiers.push(quantifier);
        }
        let property_count = self.count(
            MAX_PROPERTIES,
            Limit::Properties,
            STRING_MIN_BYTES + 2 * WORD,
        )?;
        let mut properties = Vec::with_capacity(property_count);
        for _ in 0..property_count {
            properties.push(self.property(capture_count)?);
        }
        let predicate_count =
            self.count(MAX_PREDICATES, Limit::Predicates, STRING_MIN_BYTES + WORD)?;
        let mut predicates = Vec::with_capacity(predicate_count);
        for _ in 0..predicate_count {
            predicates.push(self.predicate(capture_count)?);
        }
        Ok(Pattern {
            start_byte,
            quantifiers,
            properties,
            predicates,
        })
    }

    fn property(&mut self, capture_count: usize) -> Result<Property, DecodeError> {
        let key = self.string()?;
        let value = match self.u32()? {
            ABSENT => None,
            PRESENT => Some(self.string()?),
            _ => return Err(DecodeError::Invalid(Violation::OptionTag)),
        };
        let capture = match self.u32()? {
            NONE => None,
            index if (index as usize) < capture_count => Some(index),
            _ => return Err(DecodeError::Invalid(Violation::PropertyCapture)),
        };
        Ok(Property {
            key,
            value,
            capture,
        })
    }

    fn predicate(&mut self, capture_count: usize) -> Result<Predicate, DecodeError> {
        let operator = self.string()?;
        let arg_count = self.count(MAX_PREDICATE_ARGS, Limit::PredicateArgs, 2 * WORD)?;
        let mut args = Vec::with_capacity(arg_count);
        for _ in 0..arg_count {
            args.push(match self.u32()? {
                ARG_CAPTURE => match self.u32()? {
                    index if (index as usize) < capture_count => PredicateArg::Capture(index),
                    _ => return Err(DecodeError::Invalid(Violation::ArgumentCapture)),
                },
                ARG_STRING => PredicateArg::String(self.string()?),
                _ => return Err(DecodeError::Invalid(Violation::ArgumentTag)),
            });
        }
        Ok(Predicate { operator, args })
    }

    fn matched(
        &mut self,
        query: &QueryInfo,
        node_count: usize,
        budget: &mut usize,
    ) -> Result<Match, DecodeError> {
        let id = self.u32()?;
        let pattern = self.u32()?;
        if pattern as usize >= query.patterns.len() {
            return Err(DecodeError::Invalid(Violation::MatchPattern));
        }
        let count = self.count(MAX_CAPTURES, Limit::Captures, CAPTURE_BYTES)?;
        *budget = budget
            .checked_sub(count)
            .ok_or(DecodeError::Limit(Limit::Captures))?;
        let mut captures = Vec::with_capacity(count);
        for _ in 0..count {
            let index = self.u32()?;
            if index as usize >= query.capture_names.len() {
                return Err(DecodeError::Invalid(Violation::MatchCapture));
            }
            let node = self.u32()?;
            if node as usize >= node_count {
                return Err(DecodeError::Invalid(Violation::MatchNode));
            }
            captures.push(Capture { index, node });
        }
        Ok(Match {
            id,
            pattern,
            captures,
        })
    }

    fn rest(self) -> &'a [u8] {
        self.bytes
    }

    fn finish(self) -> Result<(), DecodeError> {
        if self.bytes.is_empty() {
            Ok(())
        } else {
            Err(DecodeError::TrailingBytes)
        }
    }
}

/// `strncmp(kind, "ERROR", kind.len()) == 0`: a prefix of `ERROR`, or `ERROR` and a NUL.
fn strncmp_error(kind: &str) -> bool {
    let error = ERROR_KIND.as_bytes();
    match kind.as_bytes() {
        short if short.len() <= error.len() => error.starts_with(short),
        long => long.starts_with(error) && long[error.len()] == 0,
    }
}

fn fits(text: &str) -> bool {
    text.len() <= MAX_STRING_BYTES as usize
}

fn put(out: &mut Vec<u8>, word: u32) {
    out.extend_from_slice(&word.to_le_bytes());
}

fn put_len(out: &mut Vec<u8>, len: usize) {
    put(out, u32::try_from(len).unwrap_or(u32::MAX));
}

fn put_str(out: &mut Vec<u8>, text: &str) {
    put_len(out, text.len());
    out.extend_from_slice(text.as_bytes());
}

#[cfg(test)]
mod tests {
    use std::slice;

    use proptest::collection::vec;
    use proptest::prelude::{any, prop_assert, proptest};
    use proptest::test_runner::{Config as ProptestConfig, RngSeed};
    use test_case::test_case;

    use super::{
        ALL_FIELDS, Capture, CaptureEvent, DecodeError, ERROR_SYMBOL, Edit, Grammar, LanguageInfo,
        Limit, Limits, MAX_FIELDS, MAX_NODES, MAX_RANGES, MAX_STRING_BYTES, Match, NODE_ERROR,
        NODE_NAMED, NONE, Navigation, NodeRow, OVERRIDE_BYTES, Override, ParseOutput, Pattern,
        Point, Predicate, PredicateArg, Property, Quantifier, QueryError, QueryErrorKind,
        QueryInfo, Range, Rows, SYMBOL_NAMED, SYMBOL_VISIBLE, Status, Symbol, Violation,
        begin_rows, child_by_field, children, decode_captures, decode_language_info,
        decode_matches, decode_nodes, decode_parse, decode_parse_input, decode_query_error,
        decode_query_info, decode_text, encode_fields, encode_parse, encode_ranges, end_rows,
        next_sibling, prev_sibling, put,
    };

    const SOURCE: &[u8] = b"ab\ncd";
    const FIELDS: [u16; 2] = [1, 3];
    const MAX_FUZZ_BYTES: usize = 512;
    const FUZZ_CASES: u32 = 2048;
    const QUERY_SOURCE_LEN: usize = 40;
    const FIELD: &str = "name";

    fn point(row: u32, column: u32) -> Point {
        Point { row, column }
    }

    fn language() -> LanguageInfo {
        let symbol = |name: &str, flags: u32, lookup: u16| Symbol {
            name: name.to_owned(),
            flags,
            named_lookup: if flags & SYMBOL_NAMED == 0 { 0 } else { lookup },
            anonymous_lookup: if flags & SYMBOL_NAMED == 0 { lookup } else { 0 },
        };
        LanguageInfo {
            abi_version: 15,
            symbols: vec![
                symbol("end", 0, 0),
                symbol("program", SYMBOL_NAMED | SYMBOL_VISIBLE, 1),
                symbol("identifier", SYMBOL_NAMED | SYMBOL_VISIBLE, 2),
                symbol("cd", SYMBOL_VISIBLE, 3),
            ],
            fields: vec![FIELD.to_owned()],
        }
    }

    fn rows() -> Vec<NodeRow> {
        vec![
            NodeRow {
                kind: 1,
                flags: NODE_NAMED,
                field: 0,
                parent: NONE,
                first_child: 1,
                next_sibling: NONE,
                child_count: 2,
                start_byte: 0,
                end_byte: 5,
                start: point(0, 0),
                end: point(1, 2),
            },
            NodeRow {
                kind: 2,
                flags: NODE_NAMED,
                field: 1,
                parent: 0,
                first_child: NONE,
                next_sibling: 2,
                child_count: 0,
                start_byte: 0,
                end_byte: 2,
                start: point(0, 0),
                end: point(0, 2),
            },
            NodeRow {
                kind: 3,
                flags: 0,
                field: 0,
                parent: 0,
                first_child: NONE,
                next_sibling: NONE,
                child_count: 0,
                start_byte: 3,
                end_byte: 5,
                start: point(1, 0),
                end: point(1, 2),
            },
        ]
    }

    const TREE: u32 = 7;

    fn table(rows: &[NodeRow]) -> Vec<u8> {
        let mut out = (rows.len() as u32).to_le_bytes().to_vec();
        for row in rows {
            row.encode(&mut out);
        }
        out
    }

    fn decode(rows: &[NodeRow], limits: &Limits) -> Result<Vec<NodeRow>, DecodeError> {
        decode_nodes(&table(rows), SOURCE, &language(), limits)
    }

    fn query() -> QueryInfo {
        QueryInfo {
            query: 1,
            capture_names: vec!["name".to_owned(), "definition".to_owned()],
            patterns: vec![Pattern {
                start_byte: 3,
                quantifiers: vec![Quantifier::One, Quantifier::ZeroOrMore],
                properties: vec![Property {
                    key: "kind".to_owned(),
                    value: Some("function".to_owned()),
                    capture: Some(1),
                }],
                predicates: vec![Predicate {
                    operator: "has-ancestor?".to_owned(),
                    args: vec![
                        PredicateArg::Capture(0),
                        PredicateArg::String("block".to_owned()),
                    ],
                }],
            }],
        }
    }

    fn encoded(info: &QueryInfo) -> Vec<u8> {
        let mut out = Vec::new();
        info.encode(&mut out);
        out
    }

    fn captures(pairs: &[(u32, u32)]) -> Vec<Capture> {
        pairs
            .iter()
            .map(|&(index, node)| Capture { index, node })
            .collect()
    }

    fn matches_table(rows: &[(u32, Vec<Capture>)]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut writer: Rows = begin_rows(&mut out);
        for (id, (pattern, captures)) in rows.iter().enumerate() {
            writer.push_match(&mut out, id as u32, *pattern, captures);
        }
        end_rows(&mut out, writer);
        out
    }

    #[test]
    fn ids_round_trip() {
        for grammar in Grammar::ALL {
            assert_eq!(Grammar::from_u32(grammar.id()), Some(grammar));
        }
        for status in Status::ALL {
            assert_eq!(Status::from_u32(status.code()), Some(status));
        }
        assert_eq!(Grammar::from_u32(Grammar::ALL.len() as u32), None);
        assert_eq!(Status::from_u32(Status::ALL.len() as u32), None);
    }

    #[test]
    fn language_info_round_trips() {
        let mut out = Vec::new();
        language().encode(&mut out);
        assert_eq!(decode_language_info(&out), Ok(language()));
    }

    #[test_case("identifier", true, 2; "named")]
    #[test_case("cd", false, 3; "anonymous")]
    #[test_case("cd", true, 0; "wrong_namedness")]
    #[test_case("ERR", true, ERROR_SYMBOL; "error_prefix")]
    #[test_case("", true, ERROR_SYMBOL; "empty_is_an_error_prefix")]
    #[test_case("ERROR\0tail", true, ERROR_SYMBOL; "error_then_nul")]
    #[test_case("ERRORS", true, 0; "longer_than_error")]
    #[test_case("ERR", false, 0; "anonymous_error_prefix")]
    #[test_case("missing", true, 0; "unknown")]
    fn id_for_node_kind_matches_tree_sitter(kind: &str, named: bool, expected: u16) {
        assert_eq!(language().id_for_node_kind(kind, named), expected);
    }

    #[test]
    fn field_ids_start_at_one() {
        let language = language();
        assert_eq!(language.field_id(FIELD), Some(1));
        assert_eq!(language.field_name(1), Some(FIELD));
        assert_eq!(language.field_name(0), None);
        assert_eq!(language.kind(ERROR_SYMBOL), Some(super::ERROR_KIND));
    }

    #[test_case(ERROR_SYMBOL, Some(crate::abi::ERROR_KIND), SYMBOL_NAMED | SYMBOL_VISIBLE; "error")]
    #[test_case(crate::abi::ERROR_REPEAT_SYMBOL, Some(crate::abi::ERROR_REPEAT_KIND), 0; "error_repeat")]
    #[test_case(4, None, 0; "past_the_symbols")]
    fn built_in_symbols_match_tree_sitter(id: u16, kind: Option<&str>, flags: u32) {
        let language = language();
        assert_eq!(language.kind(id), kind);
        assert_eq!(language.flags(id), flags);
    }

    #[test_case(|info| info.symbols[1].flags = 1 << 3, DecodeError::Invalid(Violation::SymbolFlags); "symbol_flags")]
    #[test_case(|info| info.symbols[1].named_lookup = 4, DecodeError::Invalid(Violation::SymbolLookup); "lookup_past_symbols")]
    #[test_case(|info| info.fields[0] = "x".repeat(MAX_STRING_BYTES as usize + 1), DecodeError::Limit(Limit::String); "long_name")]
    fn language_info_rejects(change: fn(&mut LanguageInfo), expected: DecodeError) {
        let mut info = language();
        change(&mut info);
        let mut out = Vec::new();
        info.encode(&mut out);
        assert_eq!(decode_language_info(&out), Err(expected));
    }

    #[test]
    fn language_info_rejects_invalid_utf8() {
        let mut out = Vec::new();
        language().encode(&mut out);
        let last = out.len() - 1;
        out[last] = 0xFF;
        assert_eq!(decode_language_info(&out), Err(DecodeError::InvalidUtf8));
    }

    #[test]
    fn nodes_round_trip() {
        assert_eq!(decode(&rows(), &Limits::MAX), Ok(rows()));
    }

    fn sibling(node: u32, navigation: Navigation, target: u32) -> Override {
        Override {
            node,
            navigation,
            field: 0,
            target,
        }
    }

    fn field_child(node: u32, field: u16, target: u32) -> Override {
        Override {
            node,
            navigation: Navigation::ChildByField,
            field,
            target,
        }
    }

    fn parse_output(overrides: &[Override]) -> Vec<u8> {
        parse_output_of(&rows(), overrides)
    }

    fn parse_output_of(rows: &[NodeRow], overrides: &[Override]) -> Vec<u8> {
        let mut out = Vec::new();
        encode_parse(&mut out, TREE, rows, overrides);
        out
    }

    /// [`rows`] with a grandchild: the root holds `ab`, which holds `a`, and `cd`.
    fn deep_rows() -> Vec<NodeRow> {
        let [root, identifier, cd] = <[NodeRow; 3]>::try_from(rows()).expect("three rows");
        let grandchild = NodeRow {
            field: 0,
            parent: 1,
            next_sibling: NONE,
            end_byte: 1,
            end: point(0, 1),
            ..identifier.clone()
        };
        vec![
            root,
            NodeRow {
                first_child: 2,
                next_sibling: 3,
                child_count: 1,
                ..identifier
            },
            grandchild,
            cd,
        ]
    }

    #[test]
    fn parse_output_round_trips() {
        let overrides = vec![
            field_child(0, 1, 2),
            sibling(1, Navigation::NextSibling, NONE),
            sibling(2, Navigation::PrevNamedSibling, 1),
        ];
        assert_eq!(
            decode_parse(&parse_output(&overrides), SOURCE, &language(), &Limits::MAX),
            Ok(ParseOutput {
                tree: TREE,
                rows: rows(),
                overrides,
            })
        );
    }

    #[test_case(&[sibling(3, Navigation::NextSibling, NONE)], Violation::OverrideNode; "node_past_table")]
    #[test_case(&[Override { field: 1, ..sibling(1, Navigation::NextSibling, NONE) }], Violation::OverrideField; "field_on_a_sibling")]
    #[test_case(&[field_child(0, 0, 1)], Violation::OverrideField; "no_field")]
    #[test_case(&[field_child(0, 2, 1)], Violation::OverrideField; "field_past_fields")]
    #[test_case(&[sibling(1, Navigation::NextSibling, 3)], Violation::OverrideTarget; "target_past_table")]
    #[test_case(&[sibling(1, Navigation::NextSibling, 1)], Violation::OverrideTarget; "target_is_the_node")]
    #[test_case(&[field_child(1, 1, 2)], Violation::OverrideTarget; "field_target_not_a_child")]
    #[test_case(&[sibling(2, Navigation::PrevSibling, 1), sibling(1, Navigation::NextSibling, 2)], Violation::OverrideOrder; "unsorted")]
    #[test_case(&[sibling(1, Navigation::NextSibling, 2), sibling(1, Navigation::NextSibling, 2)], Violation::OverrideOrder; "duplicate")]
    fn parse_output_rejects(overrides: &[Override], violation: Violation) {
        assert_eq!(
            decode_parse(&parse_output(overrides), SOURCE, &language(), &Limits::MAX),
            Err(DecodeError::Invalid(violation))
        );
    }

    #[test_case(&[field_child(0, 1, 2)], None; "field_target_a_grandchild")]
    #[test_case(&[sibling(1, Navigation::NextSibling, 3), sibling(3, Navigation::PrevNamedSibling, 1)], None; "siblings_in_order")]
    #[test_case(&[field_child(1, 1, 3)], Some(Violation::OverrideTarget); "field_target_after_the_subtree")]
    #[test_case(&[field_child(2, 1, 1)], Some(Violation::OverrideTarget); "field_target_an_ancestor")]
    #[test_case(&[sibling(1, Navigation::NextSibling, 3), sibling(3, Navigation::NextSibling, 1)], Some(Violation::OverrideTarget); "next_sibling_cycle")]
    #[test_case(&[sibling(1, Navigation::PrevSibling, 3)], Some(Violation::OverrideTarget); "prev_sibling_after_the_node")]
    #[test_case(&[sibling(2, Navigation::NextNamedSibling, 3)], Some(Violation::OverrideTarget); "next_sibling_of_another_parent")]
    #[test_case(&[sibling(2, Navigation::PrevSibling, 1)], Some(Violation::OverrideTarget); "prev_sibling_the_parent")]
    fn sibling_and_field_overrides_follow_the_tree(
        overrides: &[Override],
        violation: Option<Violation>,
    ) {
        assert_overrides(&deep_rows(), overrides, violation);
    }

    fn assert_overrides(rows: &[NodeRow], overrides: &[Override], violation: Option<Violation>) {
        let decoded = decode_parse(
            &parse_output_of(rows, overrides),
            SOURCE,
            &language(),
            &Limits::MAX,
        );
        assert_eq!(
            decoded.map(|output| output.overrides),
            violation.map_or(Ok(overrides.to_vec()), |violation| Err(
                DecodeError::Invalid(violation)
            ))
        );
    }

    /// [`rows`] with `cd` replaced by two zero-width siblings after `ab`, as native tree-sitter
    /// leaves for missing tokens.
    fn zero_width_rows() -> Vec<NodeRow> {
        let [root, identifier, cd] = <[NodeRow; 3]>::try_from(rows()).expect("three rows");
        let empty = |next_sibling| NodeRow {
            next_sibling,
            start_byte: identifier.end_byte,
            end_byte: identifier.end_byte,
            start: identifier.end,
            end: identifier.end,
            ..cd.clone()
        };
        vec![
            NodeRow {
                child_count: 3,
                ..root
            },
            identifier.clone(),
            empty(3),
            empty(NONE),
        ]
    }

    #[test_case(&[sibling(2, Navigation::PrevSibling, 3)], None; "prev_sibling_empty_on_the_nodes_start")]
    #[test_case(&[sibling(3, Navigation::NextSibling, 2)], None; "next_sibling_empty_on_the_nodes_end")]
    #[test_case(&[sibling(1, Navigation::PrevSibling, 2)], Some(Violation::OverrideTarget); "prev_sibling_empty_past_the_nodes_start")]
    #[test_case(&[sibling(1, Navigation::PrevNamedSibling, 3)], Some(Violation::OverrideTarget); "prev_named_sibling_empty_past_the_nodes_start")]
    fn zero_width_siblings_may_answer_from_either_side(
        overrides: &[Override],
        violation: Option<Violation>,
    ) {
        assert_overrides(&zero_width_rows(), overrides, violation);
    }

    #[test_case("é\ncd".as_bytes(), Err(DecodeError::Invalid(Violation::CharBoundary)); "utf8_split_inside_a_character")]
    #[test_case(b"\xff\xfe\ncd", Ok(()); "non_utf8_stays_byte_oriented")]
    fn nodes_fall_between_characters_of_utf8(source: &[u8], expected: Result<(), DecodeError>) {
        let mut rows = rows();
        rows[1].end_byte = 1;
        rows[1].end = point(0, 1);
        assert_eq!(
            decode_nodes(&table(&rows), source, &language(), &Limits::MAX).map(drop),
            expected
        );
    }

    #[test]
    fn parse_output_rejects_framing() {
        let entry = sibling(1, Navigation::NextSibling, NONE);
        let mut bytes = parse_output(slice::from_ref(&entry));
        let navigation = bytes.len() - OVERRIDE_BYTES as usize + 4;
        bytes[navigation..navigation + 4].copy_from_slice(&9u32.to_le_bytes());
        assert_eq!(
            decode_parse(&bytes, SOURCE, &language(), &Limits::MAX),
            Err(DecodeError::Invalid(Violation::Navigation))
        );
        let mut counted = parse_output(&[]);
        let count = counted.len() - 4;
        counted[count..].copy_from_slice(&16u32.to_le_bytes());
        assert_eq!(
            decode_parse(&counted, SOURCE, &language(), &Limits::MAX),
            Err(DecodeError::Limit(Limit::Overrides))
        );
        let mut trailing = parse_output(&[entry]);
        trailing.push(0);
        assert_eq!(
            decode_parse(&trailing, SOURCE, &language(), &Limits::MAX),
            Err(DecodeError::TrailingBytes)
        );
    }

    #[test]
    fn table_rules_follow_the_sibling_chain() {
        let rows = rows();
        assert_eq!(children(&rows, 0).collect::<Vec<_>>(), [1, 2]);
        assert_eq!(children(&rows, 1).count(), 0);
        assert_eq!(next_sibling(&rows, 1, false), 2);
        assert_eq!(next_sibling(&rows, 1, true), NONE);
        assert_eq!(prev_sibling(&rows, 2, false), 1);
        assert_eq!(prev_sibling(&rows, 2, true), 1);
        assert_eq!(prev_sibling(&rows, 1, false), NONE);
        assert_eq!(prev_sibling(&rows, 0, false), NONE);
        assert_eq!(child_by_field(&rows, 0, 1), 1);
        assert_eq!(child_by_field(&rows, 0, 2), NONE);
    }

    #[test_case(|rows| rows[1].flags = 1 << 6, Violation::NodeFlags; "unknown_flag")]
    #[test_case(|rows| rows[1].kind = 4, Violation::Kind; "kind_past_symbols")]
    #[test_case(|rows| rows[1].kind = ERROR_SYMBOL, Violation::ErrorFlag; "error_kind_without_flag")]
    #[test_case(|rows| rows[1].flags |= NODE_ERROR, Violation::ErrorFlag; "error_flag_without_kind")]
    #[test_case(|rows| rows[1].field = 2, Violation::Field; "field_past_fields")]
    #[test_case(|rows| rows[0].field = 1, Violation::Root; "root_field")]
    #[test_case(|rows| rows[0].parent = 1, Violation::Root; "root_parent")]
    #[test_case(|rows| rows[1].parent = 2, Violation::PreOrder; "parent_after_child")]
    #[test_case(|rows| rows[2].parent = 1, Violation::Nesting; "parent_skips_sibling")]
    #[test_case(|rows| rows[1].parent = NONE, Violation::PreOrder; "second_root")]
    #[test_case(|rows| rows[0].first_child = 2, Violation::FirstChild; "wrong_first_child")]
    #[test_case(|rows| rows[2].first_child = 0, Violation::FirstChild; "leaf_with_first_child")]
    #[test_case(|rows| rows[1].next_sibling = NONE, Violation::NextSibling; "broken_chain")]
    #[test_case(|rows| rows[2].next_sibling = 1, Violation::NextSibling; "cyclic_chain")]
    #[test_case(|rows| rows[0].child_count = 1, Violation::ChildCount; "short_child_count")]
    #[test_case(|rows| rows[0].child_count = 3, Violation::ChildCount; "long_child_count")]
    #[test_case(|rows| rows[2].end_byte = 6, Violation::ByteRange; "past_source")]
    #[test_case(|rows| rows[1].start_byte = 3, Violation::ByteRange; "inverted_range")]
    #[test_case(|rows| { rows[0].end_byte = 4; rows[0].end = point(1, 1) }, Violation::Nesting; "child_outside_parent")]
    #[test_case(|rows| { rows[2].start_byte = 1; rows[2].start = point(0, 1) }, Violation::SiblingOrder; "overlapping_siblings")]
    #[test_case(|rows| rows[1].end = point(0, 1), Violation::Point; "point_off_its_byte")]
    #[test_case(|rows| rows[2].start = point(0, 3), Violation::Point; "point_on_wrong_row")]
    fn nodes_reject(change: fn(&mut Vec<NodeRow>), violation: Violation) {
        let mut rows = rows();
        change(&mut rows);
        assert_eq!(
            decode(&rows, &Limits::MAX),
            Err(DecodeError::Invalid(violation))
        );
    }

    #[test_case(Limits { max_nodes: 2, ..Limits::MAX }, DecodeError::Limit(Limit::Nodes); "nodes")]
    #[test_case(Limits { max_depth: 0, ..Limits::MAX }, DecodeError::Limit(Limit::Depth); "depth")]
    fn nodes_respect_limits(limits: Limits, expected: DecodeError) {
        assert_eq!(decode(&rows(), &limits), Err(expected));
    }

    #[test]
    fn nodes_reject_framing() {
        let full = table(&rows());
        assert_eq!(
            decode_nodes(&full[..full.len() - 1], SOURCE, &language(), &Limits::MAX),
            Err(DecodeError::Truncated)
        );
        let mut trailing = full.clone();
        trailing.push(0);
        assert_eq!(
            decode_nodes(&trailing, SOURCE, &language(), &Limits::MAX),
            Err(DecodeError::TrailingBytes)
        );
        assert_eq!(
            decode_nodes(&MAX_NODES.to_le_bytes(), SOURCE, &language(), &Limits::MAX),
            Err(DecodeError::Truncated)
        );
        assert_eq!(
            decode_nodes(&u32::MAX.to_le_bytes(), SOURCE, &language(), &Limits::MAX),
            Err(DecodeError::Limit(Limit::Nodes))
        );
        assert_eq!(
            decode_nodes(&0u32.to_le_bytes(), SOURCE, &language(), &Limits::MAX),
            Err(DecodeError::Invalid(Violation::EmptyTable))
        );
        assert_eq!(
            decode_nodes(&[1, 0], SOURCE, &language(), &Limits::MAX),
            Err(DecodeError::Truncated)
        );
    }

    #[test]
    fn query_info_round_trips() {
        assert_eq!(
            decode_query_info(&encoded(&query()), QUERY_SOURCE_LEN),
            Ok(query())
        );
    }

    #[test_case(|info| info.query = 0, Violation::QueryHandle; "zero_handle")]
    #[test_case(|info| info.patterns[0].start_byte = QUERY_SOURCE_LEN as u32 + 1, Violation::PatternStart; "pattern_past_source")]
    #[test_case(|info| info.patterns[0].properties[0].capture = Some(2), Violation::PropertyCapture; "property_capture")]
    #[test_case(|info| info.patterns[0].predicates[0].args[0] = PredicateArg::Capture(2), Violation::ArgumentCapture; "argument_capture")]
    fn query_info_rejects(change: fn(&mut QueryInfo), violation: Violation) {
        let mut info = query();
        change(&mut info);
        assert_eq!(
            decode_query_info(&encoded(&info), QUERY_SOURCE_LEN),
            Err(DecodeError::Invalid(violation))
        );
    }

    /// Byte offset of a word in the encoding of [`query`], counted from the property's value tag.
    fn tag_offset(word_after_key: usize) -> usize {
        let names = 4 + 4 + (4 + "name".len()) + (4 + "definition".len());
        let pattern = 4 + 4 + 2 * 4;
        let key = 4 + 4 + "kind".len();
        names + pattern + key + word_after_key
    }

    #[test_case(tag_offset(0) - 4 - "kind".len() - 4 - 4, Violation::Quantifier; "quantifier")]
    #[test_case(tag_offset(0), Violation::OptionTag; "option_tag")]
    #[test_case(tag_offset(4 + 4 + "function".len() + 4 + 4 + 4 + "has-ancestor?".len() + 4), Violation::ArgumentTag; "argument_tag")]
    fn query_info_rejects_tags(offset: usize, violation: Violation) {
        let mut bytes = encoded(&query());
        bytes[offset..offset + 4].copy_from_slice(&9u32.to_le_bytes());
        assert_eq!(
            decode_query_info(&bytes, QUERY_SOURCE_LEN),
            Err(DecodeError::Invalid(violation))
        );
    }

    #[test]
    fn limits_match_the_decoders() {
        let mut language = language();
        assert!(language.within_limits());
        language.symbols[0].name = "x".repeat(MAX_STRING_BYTES as usize + 1);
        assert!(!language.within_limits());
        let mut info = query();
        assert!(info.within_limits());
        info.patterns[0].predicates[0].args[1] =
            PredicateArg::String("x".repeat(MAX_STRING_BYTES as usize + 1));
        assert!(!info.within_limits());
    }

    #[test]
    fn query_error_round_trips() {
        let error = QueryError {
            kind: QueryErrorKind::NodeType,
            row: 2,
            column: 4,
            offset: 17,
            message: "functon".to_owned(),
        };
        let mut out = Vec::new();
        error.encode(&mut out);
        assert_eq!(decode_query_error(&out), Ok(error));
        out[0] = 7;
        assert_eq!(
            decode_query_error(&out),
            Err(DecodeError::Invalid(Violation::QueryErrorKind))
        );
    }

    #[test]
    fn matches_round_trip() {
        let bytes = matches_table(&[(0, captures(&[(0, 1), (1, 0)])), (0, Vec::new())]);
        assert_eq!(
            decode_matches(&bytes, &query(), 3, &Limits::MAX),
            Ok(vec![
                Match {
                    id: 0,
                    pattern: 0,
                    captures: captures(&[(0, 1), (1, 0)]),
                },
                Match {
                    id: 1,
                    pattern: 0,
                    captures: Vec::new(),
                },
            ])
        );
    }

    #[test_case(1, &[(0, 0)], Limits::MAX, DecodeError::Invalid(Violation::MatchPattern); "pattern")]
    #[test_case(0, &[(2, 0)], Limits::MAX, DecodeError::Invalid(Violation::MatchCapture); "capture")]
    #[test_case(0, &[(0, 3)], Limits::MAX, DecodeError::Invalid(Violation::MatchNode); "node")]
    #[test_case(0, &[(0, 0), (1, 1)], Limits { max_captures: 1, ..Limits::MAX }, DecodeError::Limit(Limit::Captures); "captures")]
    fn matches_reject(pattern: u32, pairs: &[(u32, u32)], limits: Limits, expected: DecodeError) {
        let bytes = matches_table(&[(pattern, captures(pairs))]);
        assert_eq!(decode_matches(&bytes, &query(), 3, &limits), Err(expected));
    }

    #[test]
    fn captures_round_trip_and_check_position() {
        let pairs = captures(&[(0, 1), (1, 2)]);
        let encode = |position: u32| {
            let mut out = Vec::new();
            let mut writer = begin_rows(&mut out);
            writer.push_capture(&mut out, position, 5, 0, &pairs);
            end_rows(&mut out, writer);
            out
        };
        assert_eq!(
            decode_captures(&encode(1), &query(), 3, &Limits::MAX),
            Ok(vec![CaptureEvent {
                position: 1,
                matched: Match {
                    id: 5,
                    pattern: 0,
                    captures: pairs.clone(),
                },
            }])
        );
        assert_eq!(
            decode_captures(&encode(2), &query(), 3, &Limits::MAX),
            Err(DecodeError::Invalid(Violation::CapturePosition))
        );
    }

    #[test]
    fn parse_input_round_trips() {
        let ranges = vec![Range {
            start_byte: 3,
            end_byte: 5,
            start: point(1, 0),
            end: point(1, 2),
        }];
        let mut input = Vec::new();
        encode_ranges(&ranges, &mut input);
        input.extend_from_slice(SOURCE);
        assert_eq!(
            decode_parse_input(&input, 1, ALL_FIELDS),
            Ok((ranges.clone(), None, SOURCE))
        );
        assert_eq!(
            decode_parse_input(&input[..8], 1, ALL_FIELDS),
            Err(DecodeError::Truncated)
        );
        assert_eq!(
            decode_parse_input(&input, MAX_RANGES + 1, ALL_FIELDS),
            Err(DecodeError::Limit(Limit::Ranges))
        );
        let mut listed = Vec::new();
        encode_ranges(&ranges, &mut listed);
        encode_fields(&FIELDS, &mut listed);
        listed.extend_from_slice(SOURCE);
        let field_count = u32::try_from(FIELDS.len()).expect("small");
        assert_eq!(
            decode_parse_input(&listed, 1, field_count),
            Ok((ranges, Some(FIELDS.to_vec()), SOURCE))
        );
        assert_eq!(
            decode_parse_input(&listed, 1, MAX_FIELDS + 1),
            Err(DecodeError::Limit(Limit::Fields))
        );
    }

    #[test_case(0 ; "the absent field")]
    #[test_case(u32::from(u16::MAX) + 1 ; "past the field ids")]
    fn parse_input_refuses_a_field_no_grammar_has(field: u32) {
        let mut input = Vec::new();
        put(&mut input, field);
        assert_eq!(
            decode_parse_input(&input, 0, 1),
            Err(DecodeError::Invalid(Violation::Field))
        );
    }

    #[test_case(Edit { start_byte: 1, old_end_byte: 2, new_end_byte: 4, start: point(0, 1), old_end: point(0, 2), new_end: point(1, 0) }, true; "insert")]
    #[test_case(Edit { start_byte: 3, old_end_byte: 2, new_end_byte: 4, start: point(0, 3), old_end: point(0, 2), new_end: point(1, 0) }, false; "end_before_start")]
    #[test_case(Edit { start_byte: 1, old_end_byte: 2, new_end_byte: 4, start: point(1, 1), old_end: point(0, 2), new_end: point(1, 0) }, false; "point_end_before_start")]
    fn edits_must_be_ordered(edit: Edit, ordered: bool) {
        assert_eq!(edit.is_ordered(), ordered);
    }

    #[test]
    fn text_is_checked() {
        assert_eq!(decode_text(b"(program)", 64), Ok("(program)".to_owned()));
        assert_eq!(decode_text(&[0xFF], 64), Err(DecodeError::InvalidUtf8));
        assert_eq!(
            decode_text(b"(program)", 4),
            Err(DecodeError::Limit(Limit::String))
        );
    }

    /// Every decoder takes whatever the guest wrote: bytes off a valid encoding, a valid
    /// encoding with words overwritten, or noise. None may panic, and what one accepts must
    /// encode back to the bytes it read.
    fn decode_everything(bytes: &[u8]) -> bool {
        let language = language();
        let query = query();
        let limits = Limits::MAX;
        let _ = decode_language_info(bytes);
        let _ = decode_query_info(bytes, QUERY_SOURCE_LEN);
        let _ = decode_query_error(bytes);
        let _ = decode_matches(bytes, &query, rows().len(), &limits);
        let _ = decode_captures(bytes, &query, rows().len(), &limits);
        let _ = decode_text(bytes, MAX_FUZZ_BYTES);
        let _ = decode_parse_input(bytes, 1, ALL_FIELDS);
        let _ = decode_parse_input(bytes, 1, 2);
        match decode_parse(bytes, SOURCE, &language, &limits) {
            Ok(output) => {
                let mut out = Vec::new();
                encode_parse(&mut out, output.tree, &output.rows, &output.overrides);
                out == bytes
            }
            Err(_) => true,
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            cases: FUZZ_CASES,
            rng_seed: RngSeed::Fixed(0x5eed_7ab1e),
            failure_persistence: None,
            ..ProptestConfig::default()
        })]

        #[test]
        fn decoders_survive_noise(bytes in vec(any::<u8>(), 0..MAX_FUZZ_BYTES)) {
            prop_assert!(decode_everything(&bytes));
        }

        #[test]
        fn decoders_survive_corrupted_output(
            edits in vec((any::<usize>(), any::<u32>()), 1..4),
            cut in any::<usize>(),
        ) {
            let mut bytes = parse_output(&[field_child(0, 1, 2)]);
            let words = bytes.len() / 4;
            for (word, value) in edits {
                let at = (word % words) * 4;
                bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
            }
            bytes.truncate(cut % (bytes.len() + 1));
            prop_assert!(decode_everything(&bytes));
        }
    }
}
