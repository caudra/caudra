//! Turns one parsed file into definitions and references.
//!
//! Extraction is query-driven. The tags query names what it found; this module gives each capture a
//! span, a name, an enclosing definition, and structural metrics. It never walks a language-specific
//! AST shape, so a grammar bump changes a query file rather than this code.
//!
//! Documentation is the one exception, because no tags query can express "the comments directly
//! above". It reads shapes every grammar shares: comment nodes by kind, the sibling order, and a
//! short list of wrapper statements. Which comments count as documentation is a per-language table.
//!
//! The tree is dropped as soon as facts are extracted. A whole-repository parse that retained trees
//! would not fit any bound worth committing to.

use std::collections::{BTreeSet, HashMap};
use std::iter::successors;

use workcell_source_languages::{CaptureRole, Language, LanguageFamily, ReferenceKind, SymbolKind};
use workcell_syntax_runtime::abi::Status;
use workcell_syntax_runtime::{
    Node, ParseOptions, Query, QueryMatch, QueryOptions, SyntaxError as ParseError, SyntaxRuntime,
    SyntaxTree,
};

use crate::macro_args;
use crate::model::{
    ByteSpan, CallForm, LineSpan, Link, Metrics, SkipReason, SyntaxError, SyntaxErrorKind,
};

/// Path roots that are never this tree: the standard library's three crates.
pub(crate) const STANDARD_CRATE_ROOTS: &[&str] = &["std", "core", "alloc"];
pub(crate) const PATH_SEPARATOR: &str = "::";
/// The grammar field most languages use to separate a definition's head from its body.
const BODY_FIELD: &str = "body";
/// Rust's `name!(..)`, the one call form only a macro definition answers.
pub(crate) const MACRO_INVOCATION_KIND: &str = "macro_invocation";
pub(crate) const MACRO_DEFINITION_KIND: &str = "macro_definition";
/// The root of a parsed Rust file.
pub(crate) const FILE_KIND: &str = "source_file";
const PARAMETERS_FIELD: &str = "parameters";
const PARAMETER_LIST_FIELD: &str = "parameter_list";
/// The field the Rust grammar puts the path in front of a name in.
const RUST_PATH_FIELD: &str = "path";
/// Every field extraction looks up, the only ones the guest checks against native tree-sitter.
const LOOKED_UP_FIELDS: &[&str] = &[
    BODY_FIELD,
    PARAMETERS_FIELD,
    PARAMETER_LIST_FIELD,
    RUST_PATH_FIELD,
];
const RUST_USE_KIND: &str = "use_declaration";
/// The nodes that put a path in front of an imported name.
const RUST_PATH_KINDS: &[&str] = &["scoped_identifier", "scoped_use_list"];
/// What JavaScript calls the one export a module gives no name.
const DEFAULT_EXPORT: &str = "default";
const TRUNCATION_MARK: char = '…';
/// Most lines of documentation retained per definition. The opening lines carry the summary.
const MAX_DOCUMENTATION_LINES: usize = 40;
/// Most comment nodes read above one definition, so a file-length comment block costs a bounded walk.
const MAX_DOC_COMMENTS: usize = 128;
/// Most wrapper statements climbed from a definition to the node its comments sit above.
const MAX_DOC_WRAPPERS: usize = 3;
/// Statements that wrap a definition without being one, so the comments above them document it:
/// `export function`, a decorated Python `def`, `const f = () => …`, a Go `type` group, Typst's `#`
/// before a `let`.
const DOC_WRAPPERS: &[&str] = &[
    "export_statement",
    "decorated_definition",
    "lexical_declaration",
    "variable_declaration",
    "expression_statement",
    "ambient_declaration",
    "template_declaration",
    "type_declaration",
    "const_declaration",
    "var_declaration",
    "code",
];
/// Node kind fragments of the attributes, decorators and annotations a doc comment may sit above.
const ANNOTATION_KINDS: &[&str] = &["attribute", "decorator", "annotation"];
/// Line comment openers, longest first so `///` is not read as `//` and a stray `/`.
const LINE_COMMENT_MARKERS: &[&str] = &["///", "//!", "//", "---", "--", "#", ";", "\\*"];
const INDENTATION: [char; 2] = [' ', '\t'];
const DOCSTRING_QUOTES: &[&str] = &["\"\"\"", "'''", "\"", "'"];
const JSDOC_MARKERS: &[&str] = &["/**"];
const SLASH_DOC_MARKERS: &[&str] = &["///", "/**"];
const TRIPLE_SLASH_MARKERS: &[&str] = &["///"];
const DOXYGEN_MARKERS: &[&str] = &["/**", "///", "/*!", "//!"];

/// Extraction limits. Host-owned; never accepted from model input.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExtractLimits {
    /// Largest file admitted to a parse.
    pub max_source_bytes: usize,
    /// Deepest tree walk during metric collection. Bounds recursion on a pathological tree.
    pub max_depth: usize,
    /// Most definitions retained from one file.
    pub max_definitions_per_file: usize,
    /// Most references retained from one file.
    pub max_references_per_file: usize,
    /// Longest symbol name retained. A generated file can contain absurd identifiers.
    pub max_name_bytes: usize,
    /// Longest doc comment retained per definition.
    pub max_documentation_bytes: usize,
    /// Longest signature retained per definition, after whitespace is collapsed.
    pub max_signature_bytes: usize,
    /// Most `ERROR` and `MISSING` nodes retained from one file.
    pub max_syntax_errors_per_file: usize,
}

impl Default for ExtractLimits {
    fn default() -> Self {
        Self {
            max_source_bytes: 4 * 1024 * 1024,
            max_depth: 256,
            max_definitions_per_file: 8_192,
            max_references_per_file: 32_768,
            max_name_bytes: 256,
            max_documentation_bytes: 2 * 1024,
            max_signature_bytes: 256,
            max_syntax_errors_per_file: 64,
        }
    }
}

/// What one file contributed, before node ids are assigned.
#[derive(Debug, Default)]
pub struct FileFacts {
    pub definitions: Vec<RawDefinition>,
    pub references: Vec<RawReference>,
    /// Type names, qualifiers and imported names the file spells, sorted and deduplicated.
    pub mentions: Vec<String>,
    /// What the file's imports and re-exports bind.
    pub links: Vec<Link>,
    /// Whether the tree holds an error node anywhere, even past the syntax error ceiling.
    pub parse_error: bool,
    /// The outermost `ERROR` and `MISSING` nodes in document order.
    pub syntax_errors: Vec<SyntaxError>,
    pub definitions_truncated: bool,
    pub references_truncated: bool,
    pub syntax_errors_truncated: bool,
}

/// A definition before it has a node id.
#[derive(Clone, Debug)]
pub struct RawDefinition {
    pub name: String,
    pub kind: SymbolKind,
    pub name_span: ByteSpan,
    pub span: ByteSpan,
    pub signature: Option<String>,
    pub lines: LineSpan,
    pub metrics: Metrics,
    pub test_scope: bool,
    pub documentation: Option<String>,
    pub owner: Option<String>,
}

/// A reference before its enclosing definition has a node id.
#[derive(Clone, Debug)]
pub struct RawReference {
    pub name: String,
    pub kind: ReferenceKind,
    pub qualifier: Option<String>,
    pub call_form: CallForm,
    pub receiver: Option<String>,
    pub byte: usize,
    pub line: usize,
    pub name_span: ByteSpan,
    /// Index into this file's definition list, resolved to a `NodeId` once ids are assigned.
    pub enclosing: Option<usize>,
}

/// One file offered to a batch extraction.
///
/// The path is carried for the benefit of a caller that keys retained facts by it; extraction
/// itself never reads it, so two files with identical content extract identically.
#[derive(Clone, Copy, Debug)]
pub struct ExtractItem<'a> {
    pub path: &'a str,
    pub source: &'a str,
    pub language: Language,
}

/// Extraction worker threads for one batch.
///
/// The host names a ceiling; the machine and the batch narrow it. The count is a cost decision
/// only: [`extract_batch`] returns the same values whatever this resolves to, which is the property
/// `extraction_is_independent_of_worker_count` gates.
#[must_use]
pub fn worker_threads(ceiling: usize, items: usize) -> usize {
    std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get)
        .min(ceiling)
        .min(items)
        .max(1)
}

/// Extracts a batch of files, using up to `threads` workers.
///
/// Position `i` of the result belongs to position `i` of `items`, regardless of the order the
/// workers finished in, so worker count is invisible in the output. Files are claimed one at a time
/// from a shared counter rather than partitioned up front, because source files differ in size by
/// two orders of magnitude and a static split would leave every worker but one idle.
///
/// Memory is bounded by `threads` live parse trees, since [`extract`] drops each tree before it
/// returns, and by the syntax runtime's instances, which each worker leases one parse at a time.
#[must_use]
pub fn extract_batch(
    items: &[ExtractItem<'_>],
    limits: ExtractLimits,
    threads: usize,
) -> Vec<Result<FileFacts, SkipReason>> {
    match SyntaxRuntime::shared() {
        Ok(runtime) => extract_batch_in(&runtime, items, limits, threads),
        Err(error) => {
            let reason = skip_reason(&error);
            items.iter().map(|_| Err(reason)).collect()
        }
    }
}

fn extract_batch_in(
    runtime: &SyntaxRuntime,
    items: &[ExtractItem<'_>],
    limits: ExtractLimits,
    threads: usize,
) -> Vec<Result<FileFacts, SkipReason>> {
    let extract = |item: &ExtractItem<'_>| extract_in(runtime, item.source, item.language, limits);
    if threads <= 1 || items.len() <= 1 {
        return items.iter().map(extract).collect();
    }

    let next = std::sync::atomic::AtomicUsize::new(0);
    let collected: Vec<Vec<(usize, Result<FileFacts, SkipReason>)>> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| {
                    let mut local = Vec::new();
                    loop {
                        let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(item) = items.get(index) else { break };
                        local.push((index, extract(item)));
                    }
                    local
                })
            })
            .collect();
        workers
            .into_iter()
            .map(|worker| {
                worker
                    .join()
                    .unwrap_or_else(|payload| std::panic::resume_unwind(payload))
            })
            .collect()
    });

    let mut facts: Vec<Result<FileFacts, SkipReason>> =
        std::iter::repeat_with(|| Err(SkipReason::ParserFailed))
            .take(items.len())
            .collect();
    for (index, extracted) in collected.into_iter().flatten() {
        facts[index] = extracted;
    }
    facts
}

/// Parses one file in the syntax guest and extracts its facts.
///
/// Returns why the file could not be parsed when the guest trapped, returned invalid output, ran
/// out of time, or refused it, which the caller records as a skip rather than a silent omission.
pub fn extract(
    source: &str,
    language: Language,
    limits: ExtractLimits,
) -> Result<FileFacts, SkipReason> {
    let runtime = SyntaxRuntime::shared().map_err(|error| skip_reason(&error))?;
    extract_in(&runtime, source, language, limits)
}

