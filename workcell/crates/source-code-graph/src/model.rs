//! The facts extraction produces and every later stage reads.
//!
//! These are plain data. Nothing here knows about the filesystem, a protocol, or a ranking, which
//! is what lets each stage be tested on hand-built inputs rather than a real tree.

use std::{
    fmt::{self, Display, Formatter},
    ops::Range,
};

use workcell_source_languages::{Language, ReferenceKind, SymbolKind};

/// An index into the sorted file list.
///
/// Files are numbered after the crawl sorts them by byte, so the same tree produces the same ids on
/// every run regardless of directory iteration order or how the parse work was scheduled.
pub type FileId = u32;

/// An index into the symbol table.
///
/// Not a pointer. Ids are assigned in `(file_id, byte_start)` order after extraction has been
/// merged and re-sorted, so they are stable across runs and usable as a deterministic tiebreak when
/// two symbols score identically.
pub type NodeId = u32;

/// A half-open byte range within one file.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ByteSpan {
    pub start: usize,
    pub end: usize,
}

impl ByteSpan {
    #[must_use]
    pub const fn len(self) -> usize {
        self.end.saturating_sub(self.start)
    }

    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.end <= self.start
    }

    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.start <= other.start && other.end <= self.end
    }
}

/// An inclusive 1-based line range.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LineSpan {
    pub start: usize,
    pub end: usize,
}

/// What a tree-sitter error node says went wrong.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SyntaxErrorKind {
    /// Text the grammar could not place: an `ERROR` node.
    Error,
    /// A token the parser inserted to recover: a zero-width `MISSING` node, named by its grammar
    /// kind (`;`, `)`, `identifier`).
    Missing { what: String },
}

impl Display for SyntaxErrorKind {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Error => formatter.write_str("syntax error"),
            Self::Missing { what } => write!(formatter, "missing `{what}`"),
        }
    }
}

/// One `ERROR` or `MISSING` node, outermost only: nothing inside an `ERROR` node is reported again.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyntaxError {
    pub kind: SyntaxErrorKind,
    /// Empty for a `MISSING` node: it marks where the token belongs.
    pub span: ByteSpan,
    /// The 1-based line of `span.start`.
    pub line: usize,
}

/// One file admitted to the crawl.
#[derive(Clone, Debug)]
pub struct SourceFile {
    pub id: FileId,
    /// Root-relative, forward-slash separated. Never an absolute path: nothing downstream should be
    /// able to reconstruct where the root lives.
    pub path: String,
    pub language: Language,
    pub bytes: usize,
    pub lines: usize,
    /// Type and import names the file spells, sorted and deduplicated.
    ///
    /// Evidence for the resolver, never a use site: a member call that could equally be a standard
    /// library method binds an in-tree method only when its file names the type that owns it.
    pub mentions: Vec<String>,
    /// What the file's imports and re-exports bind.
    pub links: Vec<Link>,
}

/// One name an import or re-export binds, and where it comes from.
///
/// `import { a as b } from './m'` binds `b` to `a` of `./m`. Recorded only where the resolver can
/// follow it: for Rust and Kotlin, only a rename.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Link {
    /// The name bound in this file, or `None` for `export * from`, which binds every name.
    pub local: Option<String>,
    /// The name in the module, or `None` when `local` binds the module itself.
    pub original: Option<String>,
    /// The module as written, or `None` for this file, as in `export { a as b }`.
    pub module: Option<String>,
}

impl SourceFile {
    #[must_use]
    pub fn mentions(&self, name: &str) -> bool {
        self.mentions
            .binary_search_by(|mention| mention.as_str().cmp(name))
            .is_ok()
    }

    /// The directory portion of the path, or an empty string at the root.
    ///
    /// Used by resolution tier two, which prefers a definition in the same directory.
    #[must_use]
    pub fn directory(&self) -> &str {
        match self.path.rfind('/') {
            Some(index) => &self.path[..index],
            None => "",
        }
    }
}

