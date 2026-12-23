//! Turns references into weighted edges.
//!
//! This is the approximate part, and it is approximate on purpose. tree-sitter is syntax-only: no
//! types, no name resolution, no cross-file knowledge. Linking a reference to the definition it
//! means is undecidable without a per-language semantic analyzer, which this crate does not have
//! and does not pretend to have.
//!
//! The deliverable is an importance *ranking*, not a sound call graph. False edges are expected.
//! What is not acceptable is a false edge that looks like a certain one, so every approximation
//! here is either bounded by a rule that makes it sound, or disclosed.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use workcell_source_languages::{Language, ReferenceKind, SymbolKind};

use crate::{
    extract::STANDARD_CRATE_ROOTS,
    imports::{Imports, Origin},
    model::{CallForm, Definition, Facts, FileId, Link, NodeId, Reference, SourceFile},
};

/// How a reference was matched to its target, in descending confidence.
///
/// The tier is not decoration: it becomes the reference's contribution to the edge weight, so a
/// guess and a certainty do not push the ranking equally hard.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum ResolutionTier {
    /// The syntax named the target unambiguously. Only shipped where a language makes it sound.
    Precise,
    /// A definition in the same file.
    SameFile,
    /// A definition in the same directory.
    SameDirectory,
    /// The single same-language definition anywhere in the tree.
    UniqueGlobal,
}

impl ResolutionTier {
    /// Base confidence contributed by one reference resolved at this tier.
    #[must_use]
    pub const fn confidence(self) -> f64 {
        match self {
            Self::Precise => 1.0,
            Self::SameFile => 0.9,
            Self::SameDirectory => 0.7,
            Self::UniqueGlobal => 0.5,
        }
    }

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Precise => "precise",
            Self::SameFile => "same-file",
            Self::SameDirectory => "same-directory",
            Self::UniqueGlobal => "unique-global",
        }
    }
}

/// A name defined in so many places that matching it says almost nothing.
///
/// `new`, `build`, `get`, `run`. Ripwire measured this threshold; the deboost keeps a common name
/// from dominating a ranking through sheer multiplicity rather than importance.
const OVER_COMMON_DEFINITIONS: usize = 16;
const OVER_COMMON_DEBOOST: f64 = 0.5;
/// A leading underscore is the near-universal spelling for "private to this module".
const PRIVATE_DEBOOST: f64 = 0.8;
/// Edge weight ceiling. Bounds the tail so one hot call site cannot swamp the graph.
const MAX_EDGE_WEIGHT: f64 = 8.0;
/// Rust method names the standard library's own types define: `Vec`, `HashMap`, `Option`,
/// `Result`, `String`, `str`, `Mutex`, iterators, channels, and the operator and formatting traits.
///
/// A member call by one of these names, on a receiver whose type the syntax does not state, is at
/// least as likely to reach the standard library as a lone in-tree method of that name. Before this
/// gate one in-tree `fn clone` collected a thousand callers. Such a call binds an in-tree method only
/// when the calling file names the type that owns it; otherwise it is declined. Sorted by byte,
/// because it is binary searched.
pub(crate) const RUST_BUILTIN_METHODS: &[&str] = &[
    "add",
    "all",
    "and_then",
    "any",
    "as_bytes",
    "as_deref",
    "as_deref_mut",
    "as_mut",
    "as_ref",
    "as_slice",
    "as_str",
    "binary_search",
    "borrow",
    "borrow_mut",
    "bytes",
    "capacity",
    "chain",
    "chars",
    "chunks",
    "clear",
    "clone",
    "cloned",
    "cmp",
    "collect",
    "contains",
    "contains_key",
    "context",
    "copied",
    "count",
    "dedup",
    "default",
    "deref",
    "deref_mut",
    "display",
    "div",
    "drain",
    "drop",
    "ends_with",
    "entry",
    "enumerate",
    "eq",
    "err",
    "expect",
    "extend",
    "extend_from_slice",
    "filter",
    "filter_map",
    "find",
    "finish",
    "first",
    "flat_map",
    "flush",
    "fmt",
    "fold",
    "from",
    "get",
    "get_mut",
    "get_or_insert_with",
    "hash",
    "index",
    "index_mut",
    "insert",
    "into",
    "into_iter",
    "is_empty",
    "is_err",
    "is_none",
    "is_ok",
    "is_some",
    "iter",
    "iter_mut",
    "join",
    "keys",
    "last",
    "len",
    "lines",
    "lock",
    "map",
    "map_err",
    "map_or",
    "map_or_else",
    "max",
    "min",
    "mul",
    "ne",
    "neg",
    "next",
    "not",
    "notify_all",
    "notify_one",
    "ok",
    "ok_or",
    "ok_or_else",
    "or_default",
    "or_insert",
    "or_insert_with",
    "parse",
    "partial_cmp",
    "peekable",
    "pop",
    "position",
    "push",
    "push_str",
    "read",
    "read_line",
    "read_to_string",
    "recv",
    "remove",
    "replace",
    "reserve",
    "retain",
    "rev",
    "send",
    "skip",
    "sort",
    "sort_by",
    "sort_by_key",
    "sort_unstable",
    "split",
    "split_whitespace",
    "starts_with",
    "strip_prefix",
    "strip_suffix",
    "sub",
    "sum",
    "swap",
    "take",
    "to_lowercase",
    "to_owned",
    "to_str",
    "to_string",
    "to_uppercase",
    "to_vec",
    "trim",
    "trim_end",
    "trim_start",
    "truncate",
    "try_from",
    "try_into",
    "try_lock",
    "try_recv",
    "try_send",
    "unwrap",
    "unwrap_err",
    "unwrap_or",
    "unwrap_or_default",
    "unwrap_or_else",
    "values",
    "values_mut",
    "wait",
    "windows",
    "with_context",
    "write",
    "write_all",
    "zip",
];
/// The qualifier naming the enclosing `impl`'s own type.
const SELF_TYPE: &str = "Self";
/// The receiver naming the current value, which is also the path root naming the current module.
pub(crate) const SELF_VALUE: &str = "self";
/// Path roots that name a module of this crate rather than a type.
const RUST_MODULE_ROOTS: &[&str] = &["crate", "self", "super"];
const RUST_EXTENSION: &str = ".rs";
const RUST_SOURCE_DIRECTORY: &str = "src";
/// Python methods of `str`, `list`, `dict`, `set` and file objects. Sorted by byte.
const PYTHON_BUILTIN_METHODS: &[&str] = &[
    "add",
    "append",
    "clear",
    "close",
    "copy",
    "count",
    "decode",
    "discard",
    "encode",
    "endswith",
    "extend",
    "find",
    "format",
    "get",
    "index",
    "insert",
    "items",
    "join",
    "keys",
    "lower",
    "lstrip",
    "partition",
    "pop",
    "popitem",
    "read",
    "readline",
    "readlines",
    "remove",
    "replace",
    "reverse",
    "rsplit",
    "rstrip",
    "setdefault",
    "sort",
    "split",
    "splitlines",
    "startswith",
    "strip",
    "union",
    "update",
    "upper",
    "values",
    "write",
];
/// Python's builtin functions. A bare call by one of these names reaches the builtin unless the
/// calling file defines the name itself. Sorted by byte.
const PYTHON_BUILTIN_FUNCTIONS: &[&str] = &[
    "abs",
    "all",
    "any",
    "bool",
    "callable",
    "dict",
    "enumerate",
    "filter",
    "float",
    "format",
    "getattr",
    "hasattr",
    "hash",
    "id",
    "int",
    "isinstance",
    "issubclass",
    "iter",
    "len",
    "list",
    "map",
    "max",
    "min",
    "next",
    "open",
    "print",
    "range",
    "repr",
    "reversed",
    "round",
    "set",
    "setattr",
    "sorted",
    "str",
    "sum",
    "super",
    "tuple",
    "type",
    "vars",
    "zip",
];
/// JavaScript globals a member call names as its receiver: `Promise.resolve()`, `console.log()`.
/// Sorted by byte.
const JAVASCRIPT_GLOBAL_RECEIVERS: &[&str] = &[
    "Array",
    "Atomics",
    "BigInt",
    "Date",
    "Intl",
    "JSON",
    "Map",
    "Math",
    "Number",
    "Object",
    "Promise",
    "Proxy",
    "Reflect",
    "Set",
    "String",
    "Symbol",
    "WeakMap",
    "WeakSet",
    "console",
    "document",
    "globalThis",
    "navigator",
    "process",
    "window",
];
/// Methods of JavaScript's `Array`, `Map`, `Set`, `Promise`, `String`, `Number` and `Function`.
/// Sorted by byte.
const JAVASCRIPT_BUILTIN_METHODS: &[&str] = &[
    "add",
    "apply",
    "at",
    "bind",
    "call",
    "catch",
    "charAt",
    "concat",
    "delete",
    "endsWith",
    "entries",
    "every",
    "fill",
    "filter",
    "finally",
    "find",
    "findIndex",
    "flat",
    "flatMap",
    "forEach",
    "get",
    "has",
    "includes",
    "indexOf",
    "join",
    "keys",
    "lastIndexOf",
    "map",
    "match",
    "padEnd",
    "padStart",
    "pop",
    "push",
    "reduce",
    "replace",
    "replaceAll",
    "reverse",
    "set",
    "shift",
    "slice",
    "some",
    "sort",
    "splice",
    "split",
    "startsWith",
    "substring",
    "test",
    "then",
    "toFixed",
    "toLowerCase",
    "toString",
    "toUpperCase",
    "trim",
    "trimEnd",
    "trimStart",
    "unshift",
    "values",
];
/// Constructors and functions Rust's prelude brings into every module: a bare call to one reaches
/// the tree only when the calling file defines it.
const RUST_PRELUDE_FUNCTIONS: &[&str] = &["Err", "Ok", "Some", "drop"];
/// Pointers a method call sees through to the type they hold: `store.save()` on an `Arc<Store>`.
const RUST_SMART_POINTERS: &[&str] = &["Arc", "Box", "Rc"];
/// What opens a Rust function's signature, before its name and parameter list.
const RUST_FN_KEYWORD: &str = "fn ";
const RUST_PATH_SEPARATOR: &str = "::";
/// Shortest owner a receiver's spelling may name. `a.save()` says nothing about a type `A`.
const MIN_RECEIVER_OWNER_LENGTH: usize = 3;
/// Shortest receiver that names a type by a part of its name: `chatVariables` for
/// `ChatVariablesCollection`, where `nodes` for `Node` would be a guess.
const MIN_RECEIVER_PART_LENGTH: usize = 6;
/// The prefix an interface name carries in TypeScript code: `IArrangement`.
const INTERFACE_PREFIX: char = 'I';
/// File stems that stand for their directory: a module named by its folder.
pub(crate) const DIRECTORY_MODULE_STEMS: &[&str] = &["index", "__init__", "mod"];

/// Member-call rules for a dynamically typed language, where the receiver's type is never in the
/// syntax and the evidence for a binding has to come from what the calling file spells.
struct MemberRules {
    /// Receivers that name the current object, whose methods are the caller's own type's.
    self_receivers: &'static [&'static str],
    /// Method names the language's own types define, declined without evidence.
    builtin_methods: &'static [&'static str],
    /// Bare-call names that reach the language's builtins unless the calling file defines them.
    builtin_functions: &'static [&'static str],
    /// Receivers that name the language's own objects, whose methods the tree never defines.
    global_receivers: &'static [&'static str],
}

impl MemberRules {
    const fn of(language: Language) -> Option<&'static Self> {
        match language {
            Language::Python => Some(&Self {
                self_receivers: &["cls", "self"],
                builtin_methods: PYTHON_BUILTIN_METHODS,
                builtin_functions: PYTHON_BUILTIN_FUNCTIONS,
                global_receivers: &[],
            }),
            Language::TypeScript | Language::Tsx | Language::JavaScript => Some(&Self {
                self_receivers: &["this"],
                builtin_methods: JAVASCRIPT_BUILTIN_METHODS,
                builtin_functions: &[],
                global_receivers: JAVASCRIPT_GLOBAL_RECEIVERS,
            }),
            _ => None,
        }
    }
}

/// One reference that produced an edge, for the refs surfaces to cite.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CallSite {
    pub file: FileId,
    pub line: usize,
    pub byte: usize,
}

/// One resolved edge, before it is laid out as CSR.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Edge {
    pub from: NodeId,
    pub to: NodeId,
    /// Zero when every contributing reference was a name-only member guess.
    pub weight: f64,
    /// References that contributed, name-only guesses included.
    pub references: u32,
}

/// What resolution could not do, kept so the caller can disclose it.
#[derive(Clone, Debug, Default)]
pub struct ResolutionDiagnostics {
    /// References that resolved to more than one candidate at the chosen tier.
    ///
    /// The resolver does not pick one. It splits the weight `1/k` across all of them, which
    /// tolerates the ambiguity instead of inventing a tiebreak.
    pub ambiguous: usize,
    /// References whose name matched no compatible definition anywhere.
    pub unresolved: usize,
    /// Per-symbol ambiguity counts, for the `amb=` annotation.
    pub ambiguity_by_node: HashMap<NodeId, u32>,
    /// Edges dropped because a symbol referenced itself.
    pub self_loops_dropped: usize,
    /// Call references whose name the tree defines, but where a scope rule showed no in-tree
    /// definition can be the target: `Vec::new()`, a `.clone()` on a value of unnamed type, a
    /// name imported from outside the crate.
    pub declined: usize,
    /// Declined call references per called name.
    pub declined_by_name: HashMap<String, u32>,
}

/// The resolved call graph in in-edge compressed sparse row form.
///
/// Keyed by **target**, not source. PageRank propagates rank along incoming edges, so the power
/// iteration multiplies the transpose; an in-edge layout makes that a per-row gather with one
/// sequential write per target. A source-keyed layout would force a scatter with random writes and
/// write races, which is the opposite of what the iteration wants.
#[derive(Clone, Debug, Default)]
pub struct Graph {
    /// Per-target start offsets, length `nodes + 1`.
    pub row_offsets: Vec<u32>,
    /// Source node of each in-edge.
    pub col_indices: Vec<NodeId>,
    /// Weight of each in-edge, parallel to `col_indices`.
    pub values: Vec<f64>,
    /// Weighted out-degree per source, for the `1/outdeg` normalization.
    pub weighted_out_degree: Vec<f64>,
    /// Sources with no outgoing edge of positive weight. Their rank mass has nowhere to flow and
    /// must be redistributed.
    pub dangling: Vec<bool>,
    pub diagnostics: ResolutionDiagnostics,
    /// Per-edge start offsets into `sites`, parallel to `col_indices`, length `edges + 1`.
    site_offsets: Vec<u32>,
    /// Every reference that produced an edge, grouped by edge and sorted by `(file, byte)`.
    sites: Vec<CallSite>,
}

impl Graph {
    #[must_use]
    pub fn node_count(&self) -> usize {
        self.row_offsets.len().saturating_sub(1)
    }

    #[must_use]
    pub fn edge_count(&self) -> usize {
        self.col_indices.len()
    }