fn extract_in(
    runtime: &SyntaxRuntime,
    source: &str,
    language: Language,
    limits: ExtractLimits,
) -> Result<FileFacts, SkipReason> {
    let parse = || {
        let query = language.tags_query(runtime)?;
        let parsed = runtime.parse_with_matches(
            source.as_bytes(),
            &parse_options(),
            &query,
            &QueryOptions::default(),
        )?;
        Ok((query, parsed))
    };
    let (query, parsed) = parse().map_err(|error| skip_reason(&error))?;
    Ok(extract_from_tree(
        runtime,
        parsed.tree(),
        parsed.matches(),
        &query,
        source,
        language,
        limits,
    ))
}

/// How extraction parses, which a caller that keeps a tree for [`extract_from_tree`] parses with
/// too: the guest checks only the fields extraction looks up.
#[must_use]
pub fn parse_options() -> ParseOptions {
    ParseOptions {
        fields: Some(LOOKED_UP_FIELDS),
        ..ParseOptions::default()
    }
}

/// Why a file the syntax guest did not parse is skipped. The runtime logs each trap itself.
const fn skip_reason(error: &ParseError) -> SkipReason {
    match error {
        ParseError::Deadline | ParseError::Cancelled => SkipReason::ParserTimeout,
        ParseError::Refused(
            Status::SourceTooLarge | Status::TooManyNodes | Status::OutputLimit,
        ) => SkipReason::Oversize,
        _ => SkipReason::ParserFailed,
    }
}

/// Extracts facts from a tree the caller parsed and keeps, such as an open editor document that
/// reparses incrementally. `tree` must be `source` parsed with `language`'s grammar, and `matches`
/// the matches of `query`, its tags query, over the whole tree. `runtime` parses the arguments of
/// Rust macros, which the tree holds as bare tokens.
#[must_use]
pub fn extract_from_tree<'tree>(
    runtime: &SyntaxRuntime,
    tree: &'tree SyntaxTree,
    matches: impl IntoIterator<Item = QueryMatch<'tree>>,
    query: &Query,
    source: &str,
    language: Language,
    limits: ExtractLimits,
) -> FileFacts {
    let mut extraction = Extraction::new(runtime, query, language, limits);
    let facts = &mut extraction.facts;
    facts.parse_error = tree.root_node().has_error();
    if facts.parse_error {
        facts.syntax_errors_truncated = collect_syntax_errors(
            tree.root_node(),
            limits.max_syntax_errors_per_file,
            &mut facts.syntax_errors,
        );
    }
    let file = Fragment {
        source,
        byte: 0,
        row: 0,
    };
    let macros = extraction.read(matches, file, ItemScope::default());
    if !macros.is_empty() {
        macro_args::read(&mut extraction, file, &macros);
    }

    let Extraction {
        mut facts,
        mentions,
        item_bodies,
        ..
    } = extraction;
    facts.mentions = mentions.into_iter().collect();
    facts.definitions = dedup(facts.definitions);
    if language != Language::Rust {
        adopt_enclosing_owners(&mut facts.definitions);
    }
    attribute(&facts.definitions, &mut facts.references);
    if !item_bodies.is_empty() {
        collapse_twins(&mut facts, item_bodies);
    }
    facts
}

/// A parsed text and where it starts in its file.
#[derive(Clone, Copy)]
pub(crate) struct Fragment<'a> {
    pub(crate) source: &'a str,
    pub(crate) byte: usize,
    pub(crate) row: usize,
}

impl Fragment<'_> {
    fn span_of(&self, node: Node<'_>) -> ByteSpan {
        ByteSpan {
            start: self.byte + node.start_byte(),
            end: self.byte + node.end_byte(),
        }
    }

    fn line(&self, row: usize) -> usize {
        self.row + row + 1
    }
}

/// What surrounds the items at a fragment's top level.
#[derive(Clone, Copy, Default)]
pub(crate) struct ItemScope<'a> {
    /// The type whose `impl` or `trait` body holds them.
    pub(crate) owner: Option<&'a str>,
    pub(crate) test: bool,
}

/// The facts of one file while its tree, and the fragments parsed out of it, are read.
pub(crate) struct Extraction<'a> {
    pub(crate) runtime: &'a SyntaxRuntime,
    pub(crate) query: &'a Query,
    pub(crate) limits: ExtractLimits,
    language: Language,
    doc_comments: DocComments,
    pub(crate) facts: FileFacts,
    /// Bounded by the reference ceiling: evidence, like references, is a floor once truncated.
    mentions: BTreeSet<String>,
    /// The macro bodies read as items.
    pub(crate) item_bodies: Vec<ByteSpan>,
}

impl<'a> Extraction<'a> {
    fn new(
        runtime: &'a SyntaxRuntime,
        query: &'a Query,
        language: Language,
        limits: ExtractLimits,
    ) -> Self {
        Self {
            runtime,
            query,
            limits,
            language,
            doc_comments: DocComments::of(language),
            facts: FileFacts::default(),
            mentions: BTreeSet::new(),
            item_bodies: Vec::new(),
        }
    }

    /// Reads every definition, reference and mention `matches` found in `fragment`, and returns
    /// its Rust macro invocations and definitions.
    ///
    /// Nothing here may assume an order: a query yields matches in tree order per pattern, not in
    /// document order across patterns.
    pub(crate) fn read<'tree>(
        &mut self,
        matches: impl IntoIterator<Item = QueryMatch<'tree>>,
        fragment: Fragment<'_>,
        scope: ItemScope<'_>,
    ) -> Vec<Node<'tree>> {
        let emits_calls = self.language.family() == LanguageFamily::Code;
        let mut comment_run = Vec::new();
        let mut macros = Vec::new();
        for matched in matches {
            let mut link = Link::default();
            let captured = Captured::read(&matched, self.query.capture_names(), |role, node| {
                let Ok(text) = node.utf8_text(fragment.source.as_bytes()) else {
                    return;
                };
                if text.len() > self.limits.max_name_bytes {
                    return;
                }
                match role {
                    CaptureRole::Mention => self.mention(text),
                    CaptureRole::LinkLocal => link.local = Some(text.to_owned()),
                    CaptureRole::LinkOriginal => {
                        link.original = Some(text.to_owned());
                        if self.language == Language::Rust {
                            link.module = rust_use_path(node, fragment.source);
                        }
                    }
                    CaptureRole::LinkModule => link.module = Some(text.to_owned()),
                    _ => {}
                }
            });
            let Some(captured) = captured else {
                self.link(link);
                continue;
            };
            if self.language == Language::Rust
                && matches!(
                    captured.node.kind(),
                    MACRO_INVOCATION_KIND | MACRO_DEFINITION_KIND
                )
            {
                macros.push(captured.node);
            }

            match captured.role {
                CaptureRole::Definition(kind) => {
                    self.define(&captured, kind, fragment, scope, &mut comment_run);
                }
                CaptureRole::Reference(kind) => {
                    // A config or prose lane never contributes a call edge. The query files are
                    // written not to emit one, and this is the second gate: a future query edit
                    // cannot manufacture control flow through a YAML key by accident.
                    if kind == ReferenceKind::Call && !emits_calls {
                        continue;
                    }
                    let Some(reference) = captured.reference(kind, fragment, self.limits) else {
                        continue;
                    };
                    if !self.has_room_for_a_reference() {
                        continue;
                    }
                    if let Some(qualifier) = &reference.qualifier {
                        self.mention(qualifier);
                    }
                    if kind == ReferenceKind::Import {
                        self.mention(&reference.name);
                    }
                    self.facts.references.push(reference);
                }
                _ => {}
            }
        }
        macros
    }

    /// Whether the file may keep one more reference. When not, its references count as truncated.
    pub(crate) fn has_room_for_a_reference(&mut self) -> bool {
        let room = self.facts.references.len() < self.limits.max_references_per_file;
        self.facts.references_truncated |= !room;
        room
    }

    fn mention(&mut self, text: &str) {
        if self.mentions.len() < self.limits.max_references_per_file
            && !self.mentions.contains(text)
        {
            self.mentions.insert(text.to_owned());
        }
    }

    fn link(&mut self, mut link: Link) {
        if link == Link::default()
            || link.original.as_deref() == Some(DEFAULT_EXPORT)
            || self.facts.links.len() >= self.limits.max_references_per_file
        {
            return;
        }
        if self.language == Language::Kotlin {
            link.module = link
                .module
                .and_then(|path| Some(path.rsplit_once('.')?.0.to_owned()));
        }
        if link.local.is_none() {
            link.local.clone_from(&link.original);
        }
        self.facts.links.push(link);
    }

    fn define<'tree>(
        &mut self,
        captured: &Captured<'tree>,
        kind: SymbolKind,
        fragment: Fragment<'_>,
        scope: ItemScope<'_>,
        comment_run: &mut Vec<Node<'tree>>,
    ) {
        let limits = self.limits;
        let bytes = fragment.source.as_bytes();
        let node = captured.node;
        let Some(name) = text_of(captured.name, bytes, limits.max_name_bytes) else {
            return;
        };
        if self.facts.definitions.len() >= limits.max_definitions_per_file {
            self.facts.definitions_truncated = true;
            return;
        }
        let owner = captured
            .owner
            .and_then(|node| node.utf8_text(bytes).ok())
            .and_then(|path| owner_name(path, limits));
        let scope_owner = scope.owner.filter(|_| {
            kind == SymbolKind::Function
                && node
                    .parent()
                    .is_some_and(|parent| parent.kind() == FILE_KIND)
        });
        self.facts.definitions.push(RawDefinition {
            name,
            kind: if scope_owner.is_some() {
                SymbolKind::Method
            } else {
                kind
            },
            name_span: fragment.span_of(captured.name),
            span: fragment.span_of(node),
            signature: signature(node, fragment.source, limits.max_signature_bytes),
            lines: LineSpan {
                start: fragment.line(node.start_position().row),
                end: fragment.line(node.end_position().row),
            },
            metrics: measure(node, limits),
            test_scope: scope.test || in_test_scope(node, bytes),
            documentation: captured
                .doc
                .and_then(|doc| {
                    let mut text = DocText::default();
                    text.comment(doc.utf8_text(bytes).ok()?);
                    text.render(limits.max_documentation_bytes)
                })
                .or_else(|| {
                    documentation(
                        node,
                        bytes,
                        &self.doc_comments,
                        has_docstrings(self.language),
                        limits.max_documentation_bytes,
                        comment_run,
                    )
                }),
            owner: owner.or(scope_owner).map(str::to_owned),
        });
    }
}

/// The nodes one match of a tags query captured.
pub(crate) struct Captured<'tree> {
    pub(crate) role: CaptureRole,
    pub(crate) node: Node<'tree>,
    name: Node<'tree>,
    qualifier: Option<Node<'tree>>,
    receiver: Option<Node<'tree>>,
    owner: Option<Node<'tree>>,
    doc: Option<Node<'tree>>,
}