/// Structural metrics for one definition.
///
/// Every field is a count of something present in the syntax. None of them is an estimate, and none
/// of them is comparable across languages without care, which is why the renderer labels them
/// rather than combining them into a single score.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Metrics {
    /// Cyclomatic complexity: one plus the number of branch points in the body.
    pub complexity: u32,
    /// Physical lines the definition spans.
    pub lines: u32,
    /// Declared parameters.
    pub parameters: u32,
    /// Deepest nesting of block-introducing constructs inside the body.
    pub max_nesting: u32,
}

/// One definition extracted from one file.
#[derive(Clone, Debug)]
pub struct Definition {
    pub node: NodeId,
    pub file: FileId,
    pub name: String,
    pub kind: SymbolKind,
    /// The name token. Its start is half of the dedup identity.
    pub name_span: ByteSpan,
    /// The definition's own span: signature through closing delimiter.
    pub span: ByteSpan,
    /// The text from the span's start up to its `body` field, or its first line when the grammar
    /// names no body, with whitespace runs collapsed to one space. Bounded by
    /// [`crate::ExtractLimits::max_signature_bytes`]; a cut signature ends in `…`.
    pub signature: Option<String>,
    pub lines: LineSpan,
    pub metrics: Metrics,
    /// Whether the definition sits inside test scaffolding.
    ///
    /// Determined syntactically from the enclosing constructs, never from the file path. A helper
    /// in `#[cfg(test)] mod tests` inside a production file is test scaffolding; a production
    /// function in a file that happens to live under `tests/` is not.
    pub test_scope: bool,
    /// The doc comment or docstring written for the definition, as Markdown without its comment
    /// markers or shared indentation.
    pub documentation: Option<String>,
    /// The type this definition is a member of, as its last path segment without generics.
    ///
    /// Rust records the self type of the enclosing `impl` or the enclosing trait's name. Other
    /// languages record none, so a missing owner means "free function" only for Rust.
    pub owner: Option<String>,
}

/// How a call reference spelled its target.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CallForm {
    /// `name()`: nothing but the name.
    Bare,
    /// `value.name()`: a call through a receiver whose type the syntax does not state.
    Member,
    /// `Scope::name()`: a call through a path that names its scope.
    Qualified,
    /// `name!()`: a macro invocation, which only a macro definition answers.
    Macro,
}

impl CallForm {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Bare => "bare",
            Self::Member => "member",
            Self::Qualified => "qualified",
            Self::Macro => "macro",
        }
    }
}

/// One unresolved use site.
///
/// Resolution turns these into edges. Until then a reference knows only the name it spelled, not
/// what that name means.
#[derive(Clone, Debug)]
pub struct Reference {
    pub file: FileId,
    pub name: String,
    pub kind: ReferenceKind,
    /// The scope a qualified reference names, when the syntax supplies one.
    ///
    /// A call records the path's last segment without generics: `Widget::new()` and
    /// `crate::ui::Widget::<T>::new()` both record `Widget`. A path rooted in `std`, `core` or
    /// `alloc` records that root instead, since nothing under it is in the tree. An import records
    /// the path's first segment, the crate it reaches into.
    pub qualifier: Option<String>,
    pub call_form: CallForm,
    /// The receiver of a member call, when it is a single identifier such as `self`.
    pub receiver: Option<String>,
    /// Where the whole capture starts: `obj` in `obj.foo()`. Attribution and call sites key on it.
    pub byte: usize,
    /// The 1-based line of `byte`.
    pub line: usize,
    /// The name token alone: `foo` in `obj.foo()`.
    pub name_span: ByteSpan,
    /// The definition this reference sits inside, if any.
    ///
    /// A reference at file scope has none. Attribution is by innermost enclosing span, which is why
    /// a definition capture landing on a wrapper node corrupts every reference in the block.
    pub enclosing: Option<NodeId>,
}

/// Why a file the crawl saw is not represented in the graph.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SkipReason {
    /// No grammar covers the extension.
    UnknownLanguage,
    /// Larger than the configured per-file ceiling, or than the parser's node or output bounds.
    Oversize,
    /// Contains a NUL byte in its leading sample.
    Binary,
    /// Not valid UTF-8.
    Encoding,
    /// The parser did not finish inside its deadline.
    ParserTimeout,
    /// The confined parser trapped, returned output that failed validation, or could not run.
    ParserFailed,
    /// Admitted and parsed, but the tree came back with errors covering the whole file.
    Unparseable,
}