    /// Out-edge targets per source, built by transposing the in-edge CSR.
    ///
    /// The CSR is keyed by target because that is what the power iteration wants. Answering "what
    /// does this symbol call" is the other direction, and it is a one-pass transpose rather than a
    /// second stored layout: keeping both in the graph would double the memory every ranking run
    /// pays for, to serve a question only the reference tools ask.
    ///
    /// Each row is ascending, so a caller reading it produces the same order on every run.
    #[must_use]
    pub fn out_adjacency(&self) -> Vec<Vec<NodeId>> {
        let mut out: Vec<Vec<NodeId>> = vec![Vec::new(); self.node_count()];
        for target in 0..self.node_count() {
            let Ok(target_id) = NodeId::try_from(target) else {
                continue;
            };
            for (source, _) in self.in_edges(target_id) {
                if let Some(row) = out.get_mut(source as usize) {
                    row.push(target_id);
                }
            }
        }
        // The CSR is ascending by target within a row, so pushes arrive ascending per source
        // already; the sort is cheap insurance against that layout changing.
        for row in &mut out {
            row.sort_unstable();
            row.dedup();
        }
        out
    }

    /// The in-edges of one target: `(source, weight)` pairs.
    pub fn in_edges(&self, target: NodeId) -> impl Iterator<Item = (NodeId, f64)> + '_ {
        let index = target as usize;
        let (start, end) = match (self.row_offsets.get(index), self.row_offsets.get(index + 1)) {
            (Some(&start), Some(&end)) => (start as usize, end as usize),
            _ => (0, 0),
        };
        self.col_indices[start..end]
            .iter()
            .copied()
            .zip(self.values[start..end].iter().copied())
    }

    /// Every reference that produced the edge `from -> to`, sorted by `(file, byte)`. Empty when
    /// there is no such edge.
    #[must_use]
    pub fn call_sites(&self, from: NodeId, to: NodeId) -> &[CallSite] {
        let Some(edge) = self.edge_index(from, to) else {
            return &[];
        };
        match (self.site_offsets.get(edge), self.site_offsets.get(edge + 1)) {
            (Some(&start), Some(&end)) => &self.sites[start as usize..end as usize],
            _ => &[],
        }
    }

    /// Whether every reference producing the edge `from -> to` was a name-only member guess: a
    /// call through a receiver whose type nothing in the calling file names.
    ///
    /// Such an edge is listed so the refs surfaces can show it, but it carries no rank. False when
    /// there is no such edge.
    #[must_use]
    pub fn name_only(&self, from: NodeId, to: NodeId) -> bool {
        // A proven reference always contributes a positive weight, so a zero weight is exactly an
        // edge made of guesses.
        self.edge_index(from, to)
            .is_some_and(|edge| self.values[edge] <= 0.0)
    }

    /// The CSR slot of the edge `from -> to`. A row is ascending by source, so this is a binary
    /// search within the target's row.
    fn edge_index(&self, from: NodeId, to: NodeId) -> Option<usize> {
        let index = to as usize;
        let start = *self.row_offsets.get(index)? as usize;
        let end = *self.row_offsets.get(index + 1)? as usize;
        self.col_indices[start..end]
            .binary_search(&from)
            .ok()
            .map(|offset| start + offset)
    }
}

/// An index from name to the definitions that spell it.
struct NameIndex {
    by_name: HashMap<String, Vec<NodeId>>,
}

impl NameIndex {
    fn build(facts: &Facts) -> Self {
        let mut by_name: HashMap<String, Vec<NodeId>> = HashMap::new();
        for definition in &facts.definitions {
            // A section is data, not a call target. Indexing one would let a YAML key answer a
            // function call that happens to share its spelling.
            if !definition.kind.callable() {
                continue;
            }
            by_name
                .entry(definition.name.clone())
                .or_default()
                .push(definition.node);
        }
        for nodes in by_name.values_mut() {
            nodes.sort_unstable();
        }
        Self { by_name }
    }

    fn candidates(&self, name: &str) -> &[NodeId] {
        self.by_name.get(name).map_or(&[], Vec::as_slice)
    }
}

/// A set of names read from one fact table, and from the wider tree it was drawn from, if any.
struct Names(Vec<Arc<HashSet<String>>>);

impl Names {
    fn layered(own: HashSet<String>, wider: Option<&Self>) -> Self {
        let mut layers = vec![Arc::new(own)];
        layers.extend(wider.into_iter().flat_map(|wider| wider.0.iter().cloned()));
        Self(layers)
    }

    fn contains(&self, name: &str) -> bool {
        self.0.iter().any(|layer| layer.contains(name))
    }
}

/// What the tree says about Rust scopes, for the qualified-call and outside-import rules.
///
/// Owns its strings rather than borrowing the facts, so a [`Resolver`] can live beside them.
struct RustScope {
    /// Every struct, enum, union, alias and trait name, and every `impl` self type.
    types: Names,
    /// Inline `mod` names, and every file stem and directory a `.rs` path passes through, with
    /// `-` read as `_` the way Cargo names a crate after its directory.
    modules: Names,
    /// For every name some file's `use` brings in from outside the crate, those files, ascending.
    outside_imports: HashMap<String, Vec<FileId>>,
}

impl RustScope {
    /// `wider` is the scope of the tree `facts` were drawn from, whose types and modules also count.
    fn build(facts: &Facts, wider: Option<&Self>) -> Self {
        let is_rust = |file: FileId| {
            facts
                .file(file)
                .is_some_and(|file| file.language == Language::Rust)
        };
        let mut types = HashSet::new();
        let mut modules = HashSet::new();
        let mut add_type = |name: &str| {
            if !types.contains(name) {
                types.insert(name.to_owned());
            }
        };
        for definition in facts
            .definitions
            .iter()
            .filter(|definition| is_rust(definition.file))
        {
            match definition.kind {
                SymbolKind::Class | SymbolKind::Interface => add_type(&definition.name),
                SymbolKind::Module => {
                    modules.insert(definition.name.clone());
                }
                _ => {}
            }
            if let Some(owner) = &definition.owner {
                add_type(owner);
            }
        }
        for file in facts
            .files
            .iter()
            .filter(|file| file.language == Language::Rust)
        {
            let stem = file.path.strip_suffix(RUST_EXTENSION).unwrap_or(&file.path);
            for segment in stem.split('/').filter(|segment| !segment.is_empty()) {
                modules.insert(segment.replace('-', "_"));
            }
        }

        let mut scope = Self {
            types: Names::layered(types, wider.map(|wider| &wider.types)),
            modules: Names::layered(modules, wider.map(|wider| &wider.modules)),
            outside_imports: HashMap::new(),
        };
        let mut outside_imports: HashMap<String, Vec<FileId>> = HashMap::new();
        for reference in facts
            .references
            .iter()
            .filter(|reference| reference.kind == ReferenceKind::Import && is_rust(reference.file))
        {
            let Some(root) = reference.qualifier.as_deref() else {
                continue;
            };
            if scope.reaches_this_tree(root) {
                continue;
            }
            match outside_imports.get_mut(reference.name.as_str()) {
                Some(files) => files.push(reference.file),
                None => {
                    outside_imports.insert(reference.name.clone(), vec![reference.file]);
                }
            }
        }
        for files in outside_imports.values_mut() {
            files.sort_unstable();
            files.dedup();
        }
        scope.outside_imports = outside_imports;
        scope
    }

    /// Whether a `use` path's first segment reaches into this tree.
    ///
    /// A workspace crate is named for its directory, sometimes behind a prefix
    /// (`workcell_source_code_graph` lives in `source-code-graph`), so every `_`-separated suffix of the root is
    /// tried. That errs toward in-tree on purpose: a mistaken match keeps the plain name ladder,
    /// while a mistaken miss would decline a real call.
    fn reaches_this_tree(&self, root: &str) -> bool {
        if STANDARD_CRATE_ROOTS.contains(&root) {
            return false;
        }
        RUST_MODULE_ROOTS.contains(&root)
            || self.types.contains(root)
            || std::iter::once(root)
                .chain(root.match_indices('_').map(|(index, _)| &root[index + 1..]))
                .any(|suffix| self.modules.contains(suffix))
    }

    fn imported_from_outside(&self, file: FileId, name: &str) -> bool {
        self.outside_imports
            .get(name)
            .is_some_and(|files| files.binary_search(&file).is_ok())
    }
}

/// For every type an inheritance clause names, the types whose clause names it, each with the file
/// that defines it: a name alone would hand the edges to every same-named type in the tree.
struct Subtypes(HashMap<String, Vec<(String, FileId)>>);

impl Subtypes {
    fn build(facts: &Facts) -> Self {
        let mut by_supertype: HashMap<String, Vec<(String, FileId)>> = HashMap::new();
        for reference in facts
            .references
            .iter()
            .filter(|reference| reference.kind == ReferenceKind::Extends)
        {
            let Some(subtype) = reference
                .enclosing
                .and_then(|node| facts.definition(node))
                .filter(|definition| {
                    matches!(definition.kind, SymbolKind::Class | SymbolKind::Interface)
                })
            else {
                continue;
            };
            by_supertype
                .entry(reference.name.clone())
                .or_default()
                .push((subtype.name.clone(), subtype.file));
        }
        for subtypes in by_supertype.values_mut() {
            subtypes.sort_unstable();
            subtypes.dedup();
        }
        Self(by_supertype)
    }

    /// Every type below `owner`, through any number of inheritance clauses, as its name and file.
    fn below(&self, owner: &str) -> HashSet<(&str, FileId)> {
        let mut below = HashSet::new();
        let mut pending = vec![owner];
        while let Some(supertype) = pending.pop() {
            for (subtype, file) in self.0.get(supertype).into_iter().flatten() {
                if subtype != owner && below.insert((subtype.as_str(), *file)) {
                    pending.push(subtype);
                }
            }
        }
        below
    }
}

/// What resolution decided for one reference.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Resolution {
    /// Every candidate the chosen tier left, ascending. More than one is an ambiguity the resolver
    /// does not break.
    Bound {
        tier: ResolutionTier,
        targets: Vec<NodeId>,
        /// A member call bound by its name alone: nothing in the calling file names the type that
        /// owns a target. Such an edge is listed but carries no rank.
        name_only: bool,
    },
    /// The tree defines the name, but a scope rule showed none of those definitions is the target.
    Declined,
    /// The tree defines no compatible definition, or several it cannot choose between.
    Unresolved,
}

/// One reference that resolves to a given definition, from [`Resolver::references_to`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReferenceMatch {
    /// The index into [`Facts::references`].
    pub reference: usize,
    pub tier: ResolutionTier,
    pub name_only: bool,
}

/// The name and scope indexes resolution reads, built once per fact table.
///
/// Owns everything it holds, so it can be kept beside the [`Facts`] it was built from. Every method
/// must be given those same facts: node ids from another table would index unrelated symbols.
pub struct Resolver {
    names: NameIndex,
    rust: RustScope,
    subtypes: Subtypes,
    imports: Imports,
}

impl Resolver {
    #[must_use]
    pub fn new(facts: &Facts) -> Self {
        Self {
            names: NameIndex::build(facts),
            rust: RustScope::build(facts, None),
            subtypes: Subtypes::build(facts),
            imports: Imports::build(facts, None),
        }
    }

    /// A resolver for `facts` drawn from part of the tree `tree` resolves: names bind only to
    /// definitions in `facts`, while Rust types and modules and every file's imports count from
    /// the whole tree, so a reference resolves as it would there whenever `facts` hold every
    /// definition of its name, of its qualifier, and of the [`Self::originals`] of both.
    #[must_use]
    pub fn within(facts: &Facts, tree: &Self) -> Self {
        Self {
            names: NameIndex::build(facts),
            rust: RustScope::build(facts, Some(&tree.rust)),
            subtypes: Subtypes::build(facts),
            imports: Imports::build(facts, Some(&tree.imports)),
        }
    }

    /// Resolves one reference of any kind, at file scope or inside a definition.
    ///
    /// The scope rules were written for calls. A non-call reference goes through the same rules
    /// with the call form its syntax gave it, so a type read as a bare name binds like a bare call.
    #[must_use]
    pub fn resolve_reference(&self, facts: &Facts, reference: &Reference) -> Resolution {
        select(facts, self, reference)
    }

    /// `name` and every name some file imports or re-exports it under, sorted. Each may name
    /// other things too, so a caller resolves the references it finds by them.
    #[must_use]
    pub fn spellings(&self, name: &str) -> Vec<String> {
        self.imports.spellings(name)
    }

    /// `name` and every name it renames in some file's imports or re-exports, sorted.
    #[must_use]
    pub fn originals(&self, name: &str) -> Vec<String> {
        self.imports.originals(name)
    }

    /// Every reference that resolves to `target`, of any kind, in [`Facts::references`] order.
    ///
    /// Scans the references that spell the target's name or a rename of it, so it costs a few
    /// string comparisons per reference in the table.
    #[must_use]
    pub fn references_to(&self, facts: &Facts, target: NodeId) -> Vec<ReferenceMatch> {
        let Some(definition) = facts.definition(target) else {
            return Vec::new();
        };
        let spellings = self.spellings(&definition.name);
        facts
            .references
            .iter()
            .enumerate()
            .filter(|(_, reference)| spellings.binary_search(&reference.name).is_ok())
            .filter_map(
                |(index, reference)| match self.resolve_reference(facts, reference) {
                    Resolution::Bound {
                        tier,
                        targets,
                        name_only,
                    } if targets.binary_search(&target).is_ok() => Some(ReferenceMatch {
                        reference: index,
                        tier,
                        name_only,
                    }),
                    _ => None,
                },
            )
            .collect()
    }
}

/// Per-edge accumulation, before the weight formula runs.
#[derive(Default)]
struct Accumulated {
    /// Summed confidence of the proven references.
    confidence: f64,
    /// Proven references: the weight's sublinear term.
    proven: u32,
    /// Every reference, name-only guesses included.
    references: u32,
}

/// Resolves every call reference and lays the result out as an in-edge CSR.
///
/// Non-call references are not edges. An import or an inheritance clause is a use site with its own
/// `file:line`, reported by the refs surface, but it does not describe control flow and minting an
/// edge from one would inflate every ranking.
#[must_use]
pub fn resolve(facts: &Facts) -> Graph {
    let resolver = Resolver::new(facts);
    let node_count = facts.definitions.len();
    let mut diagnostics = ResolutionDiagnostics::default();

    // Accumulated per (source, target) pair rather than appended per reference. A duplicate pair
    // was never a second entry to merge later; it is the reference count in the weight formula.
    let mut accumulator: HashMap<(NodeId, NodeId), Accumulated> = HashMap::new();
    let mut sites: Vec<(NodeId, NodeId, CallSite)> = Vec::new();

    for reference in &facts.references {
        if reference.kind != ReferenceKind::Call {
            continue;
        }
        let Some(source) = reference.enclosing else {
            // A call at file scope has no caller to attribute the edge to. It is still a use site;
            // it is simply not an edge between two symbols.
            continue;
        };
        let (tier, targets, name_only) = match resolver.resolve_reference(facts, reference) {
            Resolution::Bound {
                tier,
                targets,
                name_only,
            } => (tier, targets, name_only),
            Resolution::Declined => {
                diagnostics.declined += 1;
                *diagnostics
                    .declined_by_name
                    .entry(reference.name.clone())
                    .or_default() += 1;
                continue;
            }
            Resolution::Unresolved => {
                diagnostics.unresolved += 1;
                continue;
            }
        };

        let split = targets.len();
        if split > 1 {
            diagnostics.ambiguous += 1;
            *diagnostics.ambiguity_by_node.entry(source).or_default() += 1;
        }

        let mut confidence = tier.confidence();
        if resolver.names.candidates(&reference.name).len() >= OVER_COMMON_DEFINITIONS {
            confidence *= OVER_COMMON_DEBOOST;
        }
        if reference.name.starts_with('_') {
            confidence *= PRIVATE_DEBOOST;
        }
        // The ambiguity split. Weight is divided evenly rather than assigned to an arbitrary
        // winner, so the ranking absorbs the uncertainty instead of hiding it.
        #[expect(
            clippy::cast_precision_loss,
            reason = "candidate counts are bounded by the definition ceiling, far inside f64"
        )]
        let contribution = confidence / split as f64;

        for target in targets {
            if target == source {
                // A self-loop is a rank sink in the Google matrix: it inflates the recursive node
                // and steals mass from everything it should be pointing at.
                diagnostics.self_loops_dropped += 1;
                continue;
            }
            let entry = accumulator.entry((source, target)).or_default();
            entry.references += 1;
            if !name_only {
                entry.confidence += contribution;
                entry.proven += 1;
            }
            sites.push((
                target,
                source,
                CallSite {
                    file: reference.file,
                    line: reference.line,
                    byte: reference.byte,
                },
            ));
        }
    }

    build_csr(node_count, accumulator, sites, diagnostics)
}