impl<'tree> Captured<'tree> {
    /// Reads one match, handing every mention and part of a link it captures to `other`. `None`
    /// when it names no definition or reference.
    pub(crate) fn read(
        matched: &QueryMatch<'tree>,
        capture_names: &[String],
        mut other: impl FnMut(CaptureRole, Node<'tree>),
    ) -> Option<Self> {
        let mut anchor = None;
        let mut name = None;
        let mut qualifier = None;
        let mut receiver = None;
        let mut owner = None;
        let mut doc = None;
        for capture in matched.captures() {
            match CaptureRole::classify(&capture_names[capture.index as usize]) {
                role @ (CaptureRole::Definition(_) | CaptureRole::Reference(_)) => {
                    anchor = Some((role, capture.node));
                }
                CaptureRole::Name => name = Some(capture.node),
                CaptureRole::Qualifier => qualifier = Some(capture.node),
                CaptureRole::Receiver => receiver = Some(capture.node),
                CaptureRole::Owner => owner = Some(capture.node),
                role @ (CaptureRole::Mention
                | CaptureRole::LinkLocal
                | CaptureRole::LinkOriginal
                | CaptureRole::LinkModule) => other(role, capture.node),
                CaptureRole::Doc => doc = Some(capture.node),
                CaptureRole::Ignored => {}
            }
        }
        let (role, node) = anchor?;
        Some(Self {
            role,
            node,
            name: name?,
            qualifier,
            receiver,
            owner,
            doc,
        })
    }

    /// The reference this match describes, enclosed by nothing yet.
    pub(crate) fn reference(
        &self,
        kind: ReferenceKind,
        fragment: Fragment<'_>,
        limits: ExtractLimits,
    ) -> Option<RawReference> {
        let bytes = fragment.source.as_bytes();
        let call_form = if self.node.kind() == MACRO_INVOCATION_KIND {
            CallForm::Macro
        } else if self.receiver.is_some() {
            CallForm::Member
        } else if self.qualifier.is_some() {
            CallForm::Qualified
        } else {
            CallForm::Bare
        };
        Some(RawReference {
            name: text_of(self.name, bytes, limits.max_name_bytes)?,
            kind,
            qualifier: self
                .qualifier
                .and_then(|node| node.utf8_text(bytes).ok())
                .and_then(|path| reference_qualifier(path, kind))
                .filter(|qualifier| qualifier.len() <= limits.max_name_bytes)
                .map(str::to_owned),
            call_form,
            receiver: self
                .receiver
                .and_then(|node| node.utf8_text(bytes).ok())
                .filter(|text| text.len() <= limits.max_name_bytes && is_identifier(text))
                .map(str::to_owned),
            byte: fragment.byte + self.node.start_byte(),
            line: fragment.line(self.node.start_position().row),
            name_span: fragment.span_of(self.name),
            enclosing: None,
        })
    }
}

/// The scope a reference's path names, normalized the way [`crate::model::Reference::qualifier`]
/// documents.
fn reference_qualifier(path: &str, kind: ReferenceKind) -> Option<&str> {
    let (first, last) = path_ends(path)?;
    Some(
        if kind == ReferenceKind::Import || STANDARD_CRATE_ROOTS.contains(&first) {
            first
        } else {
            last
        },
    )
}

/// The type a method's `impl` or `trait` names.
pub(crate) fn owner_name(path: &str, limits: ExtractLimits) -> Option<&str> {
    path_ends(path)
        .map(|(_, last)| last)
        .filter(|owner| owner.len() <= limits.max_name_bytes)
}

/// The first and last segments of a `::` path, with generic arguments, references and pointer
/// sigils removed: `Vec::<u32>` is `(Vec, Vec)`, `&'a mut crate::ui::Widget<T>` is
/// `(crate, Widget)`.
///
/// A segment that is not an identifier once stripped, such as `<T as Trait>` or a slice type,
/// contributes nothing, so a path made only of those has no ends.
fn path_ends<'path>(path: &'path str) -> Option<(&'path str, &'path str)> {
    let mut first = None;
    let mut last = None;
    let mut depth = 0usize;
    let mut start = 0;
    let mut index = 0;
    let bytes = path.as_bytes();
    let mut close = |segment: &'path str| {
        if let Some(segment) = path_segment(segment) {
            first.get_or_insert(segment);
            last = Some(segment);
        }
    };
    while index < bytes.len() {
        match bytes[index] {
            b'<' => depth += 1,
            b'>' => depth = depth.saturating_sub(1),
            b':' if depth == 0 && path[index..].starts_with(PATH_SEPARATOR) => {
                close(&path[start..index]);
                index += PATH_SEPARATOR.len();
                start = index;
                continue;
            }
            _ => {}
        }
        index += 1;
    }
    close(&path[start..]);
    Some((first?, last?))
}

fn path_segment(segment: &str) -> Option<&str> {
    let before_generics = segment.split('<').next()?;
    let word = before_generics
        .split_whitespace()
        .last()?
        .trim_start_matches(['&', '*']);
    is_identifier(word).then_some(word)
}

fn is_identifier(text: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|character| character.is_alphanumeric() || character == '_')
}

/// Collapses captures that describe the same definition.
///
/// Identity is `(name token start, name)`. One definition routinely matches several patterns: a
/// method inside an `impl` matches both the method and the general function pattern. Keeping the
/// higher `SymbolKind` is what makes it record as a method, and keeping the *widest* span is what
/// preserves the whole body when one pattern captured only the signature. A C declarator holds the
/// parameter list its body capture cannot see, so the parameter count is the larger of the two.
///
/// The result is sorted by `(span.start, name_span.start)`, which is the order node ids are assigned in.
fn dedup(mut captured: Vec<RawDefinition>) -> Vec<RawDefinition> {
    captured.sort_by(|left, right| {
        (left.name_span.start, left.span.start, &left.name).cmp(&(
            right.name_span.start,
            right.span.start,
            &right.name,
        ))
    });

    let mut merged: Vec<RawDefinition> = Vec::with_capacity(captured.len());
    for definition in captured {
        match merged.last_mut() {
            Some(previous)
                if previous.name_span.start == definition.name_span.start
                    && previous.name == definition.name =>
            {
                if definition.kind > previous.kind {
                    previous.kind = definition.kind;
                }
                let parameters = previous
                    .metrics
                    .parameters
                    .max(definition.metrics.parameters);
                if definition.span.len() > previous.span.len() {
                    previous.span = definition.span;
                    previous.lines = definition.lines;
                    previous.metrics = definition.metrics;
                    if definition.signature.is_some() {
                        previous.signature = definition.signature;
                    }
                } else if previous.signature.is_none() {
                    previous.signature = definition.signature;
                }
                previous.metrics.parameters = parameters;
                previous.test_scope |= definition.test_scope;
                if previous.documentation.is_none() {
                    previous.documentation = definition.documentation;
                }
                if previous.owner.is_none() {
                    previous.owner = definition.owner;
                }
            }
            _ => merged.push(definition),
        }
    }

    merged.sort_by_key(|definition| (definition.span.start, definition.name_span.start));
    merged
}

/// Gives a definition without an owner the class or interface whose body directly holds it.
///
/// Rust's query captures the `impl` type, which no span can recover. Elsewhere a member sits inside
/// its type's span, so the innermost enclosing definition names the owner when it is a type. One
/// nested in a function belongs to the function, not to the type around it, and gets none.
fn adopt_enclosing_owners(definitions: &mut [RawDefinition]) {
    let mut open: Vec<usize> = Vec::new();
    for index in 0..definitions.len() {
        let span = definitions[index].span;
        open.retain(|&outer| {
            let outer = definitions[outer].span;
            outer.start <= span.start && span.end <= outer.end && outer != span
        });
        if definitions[index].owner.is_none()
            && let Some(&outer) = open.last()
            && matches!(
                definitions[outer].kind,
                SymbolKind::Class | SymbolKind::Interface
            )
        {
            definitions[index].owner = Some(definitions[outer].name.clone());
        }
        open.push(index);
    }
}

/// Assigns each reference the innermost definition whose span contains it.
///
/// A sweep over spans sorted by start, with a stack of definitions still open at the current
/// offset. This is the step ripwire's span bug corrupted: when every method in a block shares the
/// block's span, the stack cannot distinguish them and every call in the block is attributed to
/// whichever one happens to sit on top.
fn attribute(definitions: &[RawDefinition], references: &mut [RawReference]) {
    if definitions.is_empty() {
        return;
    }
    let mut order: Vec<usize> = (0..references.len()).collect();
    order.sort_by_key(|&index| references[index].byte);

    let mut stack: Vec<usize> = Vec::new();
    let mut next = 0usize;
    for index in order {
        let offset = references[index].byte;
        while next < definitions.len() && definitions[next].span.start <= offset {
            stack.push(next);
            next += 1;
        }
        // Drop definitions that closed before this offset. Retain order so the innermost still-open
        // definition is the last entry.
        stack.retain(|&candidate| definitions[candidate].span.end > offset);
        references[index].enclosing = stack
            .iter()
            .rev()
            .find(|&&candidate| {
                definitions[candidate].span.contains(ByteSpan {
                    start: offset,
                    end: offset,
                })
            })
            .copied();
    }
}

/// Makes one definition of the items macro bodies repeat under exclusive conditions, such as a
/// `cfg_x! { fn f() {} }` beside a `cfg_not_x! { fn f() {} }` or a plain `#[cfg(x)] fn f() {}`.
///
/// Rust refuses two items of one name in one scope, so the n-th of a name, kind, owner and
/// surrounding definition in one body stands for the n-th in every other. The first in the file
/// stays, and the calls in the rest become its calls.
fn collapse_twins(facts: &mut FileFacts, mut bodies: Vec<ByteSpan>) {
    bodies.sort_unstable_by_key(|body| body.start);
    let mut next_body = 0;
    let mut open_bodies: Vec<usize> = Vec::new();
    let mut open: Vec<usize> = Vec::new();
    let mut occurrences = HashMap::new();
    let mut survivors = HashMap::new();
    let mut kept: Vec<usize> = Vec::with_capacity(facts.definitions.len());
    for (index, definition) in facts.definitions.iter().enumerate() {
        let start = definition.span.start;
        while next_body < bodies.len() && bodies[next_body].start <= start {
            open_bodies.push(next_body);
            next_body += 1;
        }
        open_bodies.retain(|&body| bodies[body].end > start);
        open.retain(|&outer| facts.definitions[outer].span.end > start);
        let item = (
            open.last().map(|&outer| kept[outer]),
            match definition.kind {
                SymbolKind::Function => SymbolKind::Method,
                kind => kind,
            },
            definition.owner.as_deref(),
            definition.name.as_str(),
        );
        let occurrence: &mut usize = occurrences
            .entry((open_bodies.last().copied(), item))
            .or_default();
        kept.push(*survivors.entry((*occurrence, item)).or_insert(index));
        *occurrence += 1;
        open.push(index);
    }

    let mut positions = Vec::with_capacity(kept.len());
    let mut position = 0;
    for (index, &survivor) in kept.iter().enumerate() {
        positions.push(position);
        position += usize::from(survivor == index);
    }
    let mut index = 0;
    facts.definitions.retain(|_| {
        index += 1;
        kept[index - 1] == index - 1
    });
    for reference in &mut facts.references {
        reference.enclosing = reference
            .enclosing
            .map(|definition| positions[kept[definition]]);
    }
}

fn text_of(node: Node<'_>, bytes: &[u8], maximum: usize) -> Option<String> {
    let text = node.utf8_text(bytes).ok()?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.len() <= maximum {
        return Some(trimmed.to_owned());
    }
    let mut boundary = maximum;
    while boundary > 0 && !trimmed.is_char_boundary(boundary) {
        boundary -= 1;
    }
    Some(trimmed[..boundary].to_owned())
}