impl SkipReason {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::UnknownLanguage => "unknown-language",
            Self::Oversize => "oversize",
            Self::Binary => "binary",
            Self::Encoding => "encoding",
            Self::ParserTimeout => "parser-timeout",
            Self::ParserFailed => "parser-failed",
            Self::Unparseable => "unparseable",
        }
    }
}

/// A file the crawl declined to index, with the reason.
///
/// Kept rather than discarded: a map that quietly omits half a repository looks identical to one
/// that covered it, and the caller cannot tell which they received.
#[derive(Clone, Debug)]
pub struct SkippedFile {
    pub path: String,
    pub reason: SkipReason,
    /// The extension, when the skip was about the extension. Aggregated into the `unindexed`
    /// disclosure so a caller sees `ml:793` rather than 793 individual paths.
    pub extension: Option<String>,
}

/// Everything extraction produced for one tree.
#[derive(Clone, Debug, Default)]
pub struct Facts {
    pub files: Vec<SourceFile>,
    pub definitions: Vec<Definition>,
    pub references: Vec<Reference>,
    pub skipped: Vec<SkippedFile>,
    /// Files whose parse produced an error node somewhere.
    ///
    /// These are still indexed. A syntax error in one function does not invalidate the rest of the
    /// file, but the count is disclosed so a caller can weigh it.
    pub files_with_parse_errors: usize,
}

impl Facts {
    /// Looks up a definition by node id.
    ///
    /// Ids are dense indices assigned in sorted order, so this is a bounds-checked index rather
    /// than a search.
    #[must_use]
    pub fn definition(&self, node: NodeId) -> Option<&Definition> {
        self.definitions.get(node as usize)
    }

    #[must_use]
    pub fn file(&self, id: FileId) -> Option<&SourceFile> {
        self.files.get(id as usize)
    }

    /// The definition's path, for rendering.
    #[must_use]
    pub fn path_of(&self, node: NodeId) -> Option<&str> {
        let definition = self.definition(node)?;
        Some(self.file(definition.file)?.path.as_str())
    }

    /// The file's definitions, ordered by span start. Their node ids are contiguous.
    #[must_use]
    pub fn definitions_in(&self, file: FileId) -> &[Definition] {
        let start = self
            .definitions
            .partition_point(|definition| definition.file < file);
        let end = self
            .definitions
            .partition_point(|definition| definition.file <= file);
        &self.definitions[start..end]
    }

    /// The indices into [`Facts::references`] of the file's references, which are in extraction
    /// order rather than byte order.
    #[must_use]
    pub fn reference_range(&self, file: FileId) -> Range<usize> {
        self.references
            .partition_point(|reference| reference.file < file)
            ..self
                .references
                .partition_point(|reference| reference.file <= file)
    }

    /// The index into [`Facts::references`] of the reference whose name holds `offset`, counting
    /// the offset just past a name as inside it. The narrowest wins when spans nest.
    #[must_use]
    pub fn reference_at(&self, file: FileId, offset: usize) -> Option<usize> {
        self.reference_range(file)
            .filter(|&index| {
                let span = self.references[index].name_span;
                span.start <= offset && offset <= span.end
            })
            .min_by_key(|&index| (self.references[index].name_span.len(), index))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_is_the_path_prefix() {
        let file = |path: &str| SourceFile {
            id: 0,
            path: path.to_owned(),
            language: Language::Rust,
            bytes: 0,
            lines: 0,
            mentions: Vec::new(),
            links: Vec::new(),
        };
        assert_eq!(file("src/index/mod.rs").directory(), "src/index");
        assert_eq!(file("main.rs").directory(), "");
    }

    #[test]
    fn span_containment_is_inclusive_of_equal_bounds() {
        let outer = ByteSpan { start: 0, end: 10 };
        assert!(outer.contains(ByteSpan { start: 0, end: 10 }));
        assert!(outer.contains(ByteSpan { start: 2, end: 8 }));
        assert!(!outer.contains(ByteSpan { start: 2, end: 11 }));
    }
}