/// Whether a definition can only be reached through a receiver or a type path.
///
/// Rust records the owning type, which is exact; elsewhere the query's method capture decides.
fn is_method(definition: &Definition) -> bool {
    definition.owner.is_some() || definition.kind == SymbolKind::Method
}

/// Languages besides Rust where a bare `name()` can never reach a method: a method needs a receiver
/// or a type path. Not C++, Java, C#, Kotlin, Swift or Ruby, whose methods call siblings through an
/// implicit `this`; not Python, whose query records methods as functions.
const fn bare_call_never_reaches_a_method(language: Language) -> bool {
    matches!(
        language,
        Language::Go | Language::TypeScript | Language::Tsx | Language::JavaScript
    )
}

/// Resolves a reference through the import that binds the called name, its receiver or its
/// qualifier in the file, or `None` when no import decides it.
///
/// A chain of imports and re-exports that ends at one definition proves the target. A rename whose
/// module is in the tree, but whose chain does not end at one, still says which name to look up.
fn select_imported(
    facts: &Facts,
    resolver: &Resolver,
    reference: &Reference,
    referring_file: &SourceFile,
) -> Option<Resolution> {
    let (local, member) = match reference.call_form {
        CallForm::Bare | CallForm::Macro => (reference.name.as_str(), None),
        CallForm::Member => (
            reference.receiver.as_deref()?,
            Some(reference.name.as_str()),
        ),
        CallForm::Qualified => (reference.qualifier.as_deref()?, None),
    };
    let link = referring_file
        .links
        .iter()
        .find(|link| link.local.as_deref() == Some(local))?;
    if facts
        .definitions_in(reference.file)
        .iter()
        .any(|definition| definition.name == local)
    {
        return None;
    }
    if referring_file.language == Language::Rust {
        return select_rust_renamed(facts, resolver, reference, referring_file, link);
    }
    let original = match resolver
        .imports
        .origin(facts, referring_file, local, member)?
    {
        Origin::Definition(node) => {
            return Some(Resolution::Bound {
                tier: ResolutionTier::Precise,
                targets: vec![node],
                name_only: false,
            });
        }
        Origin::Renamed(original) => original,
    };
    if member.is_some() {
        let renamed = Reference {
            receiver: Some(original.to_owned()),
            ..reference.clone()
        };
        return Some(select_by_name(facts, resolver, &renamed, referring_file));
    }
    let elsewhere: Vec<&Definition> =
        free_functions(&compatible(facts, resolver, original, referring_file))
            .into_iter()
            .filter(|definition| definition.file != reference.file)
            .collect();
    Some(select_original(
        facts,
        reference,
        referring_file,
        &elsewhere,
    ))
}

/// A Rust call by a name `use a::b as c` binds, looked up as `b` among what `a` can hold. A crate
/// outside the tree stays external, and so does a variant, `use Enum::Variant as c`.
fn select_rust_renamed(
    facts: &Facts,
    resolver: &Resolver,
    reference: &Reference,
    referring_file: &SourceFile,
    link: &Link,
) -> Option<Resolution> {
    let original = link.original.as_deref()?;
    let module = link.module.as_deref()?;
    let root = module.split(RUST_PATH_SEPARATOR).next()?;
    let scope = module.rsplit(RUST_PATH_SEPARATOR).next()?;
    if reference.kind == ReferenceKind::Import || !resolver.rust.reaches_this_tree(root) {
        return None;
    }
    if resolver.rust.types.contains(scope) && !resolver.rust.modules.contains(scope) {
        return Some(Resolution::Declined);
    }
    let within_root = |name: &str| -> Vec<&Definition> {
        compatible(facts, resolver, name, referring_file)
            .into_iter()
            .filter(|definition| {
                RUST_MODULE_ROOTS.contains(&root)
                    || facts
                        .file(definition.file)
                        .is_some_and(|file| rust_root_holds(root, &file.path))
            })
            .collect()
    };
    let named = if reference.call_form == CallForm::Qualified {
        let members = within_root(&reference.name);
        let owned = owned_by(&members, original);
        if owned.is_empty() && resolver.rust.modules.contains(original) {
            free_functions(&members)
        } else {
            owned
        }
    } else {
        free_functions(&within_root(original))
            .into_iter()
            .filter(|definition| {
                (definition.kind == SymbolKind::Macro) == (reference.call_form == CallForm::Macro)
            })
            .collect()
    };
    if named.is_empty() {
        return Some(Resolution::Declined);
    }
    let candidates = nearest_to_rust_module(facts, reference.file, module, original, named);
    Some(select_original(
        facts,
        reference,
        referring_file,
        &candidates,
    ))
}

/// Binds a renamed call to one of the definitions its original name can mean, or to none when
/// several are equally near.
fn select_original(
    facts: &Facts,
    reference: &Reference,
    referring_file: &SourceFile,
    candidates: &[&Definition],
) -> Resolution {
    match ladder(facts, reference, referring_file, candidates, true) {
        Resolution::Bound { targets, .. } if targets.len() > 1 => Resolution::Unresolved,
        resolution => resolution,
    }
}

/// Of the definitions `original` can mean, those in the file `module::original` or `module` names,
/// else those below `module`, else all of them outside `from`, where a `pub use` may lead.
fn nearest_to_rust_module<'facts>(
    facts: &Facts,
    from: FileId,
    module: &str,
    original: &str,
    named: Vec<&'facts Definition>,
) -> Vec<&'facts Definition> {
    let module: Vec<&str> = module
        .split(RUST_PATH_SEPARATOR)
        .skip(1)
        .filter(|segment| !RUST_MODULE_ROOTS.contains(segment))
        .collect();
    let item = [module.as_slice(), &[original]].concat();
    let holding = |holds: &dyn Fn(&[&str]) -> bool| -> Vec<&'facts Definition> {
        named
            .iter()
            .copied()
            .filter(|definition| {
                facts
                    .file(definition.file)
                    .is_some_and(|file| holds(&rust_module_path(&file.path)))
            })
            .collect()
    };
    let nearest = [
        holding(&|path| path.ends_with(&item)),
        holding(&|path| path.ends_with(&module)),
        holding(&|path| {
            !module.is_empty() && path.windows(module.len()).any(|part| part == module)
        }),
    ]
    .into_iter()
    .find(|held| !held.is_empty());
    let is_inline = module.last().is_some_and(|last| {
        facts
            .definitions_in(from)
            .iter()
            .any(|definition| definition.kind == SymbolKind::Module && definition.name == *last)
    });
    nearest.unwrap_or_else(|| {
        named
            .into_iter()
            .filter(|definition| is_inline || definition.file != from)
            .collect()
    })
}

/// The directories and file stem of a Rust file, without a stem that stands for its directory.
fn rust_module_path(path: &str) -> Vec<&str> {
    let mut segments: Vec<&str> = path
        .strip_suffix(RUST_EXTENSION)
        .unwrap_or(path)
        .split('/')
        .collect();
    if segments
        .last()
        .is_some_and(|stem| DIRECTORY_MODULE_STEMS.contains(stem))
    {
        segments.pop();
    }
    segments
}

/// Whether the file at `path` is part of the crate or module `root` names. A crate's directory can
/// leave out a prefix of its name that a directory above it states: `workcell_files` lives in
/// `workcell/crates/files/src`.
fn rust_root_holds(root: &str, path: &str) -> bool {
    let segments: Vec<String> = path
        .strip_suffix(RUST_EXTENSION)
        .unwrap_or(path)
        .split('/')
        .map(|segment| segment.replace('-', "_"))
        .collect();
    segments.iter().enumerate().any(|(index, segment)| {
        let unprefixed = || {
            root.strip_suffix(segment.as_str())
                .and_then(|prefix| prefix.strip_suffix('_'))
                .is_some_and(|prefix| segments[..index].iter().any(|above| above == prefix))
        };
        root == segment
            || segments
                .get(index + 1)
                .is_some_and(|next| next == RUST_SOURCE_DIRECTORY)
                && unprefixed()
    })
}

/// The definitions of `name` in a language `referring_file` can call into.
fn compatible<'facts>(
    facts: &'facts Facts,
    resolver: &Resolver,
    name: &str,
    referring_file: &SourceFile,
) -> Vec<&'facts Definition> {
    // Same-language only. A YAML key and a Go function that share a spelling are not the same
    // symbol, and joining them manufactures an edge out of a coincidence.
    resolver
        .names
        .candidates(name)
        .iter()
        .filter_map(|&node| facts.definition(node))
        .filter(|definition| {
            facts
                .file(definition.file)
                .is_some_and(|file| referring_file.language.compatible_with(file.language))
        })
        .collect()
}

/// Resolves one reference: through its file's imports, else by the name it spells.
fn select(facts: &Facts, resolver: &Resolver, reference: &Reference) -> Resolution {
    let Some(referring_file) = facts.file(reference.file) else {
        return Resolution::Unresolved;
    };
    select_imported(facts, resolver, reference, referring_file)
        .unwrap_or_else(|| select_by_name(facts, resolver, reference, referring_file))
}

/// Applies the scope rules and then the resolution ladder to one reference.
///
/// If nothing matches at any tier the edge is dropped: no phantom node is ever invented for a name
/// the tree does not define.
fn select_by_name(
    facts: &Facts,
    resolver: &Resolver,
    reference: &Reference,
    referring_file: &SourceFile,
) -> Resolution {
    let compatible = compatible(facts, resolver, &reference.name, referring_file);
    if compatible.is_empty() {
        return Resolution::Unresolved;
    }

    if referring_file.language == Language::Rust {
        return select_rust(facts, &resolver.rust, reference, referring_file, compatible);
    }
    if let Some(rules) = MemberRules::of(referring_file.language) {
        match reference.call_form {
            CallForm::Member => {
                return select_dynamic_member(
                    facts,
                    rules,
                    &resolver.subtypes,
                    reference,
                    referring_file,
                    &compatible,
                );
            }
            CallForm::Bare
                if rules
                    .builtin_functions
                    .binary_search(&reference.name.as_str())
                    .is_ok()
                    && !compatible
                        .iter()
                        .any(|definition| definition.file == reference.file) =>
            {
                return Resolution::Declined;
            }
            _ => {}
        }
    }

    let compatible = if reference.call_form == CallForm::Bare
        && bare_call_never_reaches_a_method(referring_file.language)
    {
        let free = free_functions(&compatible);
        if free.is_empty() {
            return Resolution::Declined;
        }
        free
    } else {
        compatible
    };
    if let Some(precise) = select_precise(facts, &resolver.names, &compatible, reference) {
        return bound(ResolutionTier::Precise, &precise, true);
    }
    ladder(facts, reference, referring_file, &compatible, true)
}

/// Rust's scope rules, which its syntax makes sound without type information.
///
/// Rust has no implicit receiver, no argument-dependent lookup and no using-directive, so the call
/// form alone says what kind of definition a call can reach: a bare call a free function, a member
/// call a method, and a path call a member of the scope it spells.
fn select_rust(
    facts: &Facts,
    rust: &RustScope,
    reference: &Reference,
    referring_file: &SourceFile,
    compatible: Vec<&Definition>,
) -> Resolution {
    let (macros, compatible): (Vec<&Definition>, Vec<&Definition>) = compatible
        .into_iter()
        .partition(|definition| definition.kind == SymbolKind::Macro);
    let caller = reference
        .enclosing
        .and_then(|caller| facts.definition(caller));
    let caller_owner = caller.and_then(|definition| definition.owner.as_deref());
    match reference.call_form {
        CallForm::Macro => {
            let outside = match reference.qualifier.as_deref() {
                Some(qualifier) => !rust.reaches_this_tree(qualifier),
                None => rust.imported_from_outside(reference.file, &reference.name),
            };
            if macros.is_empty() || outside {
                return Resolution::Declined;
            }
            ladder(facts, reference, referring_file, &macros, true)
        }
        CallForm::Bare => {
            if rust.imported_from_outside(reference.file, &reference.name)
                || RUST_PRELUDE_FUNCTIONS.contains(&reference.name.as_str())
                    && !compatible
                        .iter()
                        .any(|definition| definition.file == reference.file)
            {
                return Resolution::Declined;
            }
            free_ladder(facts, reference, referring_file, &compatible)
        }
        CallForm::Member => {
            let resolution =
                select_rust_member(reference, caller_owner, facts, referring_file, compatible);
            match reference
                .receiver
                .as_deref()
                .zip(caller.and_then(|caller| caller.signature.as_deref()))
                .and_then(|(receiver, signature)| parameter_type(signature, receiver))
            {
                Some(owner) => keep_owned(facts, resolution, owner),
                None => resolution,
            }
        }
        CallForm::Qualified => {
            let Some(qualifier) = reference.qualifier.as_deref() else {
                // `<T as Trait>::f()` names its scope in a form this crate does not read, so it is
                // treated as the member call it is equivalent to.
                return select_rust_member(
                    reference,
                    caller_owner,
                    facts,
                    referring_file,
                    compatible,
                );
            };
            if qualifier == SELF_TYPE {
                if let Some(owner) = caller_owner {
                    let siblings = owned_by(&compatible, owner);
                    if !siblings.is_empty() {
                        return bound(ResolutionTier::Precise, &siblings, true);
                    }
                }
                let methods = methods(&compatible);
                if methods.is_empty() {
                    return Resolution::Declined;
                }
                return ladder(facts, reference, referring_file, &methods, true);
            }
            if RUST_MODULE_ROOTS.contains(&qualifier) {
                return free_ladder(facts, reference, referring_file, &compatible);
            }
            if rust.imported_from_outside(reference.file, qualifier) {
                return Resolution::Declined;
            }
            if rust.types.contains(qualifier) {
                let owned = owned_by(&compatible, qualifier);
                if !owned.is_empty() {
                    return bound(ResolutionTier::Precise, &owned, true);
                }
            }
            if rust.modules.contains(qualifier) {
                return free_ladder(facts, reference, referring_file, &compatible);
            }
            // `Vec::new()`, `Arc::clone(&x)`, `std::mem::take(..)`: the path names a scope this tree
            // does not define, or a type none of whose members carries this name.
            Resolution::Declined
        }
    }
}