/// The definition's head: up to its `body` field, or its first line when it has none.
///
/// Whitespace runs collapse to one space, so a signature split over lines reads as one. The scan
/// stops at `maximum`, so a pathological head costs no more than a short one.
fn signature(node: Node<'_>, source: &str, maximum: usize) -> Option<String> {
    let start = node.start_byte();
    let head = match node.child_by_field_name(BODY_FIELD) {
        Some(body) => source.get(start..body.start_byte())?,
        None => source.get(start..node.end_byte())?.lines().next()?,
    };
    let mut signature = String::new();
    for word in head.split_whitespace() {
        let separator = usize::from(!signature.is_empty());
        if signature.len() + separator + word.len() > maximum {
            let room = maximum.saturating_sub(signature.len() + separator);
            if room > 0 {
                let mut cut = room.min(word.len());
                while !word.is_char_boundary(cut) {
                    cut -= 1;
                }
                if separator > 0 {
                    signature.push(' ');
                }
                signature.push_str(&word[..cut]);
            }
            signature.push(TRUNCATION_MARK);
            return Some(signature);
        }
        if separator > 0 {
            signature.push(' ');
        }
        signature.push_str(word);
    }
    (!signature.is_empty()).then_some(signature)
}

/// Appends the outermost `ERROR` and `MISSING` nodes in document order, and returns whether
/// `maximum` cut the list short.
///
/// Descends only into nodes whose subtree holds an error, so a clean region costs one check.
fn collect_syntax_errors(root: Node<'_>, maximum: usize, errors: &mut Vec<SyntaxError>) -> bool {
    let mut cursor = root.walk();
    loop {
        let node = cursor.node();
        let kind = if node.is_error() {
            Some(SyntaxErrorKind::Error)
        } else if node.is_missing() {
            Some(SyntaxErrorKind::Missing {
                what: node.kind().to_owned(),
            })
        } else {
            None
        };
        match kind {
            Some(kind) => {
                if errors.len() >= maximum {
                    return true;
                }
                errors.push(SyntaxError {
                    kind,
                    span: ByteSpan {
                        start: node.start_byte(),
                        end: node.end_byte(),
                    },
                    line: node.start_position().row + 1,
                });
            }
            None if node.has_error() && cursor.goto_first_child() => continue,
            None => {}
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return false;
            }
        }
    }
}

/// Which comments directly above a definition document it.
enum DocComments {
    /// The language has no comments, or none that document a definition.
    None,
    /// Any comment does, as in Go, Python and the `#` languages.
    Any,
    /// Only a comment opening with one of these markers does. A marker followed by its own last
    /// character again (`////`, `/***`) is a plain comment or a banner.
    Marked(&'static [&'static str]),
}

impl DocComments {
    fn of(language: Language) -> Self {
        match language {
            Language::Rust | Language::CSharp | Language::Swift | Language::Dart => {
                Self::Marked(SLASH_DOC_MARKERS)
            }
            Language::TypeScript
            | Language::Tsx
            | Language::JavaScript
            | Language::Java
            | Language::Kotlin
            | Language::Scala
            | Language::Php => Self::Marked(JSDOC_MARKERS),
            Language::C | Language::Cpp | Language::Cuda | Language::ObjC => {
                Self::Marked(DOXYGEN_MARKERS)
            }
            Language::Gleam | Language::Zig | Language::Typst => Self::Marked(TRIPLE_SLASH_MARKERS),
            Language::Go
            | Language::Python
            | Language::Ruby
            | Language::Bash
            | Language::Lua
            | Language::Elixir
            | Language::Nix
            | Language::BazelBuild
            | Language::BazelModule
            | Language::BazelBzl
            | Language::Toml
            | Language::Yaml
            | Language::Sql
            | Language::Css
            | Language::Hcl
            | Language::Containerfile
            | Language::Make
            | Language::CMake
            | Language::Protobuf
            | Language::TlaPlus => Self::Any,
            Language::Html | Language::Markdown | Language::Json | Language::Xml => Self::None,
        }
    }

    fn documents(&self, comment: Node<'_>, bytes: &[u8]) -> bool {
        match self {
            Self::None => false,
            Self::Any => true,
            Self::Marked(markers) => {
                let text = &bytes[comment.start_byte()..comment.end_byte()];
                markers.iter().any(|marker| {
                    let marker = marker.as_bytes();
                    text.starts_with(marker) && text.get(marker.len()) != marker.last()
                })
            }
        }
    }
}

/// Whether a bare string opening a definition's body is its documentation.
fn has_docstrings(language: Language) -> bool {
    matches!(
        language,
        Language::Python | Language::BazelBzl | Language::BazelBuild | Language::BazelModule
    )
}

/// The documentation written for the definition at `node`: its docstring where the language has
/// them, else the doc comments directly above it.
fn documentation<'tree>(
    node: Node<'tree>,
    bytes: &[u8],
    comments: &DocComments,
    docstrings: bool,
    maximum: usize,
    run: &mut Vec<Node<'tree>>,
) -> Option<String> {
    let mut text = DocText::default();
    if docstrings
        && let Some(string) = docstring(node)
        && let Ok(literal) = string.utf8_text(bytes)
    {
        text.block(unquote(literal), false);
        if let Some(rendered) = text.render(maximum) {
            return Some(rendered);
        }
        text = DocText::default();
    }
    leading_comments(node, bytes, comments, run);
    for comment in run.iter().rev() {
        if !text.comment(comment.utf8_text(bytes).ok()?) {
            break;
        }
    }
    text.render(maximum)
}

/// The string literal a Python-style body opens with, when that is the whole first statement.
fn docstring(node: Node<'_>) -> Option<Node<'_>> {
    let statement = node.child_by_field_name(BODY_FIELD)?.named_child(0)?;
    let string = statement.named_child(0)?;
    (statement.kind() == "expression_statement"
        && string.kind() == "string"
        && statement.named_child_count() == 1)
        .then_some(string)
}

fn unquote(literal: &str) -> &str {
    let body = literal.trim_start_matches(|character: char| character.is_ascii_alphabetic());
    DOCSTRING_QUOTES
        .iter()
        .find_map(|quote| {
            body.strip_prefix(quote)
                .map(|inner| inner.strip_suffix(quote).unwrap_or(inner))
        })
        .unwrap_or(body)
}

/// Gathers into `run`, nearest first, the comments directly above `node` that document it.
///
/// Attributes, decorators and annotations between a comment and its definition are stepped over.
/// A blank line, a line of code, or a comment that trails code on its own line ends the run. A
/// definition that opens the statement wrapping it (`export function`, a decorated `def`) reads the
/// comments above that statement instead.
///
/// Each sibling step costs tree-sitter a scan of the parent's earlier children, so the walk stops
/// at the first node that cannot belong to the run.
fn leading_comments<'tree>(
    node: Node<'tree>,
    bytes: &[u8],
    comments: &DocComments,
    run: &mut Vec<Node<'tree>>,
) {
    run.clear();
    if matches!(comments, DocComments::None) {
        return;
    }
    let mut anchor = node;
    for _ in 0..=MAX_DOC_WRAPPERS {
        let mut below = anchor;
        // Native tree-sitter can answer siblings in a cycle among zero-width missing nodes.
        let siblings = anchor
            .parent()
            .map_or(0, |parent| parent.named_child_count());
        for sibling in
            successors(anchor.prev_named_sibling(), Node::prev_named_sibling).take(siblings)
        {
            if below.start_position().row > last_row(sibling) + 1 {
                return;
            }
            let kind = sibling.kind();
            if kind.contains("comment") {
                if run.len() >= MAX_DOC_COMMENTS || trails_code(sibling, bytes) {
                    return;
                }
                if comments.documents(sibling, bytes) {
                    run.push(sibling);
                }
            } else if !ANNOTATION_KINDS
                .iter()
                .any(|annotation| kind.contains(annotation))
            {
                return;
            }
            below = sibling;
        }
        if !run.is_empty() {
            return;
        }
        match anchor.parent() {
            Some(parent) if DOC_WRAPPERS.contains(&parent.kind()) => anchor = parent,
            _ => return,
        }
    }
}

/// The last row holding the node's text. A line comment that owns its newline ends at column 0 of
/// the row below.
fn last_row(node: Node<'_>) -> usize {
    let end = node.end_position();
    if end.column == 0 && end.row > node.start_position().row {
        end.row - 1
    } else {
        end.row
    }
}

fn trails_code(comment: Node<'_>, bytes: &[u8]) -> bool {
    bytes[..comment.start_byte()]
        .iter()
        .rev()
        .take_while(|&&byte| byte != b'\n')
        .any(|byte| !byte.is_ascii_whitespace())
}

/// Documentation lines on their way to one rendered body, at most [`MAX_DOCUMENTATION_LINES`].
#[derive(Default)]
struct DocText<'a> {
    /// Each line, and whether it shares the indentation removed from its neighbours. The first line
    /// of a block sits beside its opener, so it is trimmed alone instead.
    lines: Vec<(&'a str, bool)>,
    truncated: bool,
}

impl<'a> DocText<'a> {
    /// Adds a line, and returns whether there is room for another.
    fn push(&mut self, line: &'a str, indented: bool) -> bool {
        if self.lines.len() >= MAX_DOCUMENTATION_LINES {
            self.truncated = true;
            return false;
        }
        if !self.lines.is_empty() || !line.trim().is_empty() {
            self.lines.push((line, indented));
        }
        true
    }

    /// Adds a comment node's text with its markers stripped, and returns whether there is room for
    /// another.
    fn comment(&mut self, text: &'a str) -> bool {
        let text = text.trim();
        if let Some(body) = text.strip_prefix("/*") {
            let body = body.strip_suffix("*/").unwrap_or(body);
            return self.block(
                body.trim_start_matches(['*', '!']).trim_end_matches('*'),
                true,
            );
        }
        text.lines().all(|line| {
            let line = line.trim_start();
            let content = LINE_COMMENT_MARKERS
                .iter()
                .find_map(|marker| line.strip_prefix(marker))
                .unwrap_or(line);
            self.push(content, true)
        })
    }

    /// Adds a block comment's or a docstring's body. A block comment's continuation lines may open
    /// with a `*` gutter, which is dropped.
    fn block(&mut self, body: &'a str, starred: bool) -> bool {
        let mut lines = body.lines();
        if let Some(first) = lines.next()
            && !self.push(first.trim(), false)
        {
            return false;
        }
        lines.all(|line| {
            let content = starred
                .then(|| line.trim_start().strip_prefix('*'))
                .flatten()
                .unwrap_or(line);
            self.push(content, true)
        })
    }

