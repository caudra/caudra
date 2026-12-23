//! A fact table, resolver and file texts, frozen at a generation.

use std::{
    hash::{DefaultHasher, Hash, Hasher},
    path::Path,
    sync::Arc,
};

use serde::{Deserialize, Serialize};
use workcell_source_code_graph::{
    Definition, ExtractLimits, Facts, FactsInput, FileFacts, FileId, IngestLimits,
    IngestTruncation, Reference, Resolver, extract, ingest_facts,
};
use workcell_source_languages::Language;

use crate::position::LineIndex;

/// One file's text and facts as some view sees it: the bytes on disk, or an owner's overlay.
///
/// Every field is shared, so a clone costs a few reference counts.
#[derive(Clone, Debug)]
pub struct FileView {
    /// Root-relative, forward-slash separated.
    pub path: Arc<str>,
    pub language: Language,
    pub text: Arc<str>,
    pub line_index: Arc<LineIndex>,
    pub facts: Arc<FileFacts>,
    /// The text's `str::lines` count, as ingest records it.
    pub lines: usize,
    /// The overlay revision, or `None` for the bytes on disk.
    pub revision: Option<u64>,
}

impl FileView {
    #[must_use]
    pub fn new(
        path: &str,
        language: Language,
        text: Arc<str>,
        facts: FileFacts,
        revision: Option<u64>,
    ) -> Self {
        Self {
            path: Arc::from(path),
            language,
            line_index: Arc::new(LineIndex::new(&text)),
            lines: text.lines().count(),
            text,
            facts: Arc::new(facts),
            revision,
        }
    }

    /// `text` parsed on its own as the bytes on disk at `path`, under the default extraction
    /// limits, or `None` when no grammar covers `path`, the text is over the limit, or the parser
    /// gives up.
    #[must_use]
    pub fn parse(path: &str, text: String) -> Option<Self> {
        let limits = ExtractLimits::default();
        let language = language_of(path)?;
        if text.len() > limits.max_source_bytes {
            return None;
        }
        let facts = extract(&text, language, limits).ok()?;
        Some(Self::new(path, language, Arc::from(text), facts, None))
    }
}

/// How much of the tree an index holds.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Coverage {
    pub indexed: usize,
    /// Offered but not indexed: unknown language, oversize, binary, unparseable.
    pub skipped: usize,
    /// Refused because the index was full.
    pub truncated: usize,
}

impl Coverage {
    #[must_use]
    pub const fn complete(self) -> bool {
        self.truncated == 0
    }
}

/// The cross-file state queries read.
///
/// Built from the files on disk, or from a few of them under one owner's overlays (see
/// [`crate::View`]). Immutable once built and `Send + Sync`, so a hub can hand `Arc<Snapshot>` to
/// any thread while its index moves on.
pub struct Snapshot {
    generation: u64,
    facts: Facts,
    truncation: IngestTruncation,
    coverage: Coverage,
    limits: IngestLimits,
    resolver: Resolver,
    /// By [`FileId`], which is path order.
    views: Vec<FileView>,
    definitions_by_name: NameIndex,
    references_by_name: NameIndex,
}

impl Snapshot {
    /// Builds a snapshot from views already sorted by path with no duplicates.
    #[must_use]
    pub fn build(
        generation: u64,
        views: Vec<FileView>,
        limits: IngestLimits,
        coverage: Coverage,
    ) -> Self {
        Self::assemble(generation, views, limits, coverage, None)
    }

    /// A snapshot of `views`, drawn from `tree` and from overlays on it, whose resolver reads the
    /// whole tree's scope. Its counts and generation are the tree's. `views` may come in any order
    /// but must not repeat a path.
    #[must_use]
    pub fn within(tree: &Self, mut views: Vec<FileView>) -> Self {
        views.sort_by(|left, right| left.path.cmp(&right.path));
        let limits = IngestLimits {
            max_files: views.len(),
            ..tree.limits
        };
        Self::assemble(
            tree.generation,
            views,
            limits,
            tree.coverage,
            Some(&tree.resolver),
        )
    }