/// A Rust member call: `value.name()`.
///
/// The receiver's type is not in the syntax. `self.name()` names the caller's own type; otherwise
/// the only evidence is a file that names the type owning a candidate. A call with evidence binds
/// at full weight. Without it, a name the standard library's types also define is declined, and any
/// other name binds by name alone: listed, but carrying no rank.
fn select_rust_member(
    reference: &Reference,
    caller_owner: Option<&str>,
    facts: &Facts,
    referring_file: &SourceFile,
    compatible: Vec<&Definition>,
) -> Resolution {
    let methods = methods(&compatible);
    if methods.is_empty() {
        return Resolution::Declined;
    }
    if reference.receiver.as_deref() == Some(SELF_VALUE)
        && let Some(owner) = caller_owner
    {
        let siblings = owned_by(&methods, owner);
        if !siblings.is_empty() {
            return bound(ResolutionTier::Precise, &siblings, true);
        }
    }
    let evidenced: Vec<&Definition> = methods
        .iter()
        .copied()
        .filter(|definition| {
            definition
                .owner
                .as_deref()
                .is_some_and(|owner| referring_file.mentions(owner))
        })
        .collect();
    if !evidenced.is_empty() {
        return ladder(facts, reference, referring_file, &evidenced, true);
    }
    if RUST_BUILTIN_METHODS
        .binary_search(&reference.name.as_str())
        .is_ok()
    {
        return Resolution::Declined;
    }
    ladder(facts, reference, referring_file, &methods, false)
}

/// The targets of a call on a typed parameter that its type owns, or every target when it owns none.
///
/// The type only narrows: it is matched by its last segment, which a type in another crate or an
/// out-of-tree stub can share, and a closure parameter can shadow the typed one.
fn keep_owned(facts: &Facts, resolution: Resolution, owner: &str) -> Resolution {
    let Resolution::Bound {
        tier,
        targets,
        name_only,
    } = resolution
    else {
        return resolution;
    };
    let owned: Vec<NodeId> = targets
        .iter()
        .copied()
        .filter(|&target| {
            facts
                .definition(target)
                .is_some_and(|definition| definition.owner.as_deref() == Some(owner))
        })
        .collect();
    Resolution::Bound {
        tier,
        targets: if owned.is_empty() { targets } else { owned },
        name_only,
    }
}

/// The type a Rust signature gives one of its parameters, as the last path segment of the type a
/// method call on it reaches: `Store` for `store` in `fn f(store: &mut crate::Store)` and in
/// `fn f(store: Arc<Store>)`. None for `impl Trait`, `dyn Trait`, a pattern, or a parameter the
/// signature does not name.
fn parameter_type<'signature>(
    signature: &'signature str,
    parameter: &str,
) -> Option<&'signature str> {
    let after_keyword = signature
        .match_indices(RUST_FN_KEYWORD)
        .find(|(index, _)| *index == 0 || signature[..*index].ends_with(' '))
        .map(|(index, _)| &signature[index + RUST_FN_KEYWORD.len()..])?;
    let mut depth = 0_usize;
    let mut previous = ' ';
    let mut start = None;
    for (index, character) in after_keyword.char_indices() {
        match (character, start) {
            ('(', None) if depth == 0 => start = Some(index + 1),
            ('<' | '(' | '[', _) => depth += 1,
            ('>', _) if previous != '-' => depth = depth.saturating_sub(1),
            (')' | ',', Some(from)) if depth == 0 => {
                if let Some(found) = typed(&after_keyword[from..index], parameter) {
                    return Some(found);
                }
                if character == ')' {
                    return None;
                }
                start = Some(index + 1);
            }
            (')' | ']', _) => depth = depth.saturating_sub(1),
            _ => {}
        }
        previous = character;
    }
    None
}

/// The type of one `pattern: Type` parameter when its pattern binds `parameter`.
fn typed<'text>(declaration: &'text str, parameter: &str) -> Option<&'text str> {
    let (pattern, written) = declaration.split_once(':')?;
    let pattern = pattern.trim();
    (pattern.strip_prefix("mut ").unwrap_or(pattern) == parameter)
        .then(|| reached_type(written))
        .flatten()
}

/// The type a method call on a value of the written type reaches, with references, lifetimes and
/// smart pointers seen through.
fn reached_type(written: &str) -> Option<&str> {
    let mut text = written.trim();
    loop {
        let stripped = text.trim_start_matches('&').trim_start();
        let stripped = match stripped.strip_prefix('\'') {
            Some(lifetime) => lifetime.split_once(' ').map_or("", |(_, rest)| rest),
            None => stripped,
        };
        let stripped = stripped
            .strip_prefix("mut ")
            .unwrap_or(stripped)
            .trim_start();
        if stripped == text {
            break;
        }
        text = stripped;
    }
    let (path, arguments) = match text.split_once('<') {
        Some((path, rest)) => (path, Some(rest.strip_suffix('>')?)),
        None => (text, None),
    };
    let name = path.rsplit(RUST_PATH_SEPARATOR).next()?.trim();
    if RUST_SMART_POINTERS.contains(&name) {
        return reached_type(arguments?);
    }
    (!name.is_empty()
        && name
            .chars()
            .all(|character| character.is_alphanumeric() || character == '_'))
    .then_some(name)
}

/// A member call in Python or the JavaScript family: `value.name()`.
///
/// `self.name()` and `this.name()` name the caller's own type: its method in the caller's file, or
/// in any file when that file has none, and every override in a type below it. Otherwise a
/// candidate needs evidence in the calling file: a receiver spelled for its owner (`store.save()`
/// for `Store`), a receiver naming the imported module of a function without an owner, or, unless
/// the language's own types define the name, its owner imported, constructed or spelled as a type
/// there, or the candidate defined in the same file. A call with evidence binds at full weight.
/// Without it, a name the language's own types define is declined, and any other name binds by
/// name alone: listed, but carrying no rank. A type's data attribute is never a call target, and a
/// global such as `Promise` or `console` reaches the tree only when the file imports it.
fn select_dynamic_member(
    facts: &Facts,
    rules: &MemberRules,
    subtypes: &Subtypes,
    reference: &Reference,
    referring_file: &SourceFile,
    compatible: &[&Definition],
) -> Resolution {
    let compatible: Vec<&Definition> = compatible
        .iter()
        .copied()
        .filter(|definition| !is_attribute(definition))
        .collect();
    if compatible.is_empty() {
        return Resolution::Declined;
    }
    let receiver = reference.receiver.as_deref();
    let on_self = receiver.is_some_and(|receiver| rules.self_receivers.contains(&receiver));
    if on_self
        && let Some(caller) = reference
            .enclosing
            .and_then(|caller| facts.definition(caller))
        && let Some(owner) = caller.owner.as_deref()
    {
        let own = owned_by(&compatible, owner);
        let in_caller_file: Vec<&Definition> = own
            .iter()
            .copied()
            .filter(|definition| definition.file == caller.file)
            .collect();
        let mut targets = if in_caller_file.is_empty() {
            own
        } else {
            in_caller_file
        };
        let below = subtypes.below(owner);
        targets.extend(compatible.iter().copied().filter(|definition| {
            definition
                .owner
                .as_deref()
                .is_some_and(|owner| below.contains(&(owner, definition.file)))
        }));
        if !targets.is_empty() {
            targets.sort_unstable_by_key(|definition| definition.node);
            targets.dedup_by_key(|definition| definition.node);
            return bound(ResolutionTier::Precise, &targets, true);
        }
    }
    if receiver.is_some_and(|receiver| {
        rules.global_receivers.binary_search(&receiver).is_ok()
            && !referring_file.mentions(receiver)
    }) {
        return Resolution::Declined;
    }
    let builtin = rules
        .builtin_methods
        .binary_search(&reference.name.as_str())
        .is_ok();
    let evidenced: Vec<&Definition> = compatible
        .iter()
        .copied()
        .filter(|definition| {
            let in_view = definition.file == reference.file
                || definition
                    .owner
                    .as_deref()
                    .is_some_and(|owner| referring_file.mentions(owner));
            let spelled = receiver.is_some_and(|receiver| match definition.owner.as_deref() {
                Some(owner) => receiver_names(receiver, owner, in_view),
                None => {
                    referring_file.mentions(receiver)
                        && facts
                            .file(definition.file)
                            .is_some_and(|file| module_names(&file.path, receiver))
                }
            });
            spelled || !builtin && in_view
        })
        .collect();
    if !evidenced.is_empty() {
        return ladder(facts, reference, referring_file, &evidenced, true);
    }
    if on_self {
        return ladder(facts, reference, referring_file, &compatible, true);
    }
    if builtin {
        return Resolution::Declined;
    }
    ladder(facts, reference, referring_file, &compatible, false)
}

/// A value a type holds rather than a function it defines: a Python class attribute or a field.
fn is_attribute(definition: &Definition) -> bool {
    definition.owner.is_some()
        && matches!(definition.kind, SymbolKind::Constant | SymbolKind::Field)
}

/// Whether a receiver is spelled for a type: `store`, `_store` and `userStore` for `Store`, and a
/// long receiver that is part of the type's name, such as `chatVariables` for
/// `ChatVariablesCollection`.
///
/// A one-word part such as `adapter` or `client` is part of too many names to say which, so it
/// counts only for a type the calling file names or defines (`owner_in_view`). Only the receiver
/// drops its underscores, so a private `_Threading` never answers `threading`.
fn receiver_names(receiver: &str, owner: &str, owner_in_view: bool) -> bool {
    let folded: String = receiver
        .chars()
        .filter(|character| *character != '_')
        .flat_map(char::to_lowercase)
        .collect();
    let unprefixed = owner
        .strip_prefix(INTERFACE_PREFIX)
        .filter(|rest| rest.starts_with(char::is_uppercase))
        .unwrap_or(owner);
    let named_in_part = folded.len() >= MIN_RECEIVER_PART_LENGTH
        && !owner.starts_with('_')
        && (owner_in_view || words(receiver) > 1)
        && unprefixed.to_lowercase().contains(&folded);
    let owner = owner.to_lowercase();
    named_in_part || owner.len() >= MIN_RECEIVER_OWNER_LENGTH && folded.ends_with(&owner)
}

/// The words in a camel-case or snake-case identifier: three in `_mcpToolCache` and `tool_call_id`.
fn words(identifier: &str) -> usize {
    let mut previous = '_';
    identifier
        .chars()
        .filter(|&character| {
            let starts = character != '_'
                && (previous == '_' || character.is_uppercase() && previous.is_lowercase());
            previous = character;
            starts
        })
        .count()
}

/// Whether a receiver names the module a path defines: its file stem, or its directory when the
/// stem stands for the directory (`index.ts`, `__init__.py`).
fn module_names(path: &str, receiver: &str) -> bool {
    let mut segments = path.rsplit('/');
    let stem = segments
        .next()
        .and_then(|name| name.split('.').next())
        .unwrap_or_default();
    if DIRECTORY_MODULE_STEMS.contains(&stem) {
        segments.next() == Some(receiver)
    } else {
        stem == receiver
    }
}

fn methods<'facts>(candidates: &[&'facts Definition]) -> Vec<&'facts Definition> {
    candidates
        .iter()
        .copied()
        .filter(|definition| is_method(definition))
        .collect()
}

fn free_functions<'facts>(candidates: &[&'facts Definition]) -> Vec<&'facts Definition> {
    candidates
        .iter()
        .copied()
        .filter(|definition| !is_method(definition))
        .collect()
}

fn owned_by<'facts>(candidates: &[&'facts Definition], owner: &str) -> Vec<&'facts Definition> {
    candidates
        .iter()
        .copied()
        .filter(|definition| definition.owner.as_deref() == Some(owner))
        .collect()
}

/// The ladder over the free functions only, declining when the name names nothing else.
fn free_ladder(
    facts: &Facts,
    reference: &Reference,
    referring_file: &SourceFile,
    candidates: &[&Definition],
) -> Resolution {
    let free = free_functions(candidates);
    if free.is_empty() {
        return Resolution::Declined;
    }
    ladder(facts, reference, referring_file, &free, true)
}

fn bound(tier: ResolutionTier, chosen: &[&Definition], proven: bool) -> Resolution {
    Resolution::Bound {
        tier,
        targets: chosen.iter().map(|definition| definition.node).collect(),
        name_only: !proven,
    }
}

/// Same file, then same directory, then the single candidate anywhere.
fn ladder(
    facts: &Facts,
    reference: &Reference,
    referring_file: &SourceFile,
    candidates: &[&Definition],
    proven: bool,
) -> Resolution {
    let same_file: Vec<&Definition> = candidates
        .iter()
        .copied()
        .filter(|definition| definition.file == reference.file)
        .collect();
    if !same_file.is_empty() {
        return bound(ResolutionTier::SameFile, &same_file, proven);
    }

    let directory = referring_file.directory();
    let same_directory: Vec<&Definition> = candidates
        .iter()
        .copied()
        .filter(|definition| {
            facts
                .file(definition.file)
                .is_some_and(|file| file.directory() == directory)
        })
        .collect();
    if !same_directory.is_empty() {
        return bound(ResolutionTier::SameDirectory, &same_directory, proven);
    }

    if candidates.len() == 1 {
        return bound(ResolutionTier::UniqueGlobal, candidates, proven);
    }
    // More than one same-language global definition and nothing to choose between them. Splitting
    // across every candidate in the tree would spray weight over unrelated files, so this is a
    // deliberate ambiguity: the reference is recorded as unresolved rather than guessed.
    Resolution::Unresolved
}

/// The precise tiers for languages without Rust's scope rules: qualified forms whose syntax names
/// the target soundly.
///
/// Only shipped where a language's syntax actually supports the rule. Go's qualified calls are
/// deliberately absent: `pkg.Fn()` requires reading the import block to know which package `pkg`
/// binds to, and this crate does not, so a match on the final segment would be a guess wearing a
/// precise label.
fn select_precise<'facts>(
    facts: &Facts,
    index: &NameIndex,
    compatible: &[&'facts Definition],
    reference: &Reference,
) -> Option<Vec<&'facts Definition>> {
    let qualifier = reference.qualifier.as_deref()?;
    let source_file = reference.file;

    // `Self::helper()` names a sibling in the same enclosing type, which is the same file by
    // construction. This is the one qualifier that is sound without cross-file knowledge.
    if qualifier == SELF_TYPE || qualifier == SELF_VALUE {
        let siblings: Vec<&Definition> = compatible
            .iter()
            .copied()
            .filter(|definition| definition.file == source_file)
            .collect();
        return (siblings.len() == 1).then_some(siblings);
    }

    // A qualifier that names a type defined in this tree, where exactly one definition of the
    // called name sits in the same file as that type. The pairing is what makes it sound: both the
    // qualifier and the member resolve, and they agree on a file.
    let qualifier_files: Vec<_> = index
        .candidates(qualifier)
        .iter()
        .filter_map(|&node| facts.definition(node))
        .map(|definition| definition.file)
        .collect();
    if qualifier_files.len() != 1 {
        return None;
    }
    let target_file = qualifier_files[0];
    let members: Vec<&Definition> = compatible
        .iter()
        .copied()
        .filter(|definition| definition.file == target_file)
        .collect();
    (members.len() == 1).then_some(members)
}