    /// Joins the lines as Markdown, without their shared indentation, cut at `maximum` bytes.
    fn render(mut self, maximum: usize) -> Option<String> {
        while self
            .lines
            .last()
            .is_some_and(|(line, _)| line.trim().is_empty())
        {
            self.lines.pop();
        }
        if self.lines.is_empty() {
            return None;
        }
        let indentation = self
            .lines
            .iter()
            .filter(|(line, indented)| *indented && !line.trim().is_empty())
            .map(|(line, _)| line.len() - line.trim_start_matches(INDENTATION).len())
            .min()
            .unwrap_or(0);
        let mut rendered = String::new();
        for (index, &(line, indented)) in self.lines.iter().enumerate() {
            let line = if indented {
                line.get(indentation..).unwrap_or_default().trim_end()
            } else {
                line.trim()
            };
            if index > 0 {
                rendered.push('\n');
            }
            let room = maximum.saturating_sub(rendered.len());
            if line.len() > room {
                let mut cut = room;
                while !line.is_char_boundary(cut) {
                    cut -= 1;
                }
                rendered.push_str(&line[..cut]);
                rendered.push(TRUNCATION_MARK);
                return Some(rendered);
            }
            rendered.push_str(line);
        }
        if self.truncated {
            rendered.push(TRUNCATION_MARK);
        }
        Some(rendered)
    }
}

/// Node kinds that introduce a branch, for cyclomatic complexity.
///
/// Matched by kind substring rather than an exact per-language list. The alternative is 34 tables
/// that drift apart; this is deliberately approximate and the metric is labelled as structural
/// rather than exact.
fn is_branch(kind: &str) -> bool {
    const BRANCHES: &[&str] = &[
        "if_statement",
        "if_expression",
        "if_let_expression",
        "elif_clause",
        "else_clause",
        "while_statement",
        "while_expression",
        "for_statement",
        "for_expression",
        "for_in_statement",
        "foreach_statement",
        "loop_expression",
        "do_statement",
        "switch_statement",
        "switch_expression",
        "match_expression",
        "match_arm",
        "case_clause",
        "case_statement",
        "when_entry",
        "catch_clause",
        "rescue",
        "except_clause",
        "conditional_expression",
        "ternary_expression",
        "guard_statement",
        "and",
        "or",
    ];
    BRANCHES.contains(&kind)
}

fn is_nesting(kind: &str) -> bool {
    kind.ends_with("_block")
        || kind.ends_with("_body")
        || matches!(kind, "block" | "compound_statement" | "statement_block")
}

/// Collects structural metrics for one definition body.
///
/// Bounded by `max_depth`. A tree deeper than that stops contributing rather than recursing, and
/// the metric is a floor for that definition like every other count in this crate.
fn measure(node: Node<'_>, limits: ExtractLimits) -> Metrics {
    let mut metrics = Metrics {
        complexity: 1,
        lines: u32::try_from(
            node.end_position()
                .row
                .saturating_sub(node.start_position().row)
                + 1,
        )
        .unwrap_or(u32::MAX),
        parameters: 0,
        max_nesting: 0,
    };

    if let Some(parameters) = node
        .child_by_field_name(PARAMETERS_FIELD)
        .or_else(|| node.child_by_field_name(PARAMETER_LIST_FIELD))
    {
        metrics.parameters = u32::try_from(parameters.named_child_count()).unwrap_or(u32::MAX);
    }

    let mut stack = vec![(node, 0usize, 0u32)];
    while let Some((current, depth, nesting)) = stack.pop() {
        if depth >= limits.max_depth {
            continue;
        }
        let kind = current.kind();
        if depth > 0 && is_branch(kind) {
            metrics.complexity = metrics.complexity.saturating_add(1);
        }
        let nesting = if depth > 0 && is_nesting(kind) {
            let deeper = nesting.saturating_add(1);
            metrics.max_nesting = metrics.max_nesting.max(deeper);
            deeper
        } else {
            nesting
        };
        let mut walker = current.walk();
        for child in current.named_children(&mut walker) {
            stack.push((child, depth + 1, nesting));
        }
    }
    metrics
}

/// Whether a definition sits inside test scaffolding, decided syntactically.
///
/// Path rules alone miss a `#[cfg(test)] mod tests` inside a production file and misclassify a
/// production helper that happens to live under `tests/`. Walking the ancestors costs one pass and
/// answers the question the caller actually has: will excluding tests remove this symbol.
pub(crate) fn in_test_scope(node: Node<'_>, bytes: &[u8]) -> bool {
    const MARKERS: &[&str] = &[
        "#[cfg(test)]",
        "#[test]",
        "#[tokio::test]",
        "@Test",
        "[Test]",
        "[Fact]",
        "[Theory]",
        "@pytest",
        "func Test",
    ];
    let mut current = Some(node);
    let mut hops = 0;
    while let Some(scope) = current {
        if hops > 64 {
            break;
        }
        hops += 1;
        // A test block's own header is short; sampling its opening bytes avoids reading a whole
        // module body to answer a boolean.
        let start = scope.start_byte();
        let end = start.saturating_add(96).min(bytes.len());
        if start < end
            && let Ok(header) = std::str::from_utf8(&bytes[start..end])
        {
            let header = header.trim_start();
            if MARKERS.iter().any(|marker| header.starts_with(marker))
                || header.starts_with("mod tests")
                || header.starts_with("describe(")
                || header.starts_with("class Test")
            {
                return true;
            }
        }
        // A preceding sibling carries the attribute in languages that attach it separately.
        if let Some(previous) = scope.prev_sibling() {
            let start = previous.start_byte();
            let end = previous.end_byte().min(start.saturating_add(32));
            if start < end
                && let Ok(text) = std::str::from_utf8(&bytes[start..end])
                && MARKERS
                    .iter()
                    .any(|marker| text.trim_start().starts_with(marker))
            {
                return true;
            }
        }
        current = scope.parent();
    }
    false
}

/// The path in front of `name` in its `use` declaration, through every brace group around it:
/// `a::b` for `c` in `use a::{b::c as d}`. `None` when nothing is in front.
fn rust_use_path(name: Node<'_>, source: &str) -> Option<String> {
    let mut path: Vec<&str> = successors(name.parent(), Node::parent)
        .take_while(|node| node.kind() != RUST_USE_KIND)
        .filter(|node| RUST_PATH_KINDS.contains(&node.kind()))
        .filter_map(|node| node.child_by_field_name(RUST_PATH_FIELD))
        .filter_map(|prefix| prefix.utf8_text(source.as_bytes()).ok())
        .collect();
    path.reverse();
    (!path.is_empty()).then(|| path.join(PATH_SEPARATOR))
}

#[cfg(test)]
mod tests {
    use test_case::test_case;
    use workcell_syntax_runtime::RuntimeOptions;

    use super::*;

    /// Room for a fresh guest instance and a small parse, not for parsing [`HUGE_FUNCTION`]
    /// [`HUGE_FUNCTIONS`] times, which runs the guest out of memory.
    const TRAPPING_MEMORY_LIMIT_BYTES: usize = 80 << 20;
    const HUGE_FUNCTION: &str = "fn a() {}\n";
    /// Fewer nodes than the guest's node ceiling, so only memory stops the parse.
    const HUGE_FUNCTIONS: usize = 100_000;
    const SMALL_SOURCE: &str = "fn small() { helper(); }\n";

    fn facts(source: &str, language: Language) -> FileFacts {
        extract(source, language, ExtractLimits::default()).expect("parses")
    }

    #[test_case("<?php function run($object) { return clone($object, ['name' => value()]); }", "value" ; "clone arguments")]
    #[test_case("<?php function run() { return apply(?, 1); }", "apply" ; "partial application")]
    fn php_modern_calls_keep_their_enclosing_function(source: &str, callee: &str) {
        let facts = facts(source, Language::Php);
        assert!(!facts.parse_error);
        let caller = facts
            .definitions
            .iter()
            .position(|definition| definition.name == "run")
            .unwrap();
        let call = facts
            .references
            .iter()
            .find(|reference| reference.name == callee)
            .unwrap();
        assert_eq!(call.kind, ReferenceKind::Call);
        assert_eq!(call.enclosing, Some(caller));
    }

    #[test]
    fn php_dynamic_partial_calls_do_not_invent_named_edges() {
        let facts = facts(
            "<?php function run($object, $method, $callback) { $object->$method(?); $callback(?); }",
            Language::Php,
        );
        assert!(!facts.parse_error);
        assert!(facts.references.is_empty());
        assert_eq!(facts.definitions.len(), 1);
        assert_eq!(facts.definitions[0].name, "run");
    }

    #[test]
    fn go_alias_spans_do_not_steal_calls_from_the_enclosing_function() {
        const SOURCE: &str = "package example\ntype Alias = Target\nfunc run() { type Local = Target; helper() }\nfunc helper() {}\n";
        let facts = facts(SOURCE, Language::Go);
        assert!(!facts.parse_error);
        for (name, declaration) in [("Alias", "Alias = Target"), ("Local", "Local = Target")] {
            let definition = facts
                .definitions
                .iter()
                .find(|definition| definition.name == name)
                .unwrap();
            assert_eq!(definition.kind, SymbolKind::Class);
            assert_eq!(
                &SOURCE[definition.span.start..definition.span.end],
                declaration
            );
        }
        let caller = facts
            .definitions
            .iter()
            .position(|definition| definition.name == "run")
            .unwrap();
        assert_eq!(facts.references.len(), 1);
        assert_eq!(facts.references[0].name, "helper");
        assert_eq!(facts.references[0].kind, ReferenceKind::Call);
        assert_eq!(facts.references[0].enclosing, Some(caller));
    }

    #[test]
    fn go_aliases_respect_the_definition_bound() {
        let facts = extract(
            "package example\ntype First = int\ntype Second = string\n",
            Language::Go,
            ExtractLimits {
                max_definitions_per_file: 1,
                ..ExtractLimits::default()
            },
        )
        .unwrap();
        assert_eq!(facts.definitions.len(), 1);
        assert_eq!(facts.definitions[0].name, "First");
        assert!(facts.definitions_truncated);
        assert!(facts.references.is_empty());
    }

    #[test_case(Language::Go, "package example\nfunc run() { var local = helper() }\n" ; "go_local_var")]
    #[test_case(Language::Go, "package example\nfunc run() { var (\nlocal = helper()\n) }\n" ; "go_local_var_group")]
    #[test_case(Language::Go, "package example\nfunc run() { const local = helper() }\n" ; "go_local_const")]
    #[test_case(Language::Go, "package example\nfunc run() { const (\nlocal = helper()\n) }\n" ; "go_local_const_group")]
    #[test_case(Language::Go, "package example\nfunc (w Widget) run() { var local = helper() }\n" ; "go_method")]
    #[test_case(Language::Go, "package example\nfunc run() { f := func() { var local = helper() }; _ = f }\n" ; "go_closure")]
    #[test_case(Language::Rust, "fn run() { const LOCAL: usize = helper(); }" ; "rust_local_const")]
    #[test_case(Language::Rust, "fn run() { static LOCAL: usize = helper(); }" ; "rust_local_static")]
    #[test_case(Language::Rust, "impl Widget { fn run() { const LOCAL: usize = helper(); } }" ; "rust_method")]
    #[test_case(Language::Rust, "fn run() { let f = || { static LOCAL: usize = helper(); }; }" ; "rust_closure")]
    #[test_case(Language::Rust, "fn run() { if ready { const LOCAL: usize = helper(); } }" ; "rust_nested_block")]
    fn local_initializers_keep_the_enclosing_callable(language: Language, source: &str) {
        let facts = facts(source, language);
        assert!(!facts.parse_error);
        assert!(
            facts
                .definitions
                .iter()
                .all(|definition| definition.kind != SymbolKind::Constant)
        );
        let caller = facts
            .definitions
            .iter()
            .position(|definition| definition.name == "run")
            .unwrap();
        assert_eq!(facts.references.len(), 1);
        assert_eq!(facts.references[0].name, "helper");
        assert_eq!(facts.references[0].kind, ReferenceKind::Call);
        assert_eq!(facts.references[0].enclosing, Some(caller));
    }