    fn assemble(
        generation: u64,
        mut views: Vec<FileView>,
        limits: IngestLimits,
        coverage: Coverage,
        tree: Option<&Resolver>,
    ) -> Self {
        let inputs = views
            .iter()
            .map(|view| FactsInput {
                path: view.path.to_string(),
                language: view.language,
                bytes: view.text.len(),
                lines: view.lines,
                facts: Arc::clone(&view.facts),
            })
            .collect();
        let ingested = ingest_facts(inputs, limits);
        let facts = ingested.facts;
        views.truncate(facts.files.len());
        let resolver = match tree {
            Some(tree) => Resolver::within(&facts, tree),
            None => Resolver::new(&facts),
        };
        let definitions_by_name = NameIndex::new(
            facts
                .definitions
                .iter()
                .map(|definition| definition.name.as_str()),
        );
        let references_by_name = NameIndex::new(
            facts
                .references
                .iter()
                .map(|reference| reference.name.as_str()),
        );
        Self {
            generation,
            truncation: ingested.truncation,
            coverage,
            limits,
            resolver,
            views,
            definitions_by_name,
            references_by_name,
            facts,
        }
    }

    /// The index generation this snapshot reflects.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    #[must_use]
    pub const fn facts(&self) -> &Facts {
        &self.facts
    }

    #[must_use]
    pub const fn resolver(&self) -> &Resolver {
        &self.resolver
    }

    #[must_use]
    pub const fn coverage(&self) -> Coverage {
        self.coverage
    }

    /// What ingest's tree-wide ceilings dropped.
    #[must_use]
    pub const fn truncation(&self) -> IngestTruncation {
        self.truncation
    }

    #[must_use]
    pub fn file(&self, path: &str) -> Option<(FileId, &FileView)> {
        let index = self
            .views
            .binary_search_by(|view| view.path.as_ref().cmp(path))
            .ok()?;
        Some((FileId::try_from(index).ok()?, &self.views[index]))
    }

    #[must_use]
    pub fn view(&self, file: FileId) -> Option<&FileView> {
        self.views.get(file as usize)
    }

    #[must_use]
    pub fn path(&self, file: FileId) -> &str {
        self.view(file).map_or("", |view| view.path.as_ref())
    }

    pub fn definitions_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Definition> {
        self.definitions_by_name
            .candidates(name)
            .map(|index| &self.facts.definitions[index])
            .filter(move |definition| definition.name == name)
    }

    /// `(index into Facts::references, reference)` for every reference spelling `name`.
    pub fn references_named<'a>(
        &'a self,
        name: &'a str,
    ) -> impl Iterator<Item = (usize, &'a Reference)> {
        self.references_by_name
            .candidates(name)
            .map(|index| (index, &self.facts.references[index]))
            .filter(move |(_, reference)| reference.name == name)
    }

    /// The references spelling the name of `definition`, or a name some file imports or re-exports
    /// it under.
    pub fn references_spelling(&self, definition: &Definition) -> Vec<&Reference> {
        let mut found = Vec::new();
        for spelling in self.resolver.spellings(&definition.name) {
            found.extend(
                self.references_named(&spelling)
                    .map(|(index, _)| &self.facts.references[index]),
            );
        }
        found
    }

    /// Whether two files' symbols can refer to each other.
    #[must_use]
    pub fn compatible(&self, left: FileId, right: FileId) -> bool {
        let language = |file| self.view(file).map(|view| view.language);
        match (language(left), language(right)) {
            (Some(left), Some(right)) => left.compatible_with(right),
            _ => false,
        }
    }
}

/// Indices into a table, sorted by a hash of their name.
///
/// Sorting integers rather than strings keeps a snapshot build fast. A lookup yields every index
/// whose name hashes alike, so the caller still compares names.
struct NameIndex(Vec<(u64, usize)>);

impl NameIndex {
    fn new<'a>(names: impl Iterator<Item = &'a str>) -> Self {
        let mut entries: Vec<(u64, usize)> = names
            .enumerate()
            .map(|(index, name)| (name_hash(name), index))
            .collect();
        entries.sort_unstable();
        Self(entries)
    }

    fn candidates(&self, name: &str) -> impl Iterator<Item = usize> + '_ {
        let hash = name_hash(name);
        let start = self.0.partition_point(|(entry, _)| *entry < hash);
        self.0[start..]
            .iter()
            .take_while(move |(entry, _)| *entry == hash)
            .map(|(_, index)| *index)
    }
}

fn name_hash(name: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    name.hash(&mut hasher);
    hasher.finish()
}

/// The language a path's extension or name implies.
#[must_use]
pub fn language_of(path: &str) -> Option<Language> {
    Language::from_path(Path::new(path))
}