/// Lays the accumulated pairs out as an in-edge CSR in the two documented passes.
fn build_csr(
    node_count: usize,
    accumulator: HashMap<(NodeId, NodeId), Accumulated>,
    mut sites: Vec<(NodeId, NodeId, CallSite)>,
    diagnostics: ResolutionDiagnostics,
) -> Graph {
    // Sorted so the CSR layout, and therefore every traversal over it, is identical across runs.
    // A HashMap iteration order is not reproducible and must never reach the output.
    let mut edges: Vec<Edge> = accumulator
        .into_iter()
        .map(|((from, to), accumulated)| {
            // A name-only guess contributes no weight: the edge is listed so the refs surfaces can
            // show it, and PageRank never sees it.
            let weight = if accumulated.proven == 0 {
                0.0
            } else {
                let count = f64::from(accumulated.proven);
                // Mean confidence times the square root of the reference count. The square root is
                // the point: repeated calls should strengthen an edge sublinearly, so a hot loop
                // raises a weight without letting call-site multiplicity alone dominate the ranking.
                ((accumulated.confidence / count) * count.sqrt()).min(MAX_EDGE_WEIGHT)
            };
            Edge {
                from,
                to,
                weight,
                references: accumulated.references,
            }
        })
        .collect();
    edges.sort_by_key(|edge| (edge.to, edge.from));

    let mut row_offsets = vec![0u32; node_count + 1];
    let mut weighted_out_degree = vec![0.0f64; node_count];

    // Pass one: count in-degree per target and prefix-sum into the row offsets.
    for edge in &edges {
        if let Some(slot) = row_offsets.get_mut(edge.to as usize + 1) {
            *slot += 1;
        }
    }
    for index in 1..row_offsets.len() {
        row_offsets[index] += row_offsets[index - 1];
    }

    // Pass two: scatter each edge into `row = target` at `column = source`. Edges are already
    // sorted by target, so this fills each row contiguously and in ascending source order.
    let mut col_indices = vec![0u32; edges.len()];
    let mut values = vec![0.0f64; edges.len()];
    let mut cursor = row_offsets.clone();
    for edge in &edges {
        let slot = cursor[edge.to as usize] as usize;
        col_indices[slot] = edge.from;
        values[slot] = edge.weight;
        cursor[edge.to as usize] += 1;
        if let Some(degree) = weighted_out_degree.get_mut(edge.from as usize) {
            *degree += edge.weight;
        }
    }

    let dangling = weighted_out_degree
        .iter()
        .map(|&degree| degree <= 0.0)
        .collect();

    // Sorted the way the edges are, so slot `i` of the CSR owns the `i`th contiguous run.
    sites.sort_unstable_by_key(|(to, from, site)| (*to, *from, site.file, site.byte, site.line));
    let mut site_offsets = Vec::with_capacity(edges.len() + 1);
    let mut end = 0u32;
    site_offsets.push(end);
    for edge in &edges {
        end += edge.references;
        site_offsets.push(end);
    }

    Graph {
        row_offsets,
        col_indices,
        values,
        weighted_out_degree,
        dangling,
        diagnostics,
        site_offsets,
        sites: sites.into_iter().map(|(_, _, site)| site).collect(),
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;
    use crate::{
        ingest::{IngestLimits, SourceInput, ingest},
        rank::{Teleport, pagerank},
    };

    fn graph_of(files: &[(&str, &str)]) -> (Facts, Graph) {
        let inputs = files
            .iter()
            .map(|(path, source)| SourceInput {
                path: (*path).to_owned(),
                source: (*source).to_owned(),
            })
            .collect();
        let ingested = ingest(inputs, IngestLimits::default());
        let graph = resolve(&ingested.facts);
        (ingested.facts, graph)
    }

    fn node(facts: &Facts, name: &str) -> NodeId {
        facts
            .definitions
            .iter()
            .find(|definition| definition.name == name)
            .unwrap_or_else(|| panic!("no definition named {name}"))
            .node
    }

    fn has_edge(graph: &Graph, from: NodeId, to: NodeId) -> bool {
        graph.in_edges(to).any(|(source, _)| source == from)
    }

    fn owned(facts: &Facts, owner: &str, name: &str) -> NodeId {
        facts
            .definitions
            .iter()
            .find(|definition| {
                definition.name == name && definition.owner.as_deref() == Some(owner)
            })
            .unwrap_or_else(|| panic!("no {owner}::{name}"))
            .node
    }

    fn free(facts: &Facts, name: &str) -> NodeId {
        facts
            .definitions
            .iter()
            .find(|definition| definition.name == name && definition.owner.is_none())
            .unwrap_or_else(|| panic!("no free {name}"))
            .node
    }

    #[test_case(&[
        ("src/thing.rs", "pub struct Thing;\nimpl Thing { pub fn clone(&self) -> Thing { Thing } }"),
        ("src/user.rs", "fn caller(values: Vec<u32>) { let _ = values.clone(); }"),
    ], "clone" ; "a clone on a std value")]
    #[test_case(&[
        ("src/a.rs", "fn new() {}\nfn caller() { let _ = Vec::<u32>::new(); }"),
    ], "new" ; "a std constructor beside a free new")]
    #[test_case(&[
        ("src/w.rs", "pub struct Widget;\nimpl Widget { pub fn new() -> Self { Widget } }"),
        ("src/a.rs", "fn caller() { let _ = Vec::new(); }"),
    ], "new" ; "a std constructor beside an in tree new")]
    #[test_case(&[
        ("src/a.rs", "fn take() {}\nfn caller(mut v: u32) { std::mem::take(&mut v); }"),
    ], "take" ; "a std path whose last module is not in the tree")]
    #[test_case(&[
        ("src/map.rs", "pub struct HashMap;\nimpl HashMap { pub fn new() -> Self { HashMap } }"),
        ("src/user.rs", "use std::collections::HashMap;\nfn caller() { let _ = HashMap::new(); }"),
    ], "new" ; "a type imported from std that shadows an in tree type")]
    #[test_case(&[
        ("src/a.rs", "use std::mem::swap;\nfn swap() {}\nfn caller(a: &mut u8, b: &mut u8) { swap(a, b); }"),
    ], "swap" ; "a bare call to a name imported from std")]
    #[test_case(&[
        ("src/a.rs", "fn render() {}\nfn caller(x: X) { x.render(); }"),
    ], "render" ; "a member call with only a free function of its name")]
    fn a_call_outside_the_tree_is_declined_rather_than_bound(files: &[(&str, &str)], name: &str) {
        let (_, graph) = graph_of(files);
        assert_eq!(graph.edge_count(), 0);
        assert_eq!(graph.diagnostics.declined, 1);
        assert_eq!(graph.diagnostics.declined_by_name.get(name), Some(&1));
        assert_eq!(graph.diagnostics.unresolved, 0);
    }

    #[test]
    fn a_path_naming_an_in_tree_type_binds_that_types_member() {
        let (facts, graph) = graph_of(&[
            (
                "src/w.rs",
                "pub struct Widget;\nimpl Widget { pub fn new() -> Self { Widget } }\npub struct Other;\nimpl Other { pub fn new() -> Self { Other } }",
            ),
            (
                "src/c.rs",
                "fn caller() { let _ = crate::w::Widget::new(); }",
            ),
        ]);
        let caller = node(&facts, "caller");
        assert!(has_edge(&graph, caller, owned(&facts, "Widget", "new")));
        assert!(!has_edge(&graph, caller, owned(&facts, "Other", "new")));
        assert!(!graph.name_only(caller, owned(&facts, "Widget", "new")));
    }

    #[test_case("Self::helper()" ; "a self type path")]
    #[test_case("self.helper()" ; "a self receiver")]
    fn a_call_through_self_binds_the_sibling_in_the_same_impl(call: &str) {
        let source = format!(
            "struct W;\nimpl W {{ fn bump(&self) {{ {call}; }} fn helper(&self) {{}} }}\nstruct V;\nimpl V {{ fn helper(&self) {{}} }}"
        );
        let (facts, graph) = graph_of(&[("src/a.rs", source.as_str())]);
        let bump = node(&facts, "bump");
        assert!(has_edge(&graph, bump, owned(&facts, "W", "helper")));
        assert!(!has_edge(&graph, bump, owned(&facts, "V", "helper")));
        assert!(!graph.name_only(bump, owned(&facts, "W", "helper")));
    }

    #[test]
    fn a_bare_call_binds_the_free_function_rather_than_the_method() {
        let (facts, graph) = graph_of(&[(
            "src/a.rs",
            "struct W;\nimpl W { fn helper(&self) {} }\nfn helper() {}\nfn caller() { helper(); }",
        )]);
        let caller = node(&facts, "caller");
        assert!(has_edge(&graph, caller, free(&facts, "helper")));
        assert!(!has_edge(&graph, caller, owned(&facts, "W", "helper")));
    }

    #[test]
    fn a_free_function_in_an_inline_module_still_answers_a_bare_call() {
        let (facts, graph) = graph_of(&[(
            "src/a.rs",
            "mod tests {\n    fn helper() {}\n    fn check() { helper(); }\n}",
        )]);
        assert!(has_edge(
            &graph,
            node(&facts, "check"),
            free(&facts, "helper")
        ));
    }

    #[test_case(&[
        ("src/store.rs", "pub struct Store;\nimpl Store { pub fn get(&self) -> u32 { 1 } }"),
        ("app/user.rs", "use crate::store::Store;\nfn caller(s: &Store) { s.get(); }"),
    ] ; "a file that imports the owner")]
    #[test_case(&[
        ("src/store.rs", "pub struct Store;\nimpl Store { pub fn get(&self) -> u32 { 1 } }"),
        ("app/user.rs", "fn caller(s: &Store) { s.get(); }"),
    ] ; "a file that spells the owner in a signature")]
    fn a_std_named_member_call_binds_when_the_caller_names_the_owner(files: &[(&str, &str)]) {
        let (facts, graph) = graph_of(files);
        let caller = node(&facts, "caller");
        let get = owned(&facts, "Store", "get");
        assert!(has_edge(&graph, caller, get));
        assert!(!graph.name_only(caller, get));
        assert_eq!(graph.diagnostics.declined, 0);
    }

    #[test]
    fn a_name_only_member_edge_is_listed_at_zero_weight_and_moves_no_rank() {
        let (facts, graph) = graph_of(&[
            (
                "src/w.rs",
                "pub struct Widget;\nimpl Widget { pub fn render(&self) {} }",
            ),
            ("src/c.rs", "fn caller(x: Thing) { x.render(); }"),
        ]);
        let caller = node(&facts, "caller");
        let render = owned(&facts, "Widget", "render");
        assert_eq!(graph.in_edges(render).collect::<Vec<_>>(), [(caller, 0.0)]);
        assert!(graph.name_only(caller, render));
        assert_eq!(graph.out_adjacency()[caller as usize], [render]);
        assert!(graph.dangling[caller as usize]);

        let ranking = pagerank(&graph, &Teleport::Uniform);
        assert_eq!(
            ranking.scores[render as usize].to_bits(),
            ranking.scores[caller as usize].to_bits(),
            "a guess must not move rank"
        );
    }

    #[test_case("fn caller(x: Thing) { x.render(); }", true ; "a receiver nothing types")]
    #[test_case("fn caller(x: &Widget) { x.render(); }", false ; "a receiver whose owner the file names")]
    #[test_case("fn caller() { render(); }", false ; "a bare call")]
    fn name_only_marks_exactly_the_unproven_member_edges(caller_source: &str, expected: bool) {
        let (facts, graph) = graph_of(&[
            (
                "src/w.rs",
                "pub struct Widget;\nimpl Widget { pub fn render(&self) {} }\npub fn render() {}",
            ),
            ("src/c.rs", caller_source),
        ]);
        let caller = node(&facts, "caller");
        let target = facts
            .definitions
            .iter()
            .find(|definition| {
                definition.name == "render" && has_edge(&graph, caller, definition.node)
            })
            .expect("an edge to a render")
            .node;
        assert_eq!(graph.name_only(caller, target), expected);
    }

    #[test]
    fn call_sites_list_every_reference_in_file_and_byte_order() {
        let (facts, graph) = graph_of(&[(
            "src/a.rs",
            "fn t() {}\nfn c() {\n    t();\n    t();\n    t();\n}",
        )]);
        let (caller, target) = (node(&facts, "c"), node(&facts, "t"));
        let sites = graph.call_sites(caller, target);
        assert_eq!(
            sites.iter().map(|site| site.line).collect::<Vec<_>>(),
            [3, 4, 5]
        );
        assert!(
            sites
                .windows(2)
                .all(|pair| (pair[0].file, pair[0].byte) < (pair[1].file, pair[1].byte))
        );
        assert!(graph.call_sites(target, caller).is_empty());
    }

    #[test]
    fn call_sites_stay_attached_to_their_own_edge() {
        let (facts, graph) = graph_of(&[(
            "src/a.rs",
            "fn t() {}\nfn u() {}\nfn a() { t(); u(); }\nfn b() { t(); }",
        )]);
        let target = node(&facts, "t");
        for caller in ["a", "b"] {
            let caller = node(&facts, caller);
            let sites = graph.call_sites(caller, target);
            assert_eq!(sites.len(), 1);
            let enclosing = facts
                .references
                .iter()
                .find(|reference| reference.byte == sites[0].byte)
                .and_then(|reference| reference.enclosing);
            assert_eq!(enclosing, Some(caller));
        }
    }

    #[test_case(RUST_BUILTIN_METHODS ; "rust methods")]
    #[test_case(PYTHON_BUILTIN_METHODS ; "python methods")]
    #[test_case(PYTHON_BUILTIN_FUNCTIONS ; "python functions")]
    #[test_case(JAVASCRIPT_BUILTIN_METHODS ; "javascript methods")]
    #[test_case(JAVASCRIPT_GLOBAL_RECEIVERS ; "javascript globals")]
    fn a_builtin_table_is_sorted_for_binary_search(table: &[&str]) {
        assert!(table.windows(2).all(|pair| pair[0] < pair[1]));
    }

    #[derive(Debug, PartialEq)]
    enum Binding {
        Proven,
        NameOnly,
        Absent,
    }

    /// How `caller` binds every definition named `name`, by the path that defines it.
    fn bindings_by_path<'facts>(
        facts: &'facts Facts,
        graph: &Graph,
        caller: &str,
        name: &str,
    ) -> Vec<(&'facts str, Binding)> {
        let caller = node(facts, caller);
        let mut bindings: Vec<(&str, Binding)> = facts
            .definitions
            .iter()
            .filter(|definition| definition.name == name)
            .filter_map(|definition| {
                let path = facts.file(definition.file)?.path.as_str();
                Some((path, binding(graph, caller, definition.node)))
            })
            .collect();
        bindings.sort_unstable_by_key(|(path, _)| *path);
        bindings
    }

    fn binding(graph: &Graph, caller: NodeId, target: NodeId) -> Binding {
        match (
            has_edge(graph, caller, target),
            graph.name_only(caller, target),
        ) {
            (false, _) => Binding::Absent,
            (true, true) => Binding::NameOnly,
            (true, false) => Binding::Proven,
        }
    }

    const STORE_TS: (&str, &str) = ("src/store.ts", "export class Store { save() {} push() {} }");
    const CACHE_TS: (&str, &str) = ("lib/cache.ts", "export class Cache { save() {} }");

    #[test_case(
        "import { Store } from './store';\nfunction run(s) { s.save(); }", "Store", "save", Binding::Proven
        ; "an imported owner"
    )]
    #[test_case(
        "import { Store } from './store';\nfunction run(s) { s.save(); }", "Cache", "save", Binding::Absent
        ; "an owner the file never names"
    )]
    #[test_case(
        "function run(store) { store.save(); }", "Store", "save", Binding::Proven
        ; "a receiver spelled for the owner"
    )]
    #[test_case(
        "function run(s: Store) { s.save(); }", "Store", "save", Binding::Proven
        ; "an owner spelled as a type"
    )]
    #[test_case(
        "function run(x) { x.save(); }", "Store", "save", Binding::NameOnly
        ; "a receiver nothing names"
    )]
    #[test_case(
        "function run(items) { items.push(); }", "Store", "push", Binding::Absent
        ; "an array method on a receiver nothing names"
    )]
    fn a_typescript_member_call_binds_on_the_evidence_its_file_holds(
        caller_source: &str,
        owner: &str,
        name: &str,
        expected: Binding,
    ) {
        let (facts, graph) = graph_of(&[STORE_TS, CACHE_TS, ("src/app.ts", caller_source)]);
        let run = node(&facts, "run");
        assert_eq!(binding(&graph, run, owned(&facts, owner, name)), expected);
    }

    #[test_case("src/a.ts", "class Store { save() {} flush() { this.save(); } }" ; "this in typescript")]
    #[test_case("a.py", "class Store:\n    def save(self):\n        pass\n    def flush(self):\n        self.save()\n" ; "self in python")]
    fn a_call_on_the_current_object_binds_its_own_types_method(path: &str, source: &str) {
        let (facts, graph) = graph_of(&[
            (path, source),
            CACHE_TS,
            (
                "lib/cache.py",
                "class Cache:\n    def save(self):\n        pass\n",
            ),
        ]);
        let flush = node(&facts, "flush");
        assert_eq!(
            binding(&graph, flush, owned(&facts, "Store", "save")),
            Binding::Proven
        );
        assert_eq!(
            binding(&graph, flush, owned(&facts, "Cache", "save")),
            Binding::Absent
        );
    }

    #[test_case(
        "base.py",
        "class Base:\n    def save(self):\n        pass\n    def flush(self):\n        self.save()\n",
        "child.py",
        "from base import Base\nclass Mid(Base):\n    pass\nclass Leaf(Mid):\n    def save(self):\n        pass\n"
        ; "python"
    )]
    #[test_case(
        "src/base.ts",
        "export class Base { save() {} flush() { this.save(); } }",
        "src/child.ts",
        "import { Base } from './base';\nclass Mid extends Base {}\nclass Leaf extends Mid { save() {} }"
        ; "typescript"
    )]
    fn a_call_on_the_current_object_reaches_every_override_below_its_type(
        base_path: &str,
        base: &str,
        child_path: &str,
        child: &str,
    ) {
        let (facts, graph) = graph_of(&[(base_path, base), (child_path, child)]);
        let flush = node(&facts, "flush");
        for owner in ["Base", "Leaf"] {
            assert_eq!(
                binding(&graph, flush, owned(&facts, owner, "save")),
                Binding::Proven,
                "{owner}"
            );
        }
    }

    #[test]
    fn an_override_belongs_to_the_subtype_its_file_defines_not_to_its_namesakes() {
        let (facts, graph) = graph_of(&[
            (
                "app/base.py",
                "class Base:\n    def flush(self):\n        self.save()\n",
            ),
            (
                "app/runner.py",
                "from app.base import Base\nclass Runner(Base):\n    def save(self):\n        pass\n",
            ),
            (
                "tests/test_other.py",
                "class Runner:\n    def save(self):\n        pass\n",
            ),
        ]);
        assert_eq!(
            bindings_by_path(&facts, &graph, "flush", "save"),
            [
                ("app/runner.py", Binding::Proven),
                ("tests/test_other.py", Binding::Absent)
            ]
        );
    }

    #[test]
    fn a_call_on_the_current_object_keeps_to_its_own_file_when_that_file_defines_the_method() {
        let (facts, graph) = graph_of(&[
            (
                "src/a.ts",
                "class Store { save() {} flush() { this.save(); } }",
            ),
            ("lib/b.ts", "class Store { save() {} }"),
        ]);
        assert_eq!(
            bindings_by_path(&facts, &graph, "flush", "save"),
            [("lib/b.ts", Binding::Absent), ("src/a.ts", Binding::Proven)]
        );
    }

    #[test_case("import { Labels } from './labels';\nfunction run(m) { m.get(); }", Binding::Absent ; "an owner the file only mentions")]
    #[test_case("function run(labels) { labels.get(); }", Binding::Proven ; "a receiver spelled for the owner")]
    fn a_builtin_method_name_binds_only_on_its_receivers_spelling(
        caller_source: &str,
        expected: Binding,
    ) {
        let (facts, graph) = graph_of(&[
            ("src/labels.ts", "export class Labels { get() {} }"),
            ("src/app.ts", caller_source),
        ]);
        assert_eq!(
            binding(&graph, node(&facts, "run"), owned(&facts, "Labels", "get")),
            expected
        );
    }

    #[test_case("store", "Store", false, true ; "the type lowercased")]
    #[test_case("_userStore", "Store", false, true ; "a prefixed receiver")]
    #[test_case("chatVariables", "ChatVariablesCollection", false, true ; "a part of several words")]
    #[test_case("adapter", "RecordingAdapter", false, false ; "a one word part of a type out of view")]
    #[test_case("arrangement", "IArrangement", true, true ; "an interface in view without its prefix")]
    #[test_case("nodes", "Node", true, false ; "a short receiver the type does not end")]
    #[test_case("threading", "_Threading", true, false ; "a private type")]
    #[test_case("a", "A", true, false ; "a type too short to name")]
    fn a_receiver_names_a_type_by_its_spelling(
        receiver: &str,
        owner: &str,
        owner_in_view: bool,
        expected: bool,
    ) {
        assert_eq!(receiver_names(receiver, owner, owner_in_view), expected);
    }

    #[test_case("adapter", 1 ; "one word")]
    #[test_case("_mcpToolCache", 3 ; "camel case behind an underscore")]
    #[test_case("tool_call_id", 3 ; "snake case")]
    #[test_case("HTTPClient", 1 ; "an acronym run")]
    fn an_identifier_counts_its_words(identifier: &str, expected: usize) {
        assert_eq!(words(identifier), expected);
    }

    #[test]
    fn a_module_receiver_never_names_a_private_type_spelled_like_it() {
        let (facts, graph) = graph_of(&[
            (
                "tests/test_jobs.py",
                "class _Threading:\n    def Event(self):\n        pass\n",
            ),
            (
                "app/jobs.py",
                "import threading\ndef run():\n    threading.Event()\n",
            ),
        ]);
        assert_eq!(
            binding(
                &graph,
                node(&facts, "run"),
                owned(&facts, "_Threading", "Event")
            ),
            Binding::NameOnly
        );
    }

    #[test]
    fn a_class_attribute_is_never_the_target_of_a_member_call() {
        let (facts, graph) = graph_of(&[
            (
                "app/result.py",
                "from typing import Optional\nclass SendResult:\n    error: Optional[str] = None\n",
            ),
            (
                "app/send.py",
                "from app.result import SendResult\ndef run(logger):\n    logger.error()\n",
            ),
        ]);
        assert_eq!(
            binding(
                &graph,
                node(&facts, "run"),
                owned(&facts, "SendResult", "error")
            ),
            Binding::Absent
        );
    }

    #[test_case("def run(utils):\n    utils.helper()\n", Binding::NameOnly ; "a local named like the module")]
    #[test_case("from pkg import utils\ndef run():\n    utils.helper()\n", Binding::Proven ; "the imported module")]
    fn a_python_receiver_names_a_module_only_once_the_file_imports_it(
        caller_source: &str,
        expected: Binding,
    ) {
        let (facts, graph) = graph_of(&[
            ("pkg/utils.py", "def helper():\n    pass\n"),
            ("app/main.py", caller_source),
        ]);
        assert_eq!(
            binding(&graph, node(&facts, "run"), node(&facts, "helper")),
            expected
        );
    }

    #[test_case("import { CompletionItem } from './item';\nfunction run() { Promise.resolve(); }" ; "a mentioned owner")]
    #[test_case("function run() { console.resolve(); }" ; "a module named like the global")]
    fn a_javascript_global_receiver_never_reaches_the_tree(caller_source: &str) {
        let (facts, graph) = graph_of(&[
            (
                "src/item.ts",
                "export class CompletionItem { resolve() {} }",
            ),
            ("src/console.ts", "export function resolve() {}"),
            ("src/app.ts", caller_source),
        ]);
        let run = node(&facts, "run");
        for resolve in facts
            .definitions
            .iter()
            .filter(|definition| definition.name == "resolve")
        {
            assert_eq!(binding(&graph, run, resolve.node), Binding::Absent);
        }
    }

    #[test_case("fn f(store: &Store) {", "store", Some("Store") ; "a reference")]
    #[test_case("pub(crate) fn f(&self, mut store: &'a mut crate::db::Store) -> Self {", "store", Some("Store") ; "a mutable path behind a lifetime")]
    #[test_case("fn f<F: Fn(u32) -> u32>(map: F, store: Arc<Box<Store>>) {", "store", Some("Store") ; "smart pointers after a generic closure")]
    #[test_case("fn f(items: Vec<Store>) {", "items", Some("Vec") ; "a container")]
    #[test_case("fn f(writer: impl Write) {", "writer", None ; "an impl trait")]
    #[test_case("fn f(writer: &mut dyn Write) {", "writer", None ; "a trait object")]
    #[test_case("fn f(other: Store) {", "store", None ; "a parameter the signature does not name")]
    #[test_case("fn f(store: Sto…", "store", None ; "a cut signature")]
    fn a_rust_signature_types_its_parameters(
        signature: &str,
        parameter: &str,
        expected: Option<&str>,
    ) {
        assert_eq!(parameter_type(signature, parameter), expected);
    }

    #[test_case("Store", [Binding::Proven, Binding::Absent] ; "a type owning one target")]
    #[test_case("Ledger", [Binding::Proven, Binding::Proven] ; "a type owning no target")]
    fn a_typed_rust_parameter_only_narrows_a_call_to_its_types_method(
        parameter_type: &str,
        expected: [Binding; 2],
    ) {
        let (facts, graph) = graph_of(&[
            (
                "src/store.rs",
                "pub struct Store;\nimpl Store { pub fn save(&self) {} }\n",
            ),
            (
                "src/cache.rs",
                "pub struct Cache;\nimpl Cache { pub fn save(&self) {} }\n",
            ),
            (
                "src/app.rs",
                &format!(
                    "use crate::{{cache::Cache, store::Store}};\nfn run(store: &{parameter_type}) {{ store.save(); }}\n"
                ),
            ),
        ]);
        let run = node(&facts, "run");
        assert_eq!(
            [
                binding(&graph, run, owned(&facts, "Store", "save")),
                binding(&graph, run, owned(&facts, "Cache", "save"))
            ],
            expected
        );
    }

    #[test_case("fn run() { format!(\"x\"); }", Binding::Absent, Binding::Absent ; "a macro the tree does not define")]
    #[test_case("fn run() { trace!(\"x\"); }", Binding::Absent, Binding::Proven ; "a macro the tree defines")]
    #[test_case("use tracing::trace;\nfn run() { trace!(\"x\"); }", Binding::Absent, Binding::Absent ; "a macro imported from outside the tree")]
    #[test_case("fn run() { tracing::trace!(\"x\"); }", Binding::Absent, Binding::Absent ; "a macro qualified by an outside crate")]
    #[test_case("fn run() { crate::trace!(\"x\"); }", Binding::Absent, Binding::Proven ; "a macro qualified by this crate")]
    #[test_case("fn run() { format(); trace(); }", Binding::Proven, Binding::Absent ; "function calls")]
    fn a_rust_macro_invocation_reaches_only_a_macro(
        caller_source: &str,
        format_binding: Binding,
        trace_binding: Binding,
    ) {
        let (facts, graph) = graph_of(&[
            ("src/fmt.rs", "pub fn format() {}\n"),
            ("src/log.rs", "macro_rules! trace { ($($t:tt)*) => {}; }\n"),
            ("src/app.rs", caller_source),
        ]);
        let run = node(&facts, "run");
        assert_eq!(
            [
                binding(&graph, run, node(&facts, "format")),
                binding(&graph, run, node(&facts, "trace"))
            ],
            [format_binding, trace_binding]
        );
    }

    #[test_case(&[
        ("pkg/__init__.py", "from .impl import helper\n"),
        ("pkg/impl.py", "def helper(): pass\n"),
        ("app/main.py", "import pkg\ndef run():\n    pkg.helper()\n"),
        ("other/unrelated.py", "def helper(): pass\n"),
    ], "pkg/impl.py" ; "a member of a python package")]
    #[test_case(&[
        ("pkg/__init__.py", "from .impl import helper\n"),
        ("pkg/impl.py", "def helper(): pass\n"),
        ("app/main.py", "from pkg import helper\ndef run():\n    helper()\n"),
        ("other/unrelated.py", "def helper(): pass\n"),
    ], "pkg/impl.py" ; "a name imported from a python package")]
    #[test_case(&[
        ("web/lib/index.ts", "export { helper } from './a';\n"),
        ("web/lib/a.ts", "export function helper() {}\n"),
        ("web/main.ts", "import { helper } from './lib';\nfunction run() { helper(); }\n"),
        ("other/unrelated.ts", "export function helper() {}\n"),
    ], "web/lib/a.ts" ; "a name a typescript barrel exports")]
    #[test_case(&[
        ("web/lib/index.ts", "export * from './a';\n"),
        ("web/lib/a.ts", "export function helper() {}\n"),
        ("web/main.ts", "import { helper } from './lib';\nfunction run() { helper(); }\n"),
        ("other/unrelated.ts", "export function helper() {}\n"),
    ], "web/lib/a.ts" ; "a name a typescript barrel exports among all")]
    fn a_call_through_a_re_export_binds_the_definition(files: &[(&str, &str)], target: &str) {
        let (facts, graph) = graph_of(files);
        let run = node(&facts, "run");
        for definition in facts.definitions.iter().filter(|it| it.name == "helper") {
            let path = facts.path_of(definition.node).expect("a path");
            let expected = if path == target {
                Binding::Proven
            } else {
                Binding::Absent
            };
            assert_eq!(binding(&graph, run, definition.node), expected, "{path}");
        }
    }

    #[test_case(&[
        ("src/a.rs", "pub fn helper() {}"),
        ("src/b.rs", "pub fn helper() {}"),
        ("src/main.rs", "use crate::a::helper as h;\nfn run() { h(); }"),
    ], &[("src/a.rs", Binding::Proven), ("src/b.rs", Binding::Absent)] ; "a rust function")]
    #[test_case(&[
        ("src/a.rs", "pub fn helper() {}"),
        ("src/b.rs", "pub fn helper() {}"),
        ("src/main.rs", "use crate::a::{other, helper as h};\nfn run() { h(); }"),
    ], &[("src/a.rs", Binding::Proven), ("src/b.rs", Binding::Absent)] ; "a rust function in a brace group")]
    #[test_case(&[
        ("src/a.rs", "pub fn helper() {}"),
        ("src/main.rs", "use crate::a::helper as h;\nfn helper() {}\nfn run() { h(); }"),
    ], &[("src/a.rs", Binding::Proven), ("src/main.rs", Binding::Absent)] ; "a rust function the file defines too")]
    #[test_case(&[
        ("src/a.rs", "pub struct Widget;\nimpl Widget { pub fn helper() {} }"),
        ("src/b.rs", "pub struct Other;\nimpl Other { pub fn helper() {} }"),
        ("src/main.rs", "use crate::a::Widget as W;\nfn run() { W::helper(); }"),
    ], &[("src/a.rs", Binding::Proven), ("src/b.rs", Binding::Absent)] ; "a rust type")]
    #[test_case(&[
        ("src/graph/a.rs", "pub fn helper() {}"),
        ("src/session/a.rs", "pub fn helper() {}"),
        ("app/main.rs", "use crate::session::a::helper as h;\nfn run() { h(); }"),
    ], &[("src/graph/a.rs", Binding::Absent), ("src/session/a.rs", Binding::Proven)] ; "a rust function in one of two modules of a name")]
    #[test_case(&[
        ("src/a.rs", "mod tests { pub fn helper() {} }"),
        ("src/b.rs", "mod tests { pub fn helper() {} }"),
        ("src/main.rs", "use crate::a::{other, tests as t};\nfn run() { t::helper(); }"),
    ], &[("src/a.rs", Binding::Proven), ("src/b.rs", Binding::Absent)] ; "a rust module inside a file")]
    #[test_case(&[
        ("src/a/one.rs", "pub fn helper() {}"),
        ("src/b.rs", "pub fn helper() {}"),
        ("src/main.rs", "use crate::a::helper as h;\nfn run() { h(); }"),
    ], &[("src/a/one.rs", Binding::Proven), ("src/b.rs", Binding::Absent)] ; "a rust function below the module that re exports it")]
    #[test_case(&[
        ("src/a/one.rs", "pub fn helper() {}"),
        ("src/a/two.rs", "pub fn helper() {}"),
        ("src/main.rs", "use crate::a::helper as h;\nfn run() { h(); }"),
    ], &[("src/a/one.rs", Binding::Absent), ("src/a/two.rs", Binding::Absent)] ; "two rust functions equally near")]
    #[test_case(&[
        ("web/a.ts", "export function helper() {}"),
        ("web/b.ts", "export function helper() {}"),
        ("web/main.ts", "import { helper as h } from './a';\nfunction run() { h(); }"),
    ], &[("web/a.ts", Binding::Proven), ("web/b.ts", Binding::Absent)] ; "a typescript function")]
    #[test_case(&[
        ("web/a.ts", "export function helper() {}"),
        ("web/b.ts", "export function helper() {}"),
        ("web/main.ts", "import * as a from './a';\nfunction run() { a.helper(); }"),
    ], &[("web/a.ts", Binding::Proven), ("web/b.ts", Binding::Absent)] ; "a typescript namespace")]
    #[test_case(&[
        ("web/a.ts", "function inner() {}\nfunction helper() {}\nexport { helper as shared };"),
        ("web/b.ts", "export function helper() {}"),
        ("web/main.ts", "import { shared } from './a';\nfunction run() { shared(); }"),
    ], &[("web/a.ts", Binding::Proven), ("web/b.ts", Binding::Absent)] ; "a typescript export")]
    #[test_case(&[
        ("pkg/a.py", "def helper(): pass\n"),
        ("pkg/b.py", "def helper(): pass\n"),
        ("pkg/main.py", "from pkg.a import helper as h\ndef run():\n    h()\n"),
    ], &[("pkg/a.py", Binding::Proven), ("pkg/b.py", Binding::Absent)] ; "a python function")]
    #[test_case(&[
        ("pkg/a.py", "def helper(): pass\n"),
        ("pkg/b.py", "def helper(): pass\n"),
        ("pkg/main.py", "import pkg.a as m\ndef run():\n    m.helper()\n"),
    ], &[("pkg/a.py", Binding::Proven), ("pkg/b.py", Binding::Absent)] ; "a python module")]
    #[test_case(&[
        ("app/x/A.kt", "package app.x\nfun helper() {}\n"),
        ("app/y/B.kt", "package app.y\nfun helper() {}\n"),
        ("app/Main.kt", "package app\nimport app.x.helper as h\nfun run() { h() }\n"),
    ], &[("app/x/A.kt", Binding::Proven), ("app/y/B.kt", Binding::Absent)] ; "a kotlin function")]
    #[test_case(&[
        ("src/a.rs", "pub fn helper() {}"),
        ("src/main.rs", "use serde::helper as h;\nfn run() { h(); }"),
    ], &[("src/a.rs", Binding::Absent)] ; "a rust crate outside the tree")]
    #[test_case(&[
        ("lua/src/base64.rs", ""),
        ("serve/src/push.rs", "pub fn helper() {}"),
        ("serve/src/main.rs", "use base64::engine::helper as h;\nfn run() { h(); }"),
    ], &[("serve/src/push.rs", Binding::Absent)] ; "a rust crate named like a file of the tree")]
    #[test_case(&[
        ("src/a.rs", "pub fn helper() {}"),
        ("src/main.rs", "enum Lit { helper(u8) }\nuse Lit::helper as h;\nfn run() { h(1); }"),
    ], &[("src/a.rs", Binding::Absent)] ; "a rust enum variant")]
    #[test_case(&[
        ("src/a.rs", "pub fn helper() {}"),
        ("src/main.rs", "use outside::{a::helper as h};\nfn run() { h(); }"),
    ], &[("src/a.rs", Binding::Absent)] ; "a rust crate outside the tree with a module named like one inside")]
    #[test_case(&[
        ("work/crates/files/src/lib.rs", "pub fn helper() {}"),
        ("work/crates/other/src/lib.rs", "pub fn helper() {}"),
        ("app/src/main.rs", "use work_files::helper as h;\nfn run() { h(); }"),
    ], &[("work/crates/files/src/lib.rs", Binding::Proven), ("work/crates/other/src/lib.rs", Binding::Absent)] ; "a rust crate in a directory without its prefix")]
    #[test_case(&[
        ("crates/terminal/src/lib.rs", "pub fn helper() {}"),
        ("app/src/main.rs", "use alacritty_terminal::helper as h;\nfn run() { h(); }"),
    ], &[("crates/terminal/src/lib.rs", Binding::Absent)] ; "a rust crate outside the tree that ends like one inside")]
    #[test_case(&[
        ("web/a.ts", "export function helper() {}"),
        ("web/main.ts", "import { helper as h } from 'outside';\nfunction run() { h(); }"),
    ], &[("web/a.ts", Binding::Absent)] ; "a typescript package outside the tree")]
    #[test_case(&[
        ("pkg/a.py", "def helper(): pass\n"),
        ("pkg/main.py", "from outside import helper as h\ndef run():\n    h()\n"),
    ], &[("pkg/a.py", Binding::Absent)] ; "a python package outside the tree")]
    #[test_case(&[
        ("app/x/A.kt", "package app.x\nfun helper() {}\n"),
        ("app/Main.kt", "package app\nimport org.outside.helper as h\nfun run() { h() }\n"),
    ], &[("app/x/A.kt", Binding::Absent)] ; "a kotlin package outside the tree")]
    fn a_call_through_a_renamed_import_binds_the_original(
        files: &[(&str, &str)],
        expected: &[(&str, Binding)],
    ) {
        let (facts, graph) = graph_of(files);
        assert_eq!(bindings_by_path(&facts, &graph, "run", "helper"), expected);
    }

    #[test]
    fn a_file_that_defines_the_name_it_imports_calls_its_own() {
        let (facts, graph) = graph_of(&[
            ("web/a.ts", "export function helper() {}"),
            (
                "web/main.ts",
                "import { helper as h } from './a';\nfunction h() {}\nfunction run() { h(); }",
            ),
        ]);
        let run = node(&facts, "run");
        assert_eq!(binding(&graph, run, node(&facts, "h")), Binding::Proven);
        assert_eq!(
            binding(&graph, run, node(&facts, "helper")),
            Binding::Absent
        );
    }

    #[test_case(&[
        ("web/a/index.ts", "export * from '../b';"),
        ("web/b/index.ts", "export * from '../a';"),
    ] ; "barrels that export each other")]
    #[test_case(&[
        ("web/a/index.ts", "export * from './one';\nexport * from './two';"),
        ("web/a/one.ts", "export function helper() {}"),
        ("web/a/two.ts", "export function helper() {}"),
    ] ; "a barrel with two of the name")]
    fn an_import_that_ends_at_no_one_definition_resolves_as_the_plain_name(
        modules: &[(&str, &str)],
    ) {
        const ELSEWHERE: (&str, &str) = ("other/c.ts", "export function helper() {}");
        let bindings = |import: &str| {
            let main = format!("{import}\nfunction run() {{ helper(); }}");
            let mut files = modules.to_vec();
            files.extend([ELSEWHERE, ("web/main.ts", main.as_str())]);
            let (facts, graph) = graph_of(&files);
            bindings_by_path(&facts, &graph, "run", "helper")
                .into_iter()
                .map(|(path, binding)| (path.to_owned(), binding))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            bindings("import { helper } from './a';"),
            bindings("import { helper } from 'outside';")
        );
    }

    #[test]
    fn a_resolver_within_a_tree_follows_the_trees_re_exports() {
        let caller = (
            "app/main.py",
            "from pkg import helper\ndef run():\n    helper()\n",
        );
        let target = ("pkg/impl.py", "def helper(): pass\n");
        let unrelated = ("other/unrelated.py", "def helper(): pass\n");
        let barrel = ("pkg/__init__.py", "from .impl import helper\n");
        let (tree, _) = graph_of(&[caller, target, unrelated, barrel]);
        let (part, _) = graph_of(&[caller, target, unrelated]);
        let reference = part
            .references
            .iter()
            .find(|reference| reference.kind == ReferenceKind::Call)
            .expect("a call");
        let defined = part
            .definitions
            .iter()
            .find(|definition| part.path_of(definition.node) == Some(target.0))
            .expect("a definition");
        assert_eq!(
            Resolver::within(&part, &Resolver::new(&tree)).resolve_reference(&part, reference),
            Resolution::Bound {
                tier: ResolutionTier::Precise,
                targets: vec![defined.node],
                name_only: false,
            }
        );
    }

    #[test_case("fn run(x: u32) { drop(x); }", &[("src/pool.rs", Binding::Absent)] ; "the prelude")]
    #[test_case(
        "fn drop(x: u32) {}\nfn run(x: u32) { drop(x); }",
        &[("src/app.rs", Binding::Proven), ("src/pool.rs", Binding::Absent)]
        ; "a drop the file defines"
    )]
    fn a_rust_prelude_call_binds_only_a_definition_in_its_own_file(
        caller_source: &str,
        expected: &[(&str, Binding)],
    ) {
        let (facts, graph) = graph_of(&[
            ("src/pool.rs", "pub fn drop(x: u32) {}\n"),
            ("src/app.rs", caller_source),
        ]);
        assert_eq!(bindings_by_path(&facts, &graph, "run", "drop"), expected);
    }

    #[test_case("pkg/utils.py" ; "a module file")]
    #[test_case("pkg/utils/__init__.py" ; "a package")]
    fn a_python_call_through_a_module_binds_its_function(path: &str) {
        let (facts, graph) = graph_of(&[
            (path, "def helper():\n    pass\n"),
            (
                "app/main.py",
                "from pkg import utils\ndef run():\n    utils.helper()\n",
            ),
        ]);
        assert_eq!(
            binding(&graph, node(&facts, "run"), node(&facts, "helper")),
            Binding::Proven
        );
    }

    #[test_case("def run():\n    len([])\n", Binding::Absent ; "the builtin")]
    #[test_case("def len(x):\n    pass\ndef run():\n    len([])\n", Binding::Proven ; "a len the file defines")]
    fn a_python_bare_builtin_call_binds_only_a_definition_in_its_own_file(
        caller_source: &str,
        expected: Binding,
    ) {
        let (facts, graph) = graph_of(&[
            ("lib/sizes.py", "def len(x):\n    pass\n"),
            ("app/main.py", caller_source),
        ]);
        let run = node(&facts, "run");
        let local = facts
            .definitions
            .iter()
            .find(|definition| {
                definition.name == "len" && facts.path_of(definition.node) == Some("app/main.py")
            })
            .map(|definition| definition.node);
        let elsewhere = facts
            .definitions
            .iter()
            .find(|definition| {
                definition.name == "len" && facts.path_of(definition.node) == Some("lib/sizes.py")
            })
            .expect("lib len")
            .node;
        assert_eq!(binding(&graph, run, elsewhere), Binding::Absent);
        assert_eq!(
            local.map_or(Binding::Absent, |local| binding(&graph, run, local)),
            expected
        );
    }

    #[test]
    fn tier_one_prefers_a_definition_in_the_same_file() {
        let (facts, graph) = graph_of(&[
            ("a.rs", "fn target() {}\nfn caller() { target(); }"),
            ("b.rs", "fn target() {}"),
        ]);
        let caller = node(&facts, "caller");
        let local = facts
            .definitions
            .iter()
            .find(|definition| {
                definition.name == "target" && facts.path_of(definition.node) == Some("a.rs")
            })
            .expect("local target")
            .node;
        let remote = facts
            .definitions
            .iter()
            .find(|definition| {
                definition.name == "target" && facts.path_of(definition.node) == Some("b.rs")
            })
            .expect("remote target")
            .node;
        assert!(has_edge(&graph, caller, local));
        assert!(!has_edge(&graph, caller, remote));
    }

    #[test]
    fn tier_two_prefers_the_same_directory_over_a_distant_definition() {
        let (facts, graph) = graph_of(&[
            ("src/a.rs", "fn caller() { target(); }"),
            ("src/b.rs", "fn target() {}"),
            ("other/c.rs", "fn target() {}"),
        ]);
        let caller = node(&facts, "caller");
        let near = facts
            .definitions
            .iter()
            .find(|definition| {
                definition.name == "target" && facts.path_of(definition.node) == Some("src/b.rs")
            })
            .expect("near")
            .node;
        let far = facts
            .definitions
            .iter()
            .find(|definition| {
                definition.name == "target" && facts.path_of(definition.node) == Some("other/c.rs")
            })
            .expect("far")
            .node;
        assert!(has_edge(&graph, caller, near));
        assert!(!has_edge(&graph, caller, far));
    }

    #[test]
    fn tier_three_accepts_a_unique_global_definition() {
        let (facts, graph) = graph_of(&[
            ("src/a.rs", "fn caller() { faraway(); }"),
            ("other/b.rs", "fn faraway() {}"),
        ]);
        assert!(has_edge(
            &graph,
            node(&facts, "caller"),
            node(&facts, "faraway")
        ));
    }

    #[test]
    fn tier_four_drops_the_edge_rather_than_inventing_a_node() {
        let (facts, graph) = graph_of(&[("a.rs", "fn caller() { nowhere_defined(); }")]);
        assert_eq!(graph.edge_count(), 0);
        assert_eq!(graph.diagnostics.unresolved, 1);
        assert_eq!(graph.node_count(), facts.definitions.len());
    }

    #[test]
    fn an_ambiguous_name_splits_weight_rather_than_picking_a_winner() {
        // Two same-directory candidates. Both get an edge, each at half the confidence, and the
        // ambiguity is counted so the caller can see the graph was unsure.
        let (facts, graph) = graph_of(&[
            ("src/a.rs", "fn caller() { target(); }"),
            ("src/b.rs", "fn target() {}"),
            ("src/c.rs", "fn target() {}"),
        ]);
        let caller = node(&facts, "caller");
        let targets: Vec<_> = facts
            .definitions
            .iter()
            .filter(|definition| definition.name == "target")
            .map(|definition| definition.node)
            .collect();
        assert_eq!(targets.len(), 2);
        for target in &targets {
            assert!(has_edge(&graph, caller, *target));
            let weight = graph
                .in_edges(*target)
                .find(|(source, _)| *source == caller)
                .expect("edge")
                .1;
            assert!(
                (weight - ResolutionTier::SameDirectory.confidence() / 2.0).abs() < 1e-9,
                "expected a halved weight, got {weight}"
            );
        }
        assert_eq!(graph.diagnostics.ambiguous, 1);
        assert_eq!(graph.diagnostics.ambiguity_by_node.get(&caller), Some(&1));
    }

    #[test]
    fn a_self_loop_is_dropped_because_it_is_a_rank_sink() {
        let (_, graph) = graph_of(&[("a.rs", "fn recurse(n: u32) { recurse(n - 1); }")]);
        assert_eq!(graph.edge_count(), 0);
        assert_eq!(graph.diagnostics.self_loops_dropped, 1);
    }

    #[test]
    fn repeated_calls_raise_the_weight_sublinearly() {
        let (facts, single) = graph_of(&[("a.rs", "fn t() {}\nfn c() { t(); }")]);
        let (_, quadruple) = graph_of(&[("a.rs", "fn t() {}\nfn c() { t(); t(); t(); t(); }")]);
        let caller = node(&facts, "c");
        let target = node(&facts, "t");
        let weight = |graph: &Graph| {
            graph
                .in_edges(target)
                .find(|(source, _)| *source == caller)
                .expect("edge")
                .1
        };
        let one = weight(&single);
        let four = weight(&quadruple);
        // sqrt(4) == 2, so four calls is twice one call, not four times.
        assert!((four - one * 2.0).abs() < 1e-9, "{one} -> {four}");
    }

    #[test]
    fn an_over_common_name_is_deboosted_where_it_still_resolves() {
        // The deboost only matters when the reference resolves anyway. The caller's own file
        // defines `new`, so tier one answers it; the weight is halved because the name says almost
        // nothing about which `new` was meant.
        let mut files: Vec<(String, String)> = (0..OVER_COMMON_DEFINITIONS)
            .map(|index| (format!("d{index}/m.rs"), "fn new() {}".to_owned()))
            .collect();
        files.push((
            "caller/c.rs".to_owned(),
            "fn new() {}\nfn c() { new(); }".to_owned(),
        ));
        let borrowed: Vec<(&str, &str)> = files
            .iter()
            .map(|(path, source)| (path.as_str(), source.as_str()))
            .collect();
        let (facts, graph) = graph_of(&borrowed);

        let caller = node(&facts, "c");
        let local = facts
            .definitions
            .iter()
            .find(|definition| {
                definition.name == "new" && facts.path_of(definition.node) == Some("caller/c.rs")
            })
            .expect("local new")
            .node;
        let weight = graph
            .in_edges(local)
            .find(|(source, _)| *source == caller)
            .expect("edge")
            .1;
        let undeboosted = ResolutionTier::SameFile.confidence();
        assert!(
            (weight - undeboosted * OVER_COMMON_DEBOOST).abs() < 1e-9,
            "expected the over-common deboost, got {weight} against a base of {undeboosted}"
        );
    }

    #[test]
    fn a_private_name_is_deboosted() {
        let (facts, graph) = graph_of(&[("a.rs", "fn _helper() {}\nfn c() { _helper(); }")]);
        let weight = graph
            .in_edges(node(&facts, "_helper"))
            .find(|(source, _)| *source == node(&facts, "c"))
            .expect("edge")
            .1;
        assert!(
            (weight - ResolutionTier::SameFile.confidence() * PRIVATE_DEBOOST).abs() < 1e-9,
            "expected the private deboost, got {weight}"
        );
    }

    #[test]
    fn many_indistinguishable_globals_are_unresolved_rather_than_sprayed() {
        let files: Vec<(String, String)> = (0..OVER_COMMON_DEFINITIONS)
            .map(|index| (format!("d{index}/m.rs"), "fn new() {}".to_owned()))
            .chain(std::iter::once((
                "caller/c.rs".to_owned(),
                "fn c() { new(); }".to_owned(),
            )))
            .collect();
        let borrowed: Vec<(&str, &str)> = files
            .iter()
            .map(|(path, source)| (path.as_str(), source.as_str()))
            .collect();
        let (_, graph) = graph_of(&borrowed);
        // Nothing distinguishes sixteen same-language globals, so no edge is minted at all.
        // Splitting across every candidate would spray weight over unrelated files and read as
        // sixteen real relationships.
        assert_eq!(graph.diagnostics.unresolved, 1);
        assert_eq!(graph.edge_count(), 0);
    }

    #[test]
    fn a_config_key_never_answers_a_code_call() {
        let (_, graph) = graph_of(&[
            ("Cargo.toml", "[build]\nname = \"x\"\n"),
            ("a.rs", "fn c() { build(); }"),
        ]);
        assert_eq!(graph.edge_count(), 0);
    }

    #[test_case("a.c", "b.h" ; "c resolves a header")]
    #[test_case("a.cu", "b.cpp" ; "cuda resolves cpp")]
    #[test_case("a.cpp", "b.cu" ; "cpp resolves cuda")]
    #[test_case("a.cu", "b.c" ; "cuda resolves c")]
    #[test_case("a.m", "b.h" ; "objc resolves a header")]
    fn a_c_family_call_resolves_across_the_family(caller_path: &str, callee_path: &str) {
        let (facts, graph) = graph_of(&[
            (caller_path, "void caller(void) { shared_helper(); }"),
            (callee_path, "void shared_helper(void) {}"),
        ]);
        assert!(has_edge(
            &graph,
            node(&facts, "caller"),
            node(&facts, "shared_helper")
        ));
    }

    #[test_case("__global__ void scale(float* d) {}\nvoid run(float* d) { scale<<<1, 32>>>(d); }" ; "a kernel launch")]
    #[test_case("template <int N> __global__ void scale(float* d) {}\nvoid run(float* d) { scale<32><<<1, 32>>>(d); }" ; "a templated kernel launch")]
    fn a_cuda_kernel_launch_is_a_call_edge(source: &str) {
        let (facts, graph) = graph_of(&[("kernels.cu", source)]);
        assert!(has_edge(&graph, node(&facts, "run"), node(&facts, "scale")));
    }

    #[test]
    fn an_objc_message_send_is_a_call_edge() {
        let (facts, graph) = graph_of(&[(
            "Canvas.m",
            "@implementation Canvas\n- (void)run { [self drawInContext:nil]; }\n- (void)drawInContext:(id)context {}\n@end\n",
        )]);
        assert!(has_edge(
            &graph,
            node(&facts, "run"),
            node(&facts, "drawInContext")
        ));
    }

    #[test]
    fn a_cmake_command_invocation_is_a_call_edge() {
        let (facts, graph) = graph_of(&[
            (
                "CMakeLists.txt",
                "function(canvas_add_test name)\n  add_executable(${name} a.c)\n  canvas_warn(${name})\nendfunction()\n",
            ),
            (
                "cmake/warn.cmake",
                "macro(canvas_warn target)\nendmacro()\n",
            ),
        ]);
        assert!(has_edge(
            &graph,
            node(&facts, "canvas_add_test"),
            node(&facts, "canvas_warn")
        ));
    }

    #[test]
    fn csr_rows_are_contiguous_and_offsets_are_monotonic() {
        let (facts, graph) = graph_of(&[(
            "a.rs",
            "fn t() {}\nfn one() { t(); }\nfn two() { t(); }\nfn three() { t(); }",
        )]);
        assert_eq!(graph.row_offsets.len(), facts.definitions.len() + 1);
        for window in graph.row_offsets.windows(2) {
            assert!(window[0] <= window[1], "row offsets must be non-decreasing");
        }
        assert_eq!(
            *graph.row_offsets.last().expect("offsets"),
            u32::try_from(graph.edge_count()).expect("fits")
        );
        let target = node(&facts, "t");
        assert_eq!(graph.in_edges(target).count(), 3);
        let sources: Vec<_> = graph.in_edges(target).map(|(source, _)| source).collect();
        let mut sorted = sources.clone();
        sorted.sort_unstable();
        assert_eq!(sources, sorted, "in-edges must be laid out in source order");
    }

    #[test]
    fn dangling_marks_every_symbol_with_no_outgoing_edge() {
        let (facts, graph) = graph_of(&[("a.rs", "fn leaf() {}\nfn caller() { leaf(); }")]);
        assert!(graph.dangling[node(&facts, "leaf") as usize]);
        assert!(!graph.dangling[node(&facts, "caller") as usize]);
    }

    fn reference_named<'facts>(facts: &'facts Facts, path: &str, name: &str) -> &'facts Reference {
        facts
            .references
            .iter()
            .find(|reference| {
                reference.name == name
                    && facts.file(reference.file).map(|file| file.path.as_str()) == Some(path)
            })
            .unwrap_or_else(|| panic!("no reference to {name} in {path}"))
    }

    #[test_case("app.py", "def helper():\n    pass\n\nhelper()\n" ; "python_module_scope")]
    #[test_case("app.ts", "function helper() {}\nhelper();\n" ; "typescript_module_scope")]
    fn a_file_scope_reference_resolves_without_a_caller(path: &str, source: &str) {
        let (facts, graph) = graph_of(&[(path, source)]);
        let reference = reference_named(&facts, path, "helper");
        assert_eq!(reference.enclosing, None);
        assert_eq!(
            graph.edge_count(),
            0,
            "a file-scope call is still not an edge"
        );
        assert_eq!(
            Resolver::new(&facts).resolve_reference(&facts, reference),
            Resolution::Bound {
                tier: ResolutionTier::SameFile,
                targets: vec![node(&facts, "helper")],
                name_only: false,
            }
        );
    }

    #[test]
    fn a_member_guess_resolves_as_name_only() {
        let (facts, _) = graph_of(&[
            (
                "src/w.rs",
                "pub struct Widget;\nimpl Widget { pub fn render(&self) {} }",
            ),
            ("src/c.rs", "fn caller(x: Thing) { x.render(); }"),
        ]);
        let reference = reference_named(&facts, "src/c.rs", "render");
        assert_eq!(
            Resolver::new(&facts).resolve_reference(&facts, reference),
            Resolution::Bound {
                tier: ResolutionTier::SameDirectory,
                targets: vec![owned(&facts, "Widget", "render")],
                name_only: true,
            }
        );
    }

    #[test]
    fn a_resolver_within_a_tree_reads_the_trees_modules() {
        let caller = (
            "app/src/main.rs",
            "use my_lib::helper;\nfn caller() { helper(); }",
        );
        let helper = ("vendor/helper.rs", "pub fn helper() {}");
        let (tree, _) = graph_of(&[caller, helper, ("crates/my-lib/src/lib.rs", "")]);
        let (part, _) = graph_of(&[caller, helper]);
        let reference = reference_named(&part, caller.0, "helper");

        assert_eq!(
            Resolver::new(&part).resolve_reference(&part, reference),
            Resolution::Declined
        );
        assert_eq!(
            Resolver::within(&part, &Resolver::new(&tree)).resolve_reference(&part, reference),
            Resolution::Bound {
                tier: ResolutionTier::UniqueGlobal,
                targets: vec![node(&part, "helper")],
                name_only: false,
            }
        );
    }

    #[test]
    fn every_edge_the_graph_holds_is_what_the_public_resolver_answers() {
        let files = [
            ("src/lib.rs", include_str!("lib.rs")),
            ("src/resolve.rs", include_str!("resolve.rs")),
            ("src/extract.rs", include_str!("extract.rs")),
            ("src/ingest.rs", include_str!("ingest.rs")),
        ];
        let (facts, graph) = graph_of(&files);
        let resolver = Resolver::new(&facts);
        for reference in &facts.references {
            let (ReferenceKind::Call, Some(source)) = (reference.kind, reference.enclosing) else {
                continue;
            };
            if let Resolution::Bound { targets, .. } = resolver.resolve_reference(&facts, reference)
            {
                for target in targets.into_iter().filter(|&target| target != source) {
                    assert!(
                        graph
                            .call_sites(source, target)
                            .iter()
                            .any(|site| site.byte == reference.byte),
                        "{} at line {} has no edge",
                        reference.name,
                        reference.line
                    );
                }
            }
        }
    }

    #[test]
    fn references_to_finds_calls_at_any_scope_and_skips_other_targets() {
        let (facts, _) = graph_of(&[
            (
                "src/a.py",
                "def target():\n    pass\n\ndef caller():\n    target()\n\ntarget()\n",
            ),
            ("lib/b.py", "def target():\n    pass\n\ntarget()\n"),
        ]);
        let local = facts
            .definitions
            .iter()
            .find(|definition| {
                definition.name == "target" && facts.path_of(definition.node) == Some("src/a.py")
            })
            .expect("local target")
            .node;
        let matches = Resolver::new(&facts).references_to(&facts, local);
        let lines: Vec<usize> = matches
            .iter()
            .map(|found| facts.references[found.reference].line)
            .collect();
        assert_eq!(lines, [5, 7]);
        assert!(
            matches
                .iter()
                .all(|found| found.tier == ResolutionTier::SameFile && !found.name_only)
        );
    }

    #[test_case(0, None ; "before_the_name")]
    #[test_case(4, Some("open") ; "at_the_name_start")]
    #[test_case(8, Some("open") ; "just_past_the_name")]
    fn reference_at_finds_the_name_under_an_offset(offset: usize, expected: Option<&str>) {
        let (facts, _) = graph_of(&[("a.py", "obj.open()\n")]);
        let found = facts
            .reference_at(0, offset)
            .map(|index| facts.references[index].name.as_str());
        assert_eq!(found, expected);
    }

    #[test]
    fn resolution_is_byte_identical_across_repeated_runs() {
        // A HashMap accumulator has no reproducible iteration order, so the CSR is built from a
        // sorted edge list. Without that sort this test fails intermittently, which is the worst
        // possible way for a determinism bug to present.
        let files = [
            ("src/lib.rs", include_str!("lib.rs")),
            ("src/resolve.rs", include_str!("resolve.rs")),
            ("src/extract.rs", include_str!("extract.rs")),
        ];
        let shape = || {
            let (_, graph) = graph_of(&files);
            format!(
                "{:?}|{:?}|{:?}",
                graph.row_offsets, graph.col_indices, graph.values
            )
        };
        let first = shape();
        for _ in 0..4 {
            assert_eq!(first, shape());
        }
    }
}