    #[test_case("var First = first()\nvar Second = second()\n" ; "individual_vars")]
    #[test_case("var (\nFirst = first()\nSecond = second()\n)\n" ; "grouped_vars")]
    #[test_case("const First = first()\nconst Second = second()\n" ; "individual_consts")]
    #[test_case("const (\nFirst = first()\nSecond = second()\n)\n" ; "grouped_consts")]
    fn go_package_initializers_belong_to_their_own_spec(declarations: &str) {
        let source = format!("package example\n{declarations}");
        let facts = facts(&source, Language::Go);
        assert!(!facts.parse_error);
        assert_eq!(facts.definitions.len(), 2);
        assert_eq!(facts.references.len(), 2);
        for (index, (name, call)) in [("First", "first"), ("Second", "second")]
            .into_iter()
            .enumerate()
        {
            let definition = &facts.definitions[index];
            assert_eq!(definition.name, name);
            assert_eq!(definition.kind, SymbolKind::Constant);
            assert_eq!(
                &source[definition.span.start..definition.span.end],
                format!("{name} = {call}()")
            );
            let reference = facts
                .references
                .iter()
                .find(|reference| reference.name == call)
                .unwrap();
            assert_eq!(reference.kind, ReferenceKind::Call);
            assert_eq!(reference.enclosing, Some(index));
        }
    }

    #[test_case("const VALUE: usize = helper();" ; "crate_const")]
    #[test_case("static VALUE: usize = helper();" ; "crate_static")]
    #[test_case("mod nested { const VALUE: usize = helper(); }" ; "module_const")]
    #[test_case("mod nested { static VALUE: usize = helper(); }" ; "module_static")]
    #[test_case("impl Widget { const VALUE: usize = helper(); }" ; "associated_const")]
    #[test_case("trait Contract { const VALUE: usize = helper(); }" ; "trait_default")]
    fn rust_item_constants_keep_their_initializers(source: &str) {
        let facts = facts(source, Language::Rust);
        assert!(!facts.parse_error);
        let index = facts
            .definitions
            .iter()
            .position(|definition| definition.name == "VALUE")
            .unwrap();
        assert_eq!(facts.definitions[index].kind, SymbolKind::Constant);
        assert_eq!(facts.references.len(), 1);
        assert_eq!(facts.references[0].name, "helper");
        assert_eq!(facts.references[0].enclosing, Some(index));
    }

    #[test_case("trait Contract { const VALUE: usize; }" ; "trait_requirement")]
    #[test_case("unsafe extern \"C\" { static VALUE: usize; }" ; "foreign_static")]
    fn rust_item_constants_without_initializers_remain_visible(source: &str) {
        let facts = facts(source, Language::Rust);
        assert!(!facts.parse_error);
        assert!(facts.references.is_empty());
        assert_eq!(
            facts
                .definitions
                .iter()
                .filter(|definition| definition.kind == SymbolKind::Constant)
                .map(|definition| definition.name.as_str())
                .collect::<Vec<_>>(),
            ["VALUE"]
        );
    }

    #[test]
    fn attributes_a_call_to_the_method_that_contains_it() {
        // The regression ripwire paid for: when the method span is the whole impl block, this call
        // is attributed to an arbitrary sibling and `helper` appears to call itself.
        let source = "
struct Widget;
impl Widget {
    fn bump(&self) -> u32 { Self::helper() }
    fn helper() -> u32 { 1 }
}
";
        let facts = facts(source, Language::Rust);
        let bump = facts
            .definitions
            .iter()
            .position(|definition| definition.name == "bump")
            .expect("bump");
        let call = facts
            .references
            .iter()
            .find(|reference| reference.name == "helper")
            .expect("call to helper");
        assert_eq!(call.enclosing, Some(bump));
    }

    #[test]
    fn a_file_scope_reference_has_no_enclosing_definition() {
        let source = "
import os
os.getcwd()

def later():
    pass
";
        let facts = facts(source, Language::Python);
        let call = facts
            .references
            .iter()
            .find(|reference| reference.name == "getcwd")
            .expect("call");
        assert_eq!(call.enclosing, None);
    }

    #[test]
    fn dedup_keeps_the_more_specific_kind_and_the_wider_span() {
        // `bump` matches both the method and the general function pattern in the Rust query.
        let source = "
struct Widget;
impl Widget {
    fn bump(&self) -> u32 { 1 }
}
";
        let facts = facts(source, Language::Rust);
        let bump: Vec<_> = facts
            .definitions
            .iter()
            .filter(|definition| definition.name == "bump")
            .collect();
        assert_eq!(bump.len(), 1, "duplicate captures were not merged");
        assert_eq!(bump[0].kind, SymbolKind::Method);
    }

    #[test]
    fn definitions_are_ordered_by_span_start() {
        let source = "
fn first() {}
fn second() {}
fn third() {}
";
        let facts = facts(source, Language::Rust);
        let starts: Vec<_> = facts
            .definitions
            .iter()
            .map(|definition| definition.span.start)
            .collect();
        let mut sorted = starts.clone();
        sorted.sort_unstable();
        assert_eq!(starts, sorted);
    }

    #[test]
    fn config_lanes_never_yield_call_references() {
        let source = "
[package]
name = \"catalog\"
";
        let facts = facts(source, Language::Toml);
        assert!(
            facts
                .references
                .iter()
                .all(|reference| reference.kind != ReferenceKind::Call)
        );
    }

    #[test]
    fn test_scope_is_syntactic_not_path_based() {
        let source = "
fn production() {}

#[cfg(test)]
mod tests {
    #[test]
    fn checks_something() { production(); }
}
";
        let facts = facts(source, Language::Rust);
        let production = facts
            .definitions
            .iter()
            .find(|definition| definition.name == "production")
            .expect("production");
        let checker = facts
            .definitions
            .iter()
            .find(|definition| definition.name == "checks_something")
            .expect("test fn");
        assert!(!production.test_scope);
        assert!(checker.test_scope);
    }

    #[test]
    fn complexity_counts_branches_in_the_body() {
        let source = "
fn plain() { let _ = 1; }
fn branchy(value: u32) -> u32 {
    if value > 2 { return 1; }
    match value { 0 => 1, _ => 2 }
}
";
        let facts = facts(source, Language::Rust);
        let plain = facts
            .definitions
            .iter()
            .find(|definition| definition.name == "plain")
            .expect("plain");
        let branchy = facts
            .definitions
            .iter()
            .find(|definition| definition.name == "branchy")
            .expect("branchy");
        assert_eq!(plain.metrics.complexity, 1);
        assert!(branchy.metrics.complexity > plain.metrics.complexity);
        assert_eq!(branchy.metrics.parameters, 1);
    }

    #[test_case(Language::C, "int caller(int v) { return callee(v); }", "caller" ; "a c function")]
    #[test_case(Language::C, "char *caller(void) { return callee(); }", "caller" ; "a c function returning a pointer")]
    #[test_case(Language::C, "char **caller(void) { return callee(); }", "caller" ; "a c function returning a pointer to a pointer")]
    #[test_case(Language::Cpp, "template <typename T> T caller(T v) { return callee(v); }", "caller" ; "a function template")]
    #[test_case(Language::Cpp, "char *caller() { return callee(); }", "caller" ; "a function returning a pointer")]
    #[test_case(Language::Cpp, "char **caller() { return callee(); }", "caller" ; "a function returning a pointer to a pointer")]
    #[test_case(Language::Cpp, "int &caller() { return callee(); }", "caller" ; "a function returning a reference")]
    #[test_case(Language::Cpp, "class W { int caller() { return callee(); } };", "caller" ; "an inline method")]
    #[test_case(Language::Cpp, "class W { bool operator<(const W &o) const { return callee(o); } };", "operator<" ; "an inline operator")]
    #[test_case(Language::Cpp, "class W { operator bool() const { return callee(); } };", "operator bool() const" ; "an inline conversion operator")]
    #[test_case(Language::Cpp, "int W::caller() { return callee(); }", "caller" ; "an out of line method")]
    #[test_case(Language::Cpp, "void a::W::caller() { callee(); }", "W::caller" ; "a method qualified twice")]
    #[test_case(Language::Cpp, "W *W::caller() { return callee(); }", "caller" ; "a method returning a pointer")]
    #[test_case(Language::Cpp, "char **W::caller() { return callee(); }", "caller" ; "a method returning a pointer to a pointer")]
    #[test_case(Language::Cpp, "W &W::caller() { return callee(); }", "caller" ; "a method returning a reference")]
    #[test_case(Language::Cpp, "bool W::operator==(const W &o) const { return callee(o); }", "operator==" ; "an out of line operator")]
    #[test_case(Language::Cpp, "W::operator bool() const { return callee(); }", "operator bool() const" ; "an out of line conversion operator")]
    #[test_case(Language::Cuda, "__global__ void caller(float *d) { callee(d); }", "caller" ; "a cuda kernel")]
    #[test_case(Language::ObjC, "char *caller(void) { return callee(); }", "caller" ; "an objc c function")]
    #[test_case(Language::ObjC, "@implementation W\n- (void)caller { [self callee]; }\n@end\n", "caller" ; "an objc method")]
    fn a_c_family_call_is_attributed_to_the_definition_whose_body_holds_it(
        language: Language,
        source: &str,
        caller: &str,
    ) {
        let facts = facts(source, language);
        let call = facts
            .references
            .iter()
            .find(|reference| reference.name == "callee")
            .expect("call to callee");
        let enclosing = call
            .enclosing
            .map(|index| facts.definitions[index].name.as_str());
        assert_eq!(enclosing, Some(caller));
    }

    #[test_case(Language::C ; "c")]
    #[test_case(Language::Cpp ; "cpp")]
    #[test_case(Language::Cuda ; "cuda")]
    #[test_case(Language::ObjC ; "objc")]
    fn a_c_family_function_spans_its_body_and_keeps_its_parameters(language: Language) {
        let source = "int *pick(int a, int b)\n{\n    if (a) { return 0; }\n    return 0;\n}\n";
        let facts = facts(source, language);
        let pick = facts
            .definitions
            .iter()
            .find(|definition| definition.name == "pick")
            .expect("pick");
        assert_eq!(pick.lines, LineSpan { start: 1, end: 5 });
        assert_eq!(pick.metrics.complexity, 2);
        assert_eq!(pick.metrics.parameters, 2);
    }

