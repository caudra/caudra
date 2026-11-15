//! One view's fact table, resolver and file texts, frozen at a generation.

use std::{
    hash::{DefaultHasher, Hash, Hasher},
    path::Path,
    sync::{Arc, OnceLock},
};

use serde::{Deserialize, Serialize};
use workcell_source_code_graph::{
    Definition, Facts, FactsInput, FileFacts, FileId, IngestLimits, IngestTruncation, Ranking,
    Reference, Resolver, Teleport, ingest_facts, pagerank, resolve,
};
use workcell_source_languages::Language;

use crate::{model::OverlayOwner, position::LineIndex};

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
/// Built from one view: the files on disk, or the files on disk under one owner's overlays.
/// Immutable once built and `Send + Sync`, so a hub can hand `Arc<Snapshot>` to any thread while its
/// index moves on. The ranking is computed on first use: most queries never need it.
pub struct Snapshot {
    generation: u64,
    owner: Option<OverlayOwner>,
    facts: Facts,
    truncation: IngestTruncation,
    coverage: Coverage,
    resolver: Resolver,
    /// By [`FileId`], which is path order.
    views: Vec<FileView>,
    definitions_by_name: NameIndex,
    references_by_name: NameIndex,
    ranking: OnceLock<Ranking>,
}

impl Snapshot {
    /// Builds a snapshot from views already sorted by path with no duplicates.
    #[must_use]
    pub fn build(
        generation: u64,
        owner: Option<OverlayOwner>,
        mut views: Vec<FileView>,
        limits: IngestLimits,
        coverage: Coverage,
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
        let resolver = Resolver::new(&facts);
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
            owner,
            truncation: ingested.truncation,
            coverage,
            resolver,
            views,
            definitions_by_name,
            references_by_name,
            facts,
            ranking: OnceLock::new(),
        }
    }

    /// The index generation this snapshot reflects.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// The owner whose overlays this snapshot includes, or `None` for disk alone.
    #[must_use]
    pub const fn owner(&self) -> Option<&OverlayOwner> {
        self.owner.as_ref()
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

    /// The tree-wide rank, computed on first use.
    pub fn ranking(&self) -> &Ranking {
        self.ranking
            .get_or_init(|| pagerank(&resolve(&self.facts), &Teleport::Uniform))
    }

    /// The rank if some earlier query already paid for it.
    #[must_use]
    pub fn ranking_if_ready(&self) -> Option<&Ranking> {
        self.ranking.get()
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