    #[test]
    fn extraction_is_deterministic_across_repeated_runs() {
        let source = include_str!("extract.rs");
        let first = facts(source, Language::Rust);
        let second = facts(source, Language::Rust);
        let names = |facts: &FileFacts| {
            facts
                .definitions
                .iter()
                .map(|definition| (definition.name.clone(), definition.span.start))
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&first), names(&second));
    }

    #[test_case("fn c() { helper(); }", "helper", CallForm::Bare, None ; "a bare call")]
    #[test_case("fn c(v: V) { v.clone(); }", "clone", CallForm::Member, None ; "a member call")]
    #[test_case("fn c() { Vec::<u32>::new(); }", "new", CallForm::Qualified, Some("Vec") ; "a turbofish type")]
    #[test_case("fn c() { crate::a::Widget::new(); }", "new", CallForm::Qualified, Some("Widget") ; "a crate path")]
    #[test_case("fn c() { a::Widget::<T>::new(); }", "new", CallForm::Qualified, Some("Widget") ; "a generic type in a module")]
    #[test_case("fn c() { Self::helper(); }", "helper", CallForm::Qualified, Some("Self") ; "the self type")]
    #[test_case("fn c(v: u8) { std::mem::take(v); }", "take", CallForm::Qualified, Some("std") ; "a std path")]
    #[test_case("fn c() { <W as Shape>::area(); }", "area", CallForm::Qualified, None ; "a qualified self type")]
    #[test_case("fn c() { generic::<u32>(1); }", "generic", CallForm::Bare, None ; "a turbofish on a bare function")]
    #[test_case("fn c() { W::assoc::<u8>(2); }", "assoc", CallForm::Qualified, Some("W") ; "a turbofish on an associated function")]
    #[test_case("fn c(x: u8) { crate::m::f::<T>(x); }", "f", CallForm::Qualified, Some("m") ; "a turbofish on a module path")]
    #[test_case("fn c(w: W) { w.meth::<u32>(4); }", "meth", CallForm::Member, None ; "a turbofish on a method")]
    fn a_rust_call_records_its_form_and_its_normalized_qualifier(
        source: &str,
        name: &str,
        form: CallForm,
        qualifier: Option<&str>,
    ) {
        let facts = facts(source, Language::Rust);
        let calls: Vec<_> = facts
            .references
            .iter()
            .filter(|reference| reference.name == name)
            .collect();
        assert_eq!(calls.len(), 1, "one reference per call: {calls:?}");
        assert_eq!(calls[0].call_form, form);
        assert_eq!(calls[0].qualifier.as_deref(), qualifier);
    }

    #[test_case(Language::Rust, "use a::b::c as d;", &[(Some("d"), Some("c"), Some("a::b"))] ; "a rust rename")]
    #[test_case(Language::Rust, "use a::b::{c as d, e};", &[(Some("d"), Some("c"), Some("a::b"))] ; "a rust rename in a brace group")]
    #[test_case(Language::Rust, "use a::{b::{c as d}, e::f as g};", &[(Some("d"), Some("c"), Some("a::b")), (Some("g"), Some("f"), Some("a::e"))] ; "rust renames in nested groups")]
    #[test_case(Language::Rust, "use a as b;", &[(Some("b"), Some("a"), None)] ; "a renamed rust crate")]
    #[test_case(Language::Rust, "use a::b::c;", &[] ; "a plain rust import")]
    #[test_case(Language::TypeScript, "import { a, b as c } from './m';", &[(Some("a"), Some("a"), Some("./m")), (Some("c"), Some("b"), Some("./m"))] ; "typescript imports")]
    #[test_case(Language::TypeScript, "import * as m from './m';", &[(Some("m"), None, Some("./m"))] ; "a typescript namespace")]
    #[test_case(Language::TypeScript, "import { default as m } from './m';", &[] ; "a typescript default export")]
    #[test_case(Language::TypeScript, "export { a, b as c } from './m';", &[(Some("a"), Some("a"), Some("./m")), (Some("c"), Some("b"), Some("./m"))] ; "typescript re exports")]
    #[test_case(Language::TypeScript, "export * from './m';", &[(None, None, Some("./m"))] ; "a typescript re export of all")]
    #[test_case(Language::TypeScript, "export { a as b };", &[(Some("b"), Some("a"), None)] ; "a renamed typescript export")]
    #[test_case(Language::Python, "import m\nimport a.b\nimport c.d as e\n", &[(Some("m"), None, Some("m")), (Some("e"), None, Some("c.d"))] ; "python modules")]
    #[test_case(Language::Python, "from .m import a, b as c\n", &[(Some("a"), Some("a"), Some(".m")), (Some("c"), Some("b"), Some(".m"))] ; "python names")]
    #[test_case(Language::Kotlin, "import a.b.C as D\nimport a.b.E\n", &[(Some("D"), Some("C"), Some("a.b"))] ; "a kotlin rename")]
    fn a_file_links_the_names_it_imports_and_exports(
        language: Language,
        source: &str,
        expected: &[(Option<&str>, Option<&str>, Option<&str>)],
    ) {
        let facts = facts(source, language);
        let links: Vec<_> = facts
            .links
            .iter()
            .map(|link| {
                (
                    link.local.as_deref(),
                    link.original.as_deref(),
                    link.module.as_deref(),
                )
            })
            .collect();
        assert_eq!(links, expected);
    }

    #[test_case("impl<T> Foo<T> { fn a(&self) {} }", Some("Foo") ; "a generic impl")]
    #[test_case("impl ui::Foo { fn a(&self) {} }", Some("Foo") ; "a path impl")]
    #[test_case("impl<'a> Shape for &'a mut Foo { fn a(&self) {} }", Some("Foo") ; "a trait impl for a reference")]
    #[test_case("trait Shape { fn a(&self) {} }", Some("Shape") ; "a trait default method")]
    #[test_case("mod m { fn a() {} }", None ; "a function in an inline module")]
    #[test_case("fn a() {}", None ; "a free function")]
    fn a_rust_definition_records_the_type_that_owns_it(source: &str, owner: Option<&str>) {
        let facts = facts(source, Language::Rust);
        let definition = facts
            .definitions
            .iter()
            .find(|definition| definition.name == "a")
            .expect("a");
        assert_eq!(definition.owner.as_deref(), owner);
    }

    #[test_case("class Foo { a() {} }", Language::TypeScript, Some("Foo") ; "a typescript method")]
    #[test_case("interface Shape { a(): void; }", Language::TypeScript, Some("Shape") ; "a typescript interface member")]
    #[test_case("function f() { function a() {} }", Language::TypeScript, None ; "a typescript local function")]
    #[test_case("class Foo:\n    def a(self):\n        pass\n", Language::Python, Some("Foo") ; "a python method")]
    #[test_case("class Foo:\n    def m(self):\n        def a():\n            pass\n", Language::Python, None ; "a python function inside a method")]
    #[test_case("def a():\n    pass\n", Language::Python, None ; "a python function")]
    #[test_case("package p\nfunc (s *Store) a() {}\n", Language::Go, Some("Store") ; "a go pointer receiver")]
    #[test_case("package p\nfunc (s Store[T]) a() {}\n", Language::Go, Some("Store") ; "a go generic receiver")]
    #[test_case("package p\nfunc a() {}\n", Language::Go, None ; "a go function")]
    fn a_member_records_the_type_that_holds_it(
        source: &str,
        language: Language,
        owner: Option<&str>,
    ) {
        let facts = facts(source, language);
        let definition = facts
            .definitions
            .iter()
            .find(|definition| definition.name == "a")
            .expect("a");
        assert_eq!(definition.owner.as_deref(), owner);
    }

    #[test]
    fn a_rust_file_mentions_the_types_and_imports_it_spells() {
        let facts = facts(
            "use std::collections::HashMap;\nuse crate::store::{Store as Shelf};\nfn c(w: &Widget) { Panel::open(); }",
            Language::Rust,
        );
        for name in ["HashMap", "Shelf", "Widget", "Panel"] {
            assert!(
                facts.mentions.binary_search(&name.to_owned()).is_ok(),
                "{name} missing from {:?}",
                facts.mentions
            );
        }
        let import = facts
            .references
            .iter()
            .find(|reference| reference.name == "HashMap")
            .expect("import");
        assert_eq!(import.kind, ReferenceKind::Import);
        assert_eq!(import.qualifier.as_deref(), Some("std"));
    }

    #[test_case(Language::Rust, "fn a() { let x = 1 }", ";" ; "rust_statement_without_semicolon")]
    #[test_case(Language::Go, "package p\nfunc a() { b(1 }\n", ")" ; "go_unclosed_call")]
    fn a_missing_token_is_reported_zero_width_by_name(
        language: Language,
        source: &str,
        missing: &str,
    ) {
        let facts = facts(source, language);
        assert!(facts.parse_error);
        let error = facts
            .syntax_errors
            .iter()
            .find(|error| matches!(&error.kind, SyntaxErrorKind::Missing { .. }))
            .unwrap_or_else(|| panic!("no MISSING node in {:?}", facts.syntax_errors));
        assert_eq!(
            error.kind,
            SyntaxErrorKind::Missing {
                what: missing.to_owned()
            }
        );
        assert_eq!(error.kind.to_string(), format!("missing `{missing}`"));
        assert!(error.span.is_empty());
    }

    #[test]
    fn an_error_node_is_reported_with_its_span_and_line() {
        const SOURCE: &str = "fn ok() {}\nfn broken() { let = ; }\n";
        let facts = facts(SOURCE, Language::Rust);
        assert!(facts.parse_error);
        let error = facts
            .syntax_errors
            .iter()
            .find(|error| error.kind == SyntaxErrorKind::Error)
            .unwrap_or_else(|| panic!("no ERROR node in {:?}", facts.syntax_errors));
        assert_eq!(error.line, 2);
        assert!(!error.span.is_empty());
        assert!(SOURCE[error.span.start..error.span.end].contains('='));
    }

    #[test]
    fn a_clean_file_has_no_syntax_errors() {
        let facts = facts("fn a() { let x = 1; }", Language::Rust);
        assert!(!facts.parse_error);
        assert!(facts.syntax_errors.is_empty());
        assert!(!facts.syntax_errors_truncated);
    }

    #[test]
    fn syntax_errors_stop_at_the_ceiling_and_say_so() {
        let source = "fn a() { let x = 1 }\n".repeat(8);
        let facts = extract(
            &source,
            Language::Rust,
            ExtractLimits {
                max_syntax_errors_per_file: 2,
                ..ExtractLimits::default()
            },
        )
        .expect("parses");
        assert_eq!(facts.syntax_errors.len(), 2);
        assert!(facts.syntax_errors_truncated);
        assert!(facts.parse_error);
    }

    #[test_case(Language::Rust, "fn c(v: V) { v.render(); }", "render", "v" ; "rust_member_call")]
    #[test_case(Language::Rust, "fn c() { crate::ui::Widget::open(); }", "open", "crate" ; "rust_path_call")]
    #[test_case(Language::Python, "def c(obj):\n    obj.render()\n", "render", "obj" ; "python_member_call")]
    #[test_case(Language::TypeScript, "function c(o: O) { o.render(); }", "render", "o" ; "typescript_member_call")]
    fn a_reference_records_where_its_name_is_not_only_where_it_starts(
        language: Language,
        source: &str,
        name: &str,
        start: &str,
    ) {
        let facts = facts(source, language);
        let reference = facts
            .references
            .iter()
            .find(|reference| reference.name == name)
            .expect("reference");
        assert_eq!(
            &source[reference.name_span.start..reference.name_span.end],
            name
        );
        assert!(source[reference.byte..].starts_with(start));
    }

    #[test]
    fn a_definition_records_its_name_span() {
        const SOURCE: &str = "struct W;\nimpl W { pub fn render(&self) {} }";
        let facts = facts(SOURCE, Language::Rust);
        for definition in &facts.definitions {
            assert_eq!(
                &SOURCE[definition.name_span.start..definition.name_span.end],
                definition.name
            );
        }
    }

    #[test_case(Language::Rust, "pub fn add(a: u32,\n        b: u32) -> u32 { a + b }", "add", "pub fn add(a: u32, b: u32) -> u32" ; "rust_multiline_function")]
    #[test_case(Language::Rust, "pub struct Widget<T> { value: T }", "Widget", "pub struct Widget<T>" ; "rust_struct")]
    #[test_case(Language::Rust, "const LIMIT: usize = 4;\n", "LIMIT", "const LIMIT: usize = 4;" ; "rust_const_without_body")]
    #[test_case(Language::Python, "def area(w, h):\n    return w * h\n", "area", "def area(w, h):" ; "python_function")]
    #[test_case(Language::Go, "package p\nfunc Area(w, h int) int {\n\treturn w * h\n}\n", "Area", "func Area(w, h int) int" ; "go_function")]
    #[test_case(Language::TypeScript, "class Shape extends Base {\n  area(): number { return 1; }\n}\n", "area", "area(): number" ; "typescript_method")]
    fn a_definition_records_its_signature_up_to_the_body(
        language: Language,
        source: &str,
        name: &str,
        signature: &str,
    ) {
        let facts = facts(source, language);
        let definition = facts
            .definitions
            .iter()
            .find(|definition| definition.name == name)
            .expect("definition");
        assert_eq!(definition.signature.as_deref(), Some(signature));
    }

    #[test]
    fn a_long_signature_is_cut_on_a_character_boundary_and_marked() {
        const MAXIMUM: usize = 8;
        let facts = extract(
            "fn größe_berechnen(eingabe: u32) -> u32 { eingabe }",
            Language::Rust,
            ExtractLimits {
                max_signature_bytes: MAXIMUM,
                ..ExtractLimits::default()
            },
        )
        .expect("parses");
        let signature = facts.definitions[0]
            .signature
            .as_deref()
            .expect("signature");
        let kept = signature
            .strip_suffix(TRUNCATION_MARK)
            .expect("a cut signature ends in the mark");
        assert_eq!(kept, "fn grö");
    }

    fn documentation_of(facts: &FileFacts, name: &str) -> Option<String> {
        facts
            .definitions
            .iter()
            .find(|definition| definition.name == name)
            .expect("definition")
            .documentation
            .clone()
    }

    #[test_case(Language::TypeScript, "function outer() { const gen = function* () { yield 1; }; }\n", SymbolKind::Function ; "typescript_generator")]
    #[test_case(Language::TypeScript, "function outer() { const gen = async function* () { yield 1; }; }\n", SymbolKind::Function ; "typescript_async_generator")]
    #[test_case(Language::JavaScript, "function outer() { const gen = function* () { yield 1; }; }\n", SymbolKind::Function ; "javascript_generator")]
    #[test_case(Language::TypeScript, "function outer() { const gen = (function* () { yield 1; }) as Gen; }\n", SymbolKind::Function ; "typescript_cast_generator")]
    #[test_case(Language::TypeScript, "export const gen = function* () { yield 1; };\n", SymbolKind::Constant ; "typescript_module_generator_like_a_module_arrow")]
    fn a_generator_function_value_is_indexed_like_an_arrow(
        language: Language,
        source: &str,
        expected: SymbolKind,
    ) {
        let kinds = |source: &str| -> Vec<SymbolKind> {
            facts(source, language)
                .definitions
                .iter()
                .filter(|definition| definition.name == "gen")
                .map(|definition| definition.kind)
                .collect()
        };
        let arrow = source
            .replace("async function* () { yield 1; }", "async () => 1")
            .replace("function* () { yield 1; }", "() => 1");
        assert_eq!(kinds(source), [expected]);
        assert_eq!(kinds(source), kinds(&arrow));
    }

    #[test_case(Language::Rust, "/// Adds two numbers.\n///\n/// Returns the sum.\n#[inline]\n#[must_use]\npub fn add(a: u32, b: u32) -> u32 { a + b }\n", "add", Some("Adds two numbers.\n\nReturns the sum.") ; "rust_line_doc_over_attributes")]
    #[test_case(Language::Rust, "/** Block doc. */\nstruct Widget;\n", "Widget", Some("Block doc.") ; "rust_block_doc")]
    #[test_case(Language::Rust, "impl W {\n    /// Draws it.\n    ///\n    ///     indented code\n    fn draw(&self) {}\n}\n", "draw", Some("Draws it.\n\n    indented code") ; "rust_method_keeps_relative_indentation")]
    #[test_case(Language::Rust, "// Not documentation.\nfn plain() {}\n", "plain", None ; "rust_plain_comment")]
    #[test_case(Language::Rust, "//// Not documentation either.\nfn banner() {}\n", "banner", None ; "rust_quadruple_slash")]
    #[test_case(Language::Rust, "//! Module docs.\nfn first() {}\n", "first", None ; "rust_inner_doc")]
    #[test_case(Language::Rust, "/// Orphaned.\n\nfn later() {}\n", "later", None ; "rust_blank_line_gap")]
    #[test_case(Language::Rust, "/// Kept.\n// note\nfn noted() {}\n", "noted", Some("Kept.") ; "rust_plain_comment_inside_run")]
    #[test_case(Language::TypeScript, "/**\n * Builds a widget.\n * @param name The name.\n */\nexport function build(name: string) {}\n", "build", Some("Builds a widget.\n@param name The name.") ; "typescript_jsdoc_on_export")]
    #[test_case(Language::TypeScript, "/** Doubles it. */\nexport const double = (value: number) => value * 2;\n", "double", Some("Doubles it.") ; "typescript_exported_arrow")]
    #[test_case(Language::JavaScript, "// Not JSDoc.\nfunction plain() {}\n", "plain", None ; "javascript_plain_comment")]
    #[test_case(Language::Python, "def area(w, h):\n    \"\"\"Computes the area.\n\n    Width times height.\n    \"\"\"\n    return w * h\n", "area", Some("Computes the area.\n\nWidth times height.") ; "python_docstring")]
    #[test_case(Language::Python, "class Shape:\n    '''A shape.'''\n", "Shape", Some("A shape.") ; "python_class_docstring")]
    #[test_case(Language::Python, "# Squares it.\n@cache\ndef square(x):\n    return x * x\n", "square", Some("Squares it.") ; "python_comment_over_decorator")]
    #[test_case(Language::Java, "class W {\n  /**\n   * Renders the widget.\n   */\n  @Override\n  public void render() {}\n}\n", "render", Some("Renders the widget.") ; "java_javadoc_over_annotation")]
    #[test_case(Language::CSharp, "class W {\n  /// <summary>Renders.</summary>\n  public void Render() {}\n}\n", "Render", Some("<summary>Renders.</summary>") ; "csharp_xml_doc")]
    #[test_case(Language::Go, "package p\n\n// Area computes the area.\nfunc Area() int { return 1 }\n", "Area", Some("Area computes the area.") ; "go_comment")]
    #[test_case(Language::Go, "package p\n\nvar a = 1 // trailing\nfunc b() {}\n", "b", None ; "go_trailing_comment")]
    #[test_case(Language::Ruby, "# Greets.\ndef greet\nend\n", "greet", Some("Greets.") ; "ruby_hash_comment")]
    #[test_case(Language::Typst, "/// Wraps a remark.\n/// - body (content): The remark.\n#let note(body) = box(body)\n", "note", Some("Wraps a remark.\n- body (content): The remark.") ; "typst_triple_slash_over_let")]
    #[test_case(Language::Typst, "// Not documentation.\n#let accent = red\n", "accent", None ; "typst_plain_comment")]
    #[test_case(Language::Typst, "/// Orphaned.\n\n#let later = 1\n", "later", None ; "typst_blank_line_gap")]
    fn a_definition_records_the_documentation_above_it(
        language: Language,
        source: &str,
        name: &str,
        expected: Option<&str>,
    ) {
        let facts = facts(source, language);
        assert!(!facts.parse_error);
        assert_eq!(documentation_of(&facts, name).as_deref(), expected);
    }

    #[test]
    fn long_documentation_is_cut_at_the_byte_limit_and_marked() {
        const MAXIMUM: usize = 12;
        let facts = extract(
            "/// Größe berechnen, sorgfältig.\nfn size() {}\n",
            Language::Rust,
            ExtractLimits {
                max_documentation_bytes: MAXIMUM,
                ..ExtractLimits::default()
            },
        )
        .expect("parses");
        let documentation = documentation_of(&facts, "size").expect("documentation");
        assert_eq!(documentation, format!("Größe bere{TRUNCATION_MARK}"));
    }

    #[test]
    fn long_documentation_keeps_its_opening_lines() {
        let source = format!(
            "{}fn verbose() {{}}\n",
            (0..MAX_DOCUMENTATION_LINES * 2)
                .map(|line| format!("/// line {line}\n"))
                .collect::<String>()
        );
        let documentation =
            documentation_of(&facts(&source, Language::Rust), "verbose").expect("documentation");
        assert!(documentation.starts_with("line 0\nline 1\n"));
        assert_eq!(documentation.lines().count(), MAX_DOCUMENTATION_LINES);
        assert!(documentation.ends_with(TRUNCATION_MARK));
    }

    #[test]
    fn a_file_that_traps_the_parser_is_skipped_while_the_rest_of_its_batch_extracts() {
        let runtime = SyntaxRuntime::new(RuntimeOptions {
            memory_limit_bytes: TRAPPING_MEMORY_LIMIT_BYTES,
            ..RuntimeOptions::default()
        })
        .expect("the runtime starts");
        let huge = HUGE_FUNCTION.repeat(HUGE_FUNCTIONS);
        let items = [SMALL_SOURCE, &huge, SMALL_SOURCE].map(|source| ExtractItem {
            path: "",
            source,
            language: Language::Rust,
        });
        let extracted = extract_batch_in(&runtime, &items, ExtractLimits::default(), items.len());
        assert_eq!(
            extracted.iter().map(Result::is_ok).collect::<Vec<_>>(),
            [true, false, true]
        );
        assert_eq!(extracted[1].as_ref().err(), Some(&SkipReason::ParserFailed));
        for facts in [&extracted[0], &extracted[2]] {
            let facts = facts.as_ref().expect("extracts");
            assert_eq!(facts.definitions[0].name, "small");
            assert_eq!(facts.references[0].name, "helper");
        }
    }

    #[test]
    fn limits_truncate_rather_than_fail() {
        let source = "fn a() {} fn b() {} fn c() {}";
        let limits = ExtractLimits {
            max_definitions_per_file: 1,
            ..ExtractLimits::default()
        };
        let facts = extract(source, Language::Rust, limits).expect("parses");
        assert!(facts.definitions_truncated);
        assert_eq!(facts.definitions.len(), 1);
    }
}
