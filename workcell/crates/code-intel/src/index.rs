//! One root's files, overlays and snapshots, owned by a single thread.

use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

use thiserror::Error;
use tree_sitter::{InputEdit, Parser, Point, Tree};
use workcell_source_code_graph::{
    IngestLimits, SkipReason, SourceInput, extract,
    extract::{ExtractItem, extract_batch, worker_threads},
};
use workcell_source_languages::Language;

use crate::{
    model::OverlayOwner,
    snapshot::{Coverage, FileView, Snapshot, language_of},
    view::View,
};

const LINE_FEED: u8 = b'\n';

#[derive(Debug, Error, Eq, PartialEq)]
pub enum IndexError {
    #[error("no grammar covers `{path}`")]
    UnsupportedLanguage { path: String },
    #[error("`{path}` is {bytes} bytes, over the {maximum}-byte limit")]
    Oversize {
        path: String,
        bytes: usize,
        maximum: usize,
    },
    #[error("the parser produced no tree for `{path}`")]
    Unparseable { path: String },
    #[error("`{path}` is not open")]
    NotOpen { path: String },
    #[error("revision {received} of `{path}` is not newer than {current}")]
    StaleRevision {
        path: String,
        current: u64,
        received: u64,
    },
}

/// What [`Index::upsert_files`] did with one file.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Upsert {
    Indexed,
    /// The same text was already indexed.
    Unchanged,
    Skipped(SkipReason),
    /// The index already holds `max_files` files.
    FileLimit,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Skip {
    Reason(SkipReason),
    FileLimit,
}

/// An open editor buffer: its text, facts, and the tree its next change reparses from.
struct Document {
    view: FileView,
    tree: Tree,
}

/// The files on disk at one generation, detached from the [`Index`] that produced them.
pub struct SnapshotJob {
    generation: u64,
    views: Vec<FileView>,
    limits: IngestLimits,
    coverage: Coverage,
}

impl SnapshotJob {
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    #[must_use]
    pub fn build(self) -> Snapshot {
        Snapshot::build(self.generation, self.views, self.limits, self.coverage)
    }
}

/// The files on disk under one root, every owner's overlays, and the disk snapshot built from them.
///
/// Plain data with no locks: one thread owns it and publishes `Arc<Snapshot>` to the rest. Every
/// change bumps [`Index::generation`]. Only a change on disk makes the snapshot stale: an overlay
/// joins it in a [`View`] at query time, so editing never rebuilds the tree.
pub struct Index {
    limits: IngestLimits,
    files: BTreeMap<String, FileView>,
    skipped: HashMap<String, Skip>,
    overlays: HashMap<OverlayOwner, BTreeMap<String, Document>>,
    generation: u64,
    disk_changed: u64,
    snapshot: Option<Arc<Snapshot>>,
}

impl Index {
    #[must_use]
    pub fn new(limits: IngestLimits) -> Self {
        Self {
            limits,
            files: BTreeMap::new(),
            skipped: HashMap::new(),
            overlays: HashMap::new(),
            generation: 0,
            disk_changed: 0,
            snapshot: None,
        }
    }

    /// Bumped by every change to a file or an overlay.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    #[must_use]
    pub fn coverage(&self) -> Coverage {
        let truncated = self
            .skipped
            .values()
            .filter(|skip| **skip == Skip::FileLimit)
            .count();
        Coverage {
            indexed: self.files.len(),
            skipped: self.skipped.len() - truncated,
            truncated,
        }
    }

    pub fn upsert_file(&mut self, path: &str, text: &str) -> Upsert {
        self.upsert_files(vec![SourceInput {
            path: path.to_owned(),
            source: text.to_owned(),
        }])[0]
    }

    /// Indexes files read from disk, extracting in parallel. Position `i` of the result belongs to
    /// position `i` of `inputs`.
    pub fn upsert_files(&mut self, inputs: Vec<SourceInput>) -> Vec<Upsert> {
        let mut outcomes = Vec::with_capacity(inputs.len());
        let mut pending: Vec<(usize, SourceInput, Language)> = Vec::new();
        let mut admitted_new = 0;
        let mut changed = false;
        for (position, input) in inputs.into_iter().enumerate() {
            let existing = self.files.get(&input.path);
            let outcome = match language_of(&input.path) {
                None => Upsert::Skipped(SkipReason::UnknownLanguage),
                Some(_) if input.source.len() > self.limits.extract.max_source_bytes => {
                    Upsert::Skipped(SkipReason::Oversize)
                }
                Some(_) if existing.is_some_and(|view| *view.text == *input.source) => {
                    Upsert::Unchanged
                }
                Some(_)
                    if existing.is_none()
                        && self.files.len() + admitted_new >= self.limits.max_files =>
                {
                    Upsert::FileLimit
                }
                Some(language) => {
                    admitted_new += usize::from(existing.is_none());
                    pending.push((position, input, language));
                    outcomes.push(Upsert::Indexed);
                    continue;
                }
            };
            match outcome {
                Upsert::Skipped(reason) => {
                    changed |= self.record_skip(&input.path, Skip::Reason(reason))
                }
                Upsert::FileLimit => changed |= self.record_skip(&input.path, Skip::FileLimit),
                Upsert::Indexed | Upsert::Unchanged => {}
            }
            outcomes.push(outcome);
        }

        let items: Vec<ExtractItem<'_>> = pending
            .iter()
            .map(|(_, input, language)| ExtractItem {
                path: &input.path,
                source: &input.source,
                language: *language,
            })
            .collect();
        let threads = worker_threads(self.limits.max_extract_threads, items.len());
        let extracted = extract_batch(&items, self.limits.extract, threads);
        drop(items);
        for ((position, input, language), facts) in pending.into_iter().zip(extracted) {
            changed = true;
            let facts = match facts {
                Ok(facts) => facts,
                Err(reason) => {
                    self.record_skip(&input.path, Skip::Reason(reason));
                    outcomes[position] = Upsert::Skipped(reason);
                    continue;
                }
            };
            self.skipped.remove(&input.path);
            let view = FileView::new(&input.path, language, Arc::from(input.source), facts, None);
            self.files.insert(input.path, view);
        }
        if changed {
            self.disk_changed = self.bump();
        }
        outcomes
    }

    /// Records a file the caller could not offer, such as a binary or non-UTF-8 one, dropping any
    /// earlier text.
    pub fn skip_file(&mut self, path: &str, reason: SkipReason) {
        if self.record_skip(path, Skip::Reason(reason)) {
            self.disk_changed = self.bump();
        }
    }

    /// Forgets a file deleted from disk. Overlays on it stay open.
    pub fn remove_file(&mut self, path: &str) -> bool {
        self.skipped.remove(path);
        let removed = self.files.remove(path).is_some();
        if removed {
            self.disk_changed = self.bump();
        }
        removed
    }

    /// Opens or replaces `owner`'s overlay on `path`.
    pub fn open(
        &mut self,
        owner: &OverlayOwner,
        path: &str,
        text: &str,
        revision: u64,
    ) -> Result<(), IndexError> {
        let language = self.admit(path, text)?;
        let facts = extract(text, language, self.limits.extract).map_err(|_| unparseable(path))?;
        let tree = parse(path, text, language, None)?;
        let view = FileView::new(path, language, Arc::from(text), facts, Some(revision));
        self.overlays
            .entry(owner.clone())
            .or_default()
            .insert(path.to_owned(), Document { view, tree });
        self.bump();
        Ok(())
    }

    /// Replaces the whole text of an open overlay, reparsing from its previous tree.
    pub fn change(
        &mut self,
        owner: &OverlayOwner,
        path: &str,
        text: &str,
        revision: u64,
    ) -> Result<(), IndexError> {
        let language = self.admit(path, text)?;
        let not_open = || IndexError::NotOpen {
            path: path.to_owned(),
        };
        let document = self
            .overlays
            .get_mut(owner)
            .and_then(|documents| documents.get_mut(path))
            .ok_or_else(not_open)?;
        let current = document.view.revision.unwrap_or_default();
        if revision <= current {
            return Err(IndexError::StaleRevision {
                path: path.to_owned(),
                current,
                received: revision,
            });
        }
        let facts = extract(text, language, self.limits.extract).map_err(|_| unparseable(path))?;
        document.tree.edit(&input_edit(&document.view.text, text));
        let tree = parse(path, text, language, Some(&document.tree))?;
        *document = Document {
            view: FileView::new(path, language, Arc::from(text), facts, Some(revision)),
            tree,
        };
        self.bump();
        Ok(())
    }

    pub fn close(&mut self, owner: &OverlayOwner, path: &str) -> bool {
        let Some(documents) = self.overlays.get_mut(owner) else {
            return false;
        };
        let closed = documents.remove(path).is_some();
        if documents.is_empty() {
            self.overlays.remove(owner);
        }
        if closed {
            self.bump();
        }
        closed
    }

    /// Drops every overlay `owner` holds, as when its connection ends.
    pub fn close_owner(&mut self, owner: &OverlayOwner) -> bool {
        let closed = self.overlays.remove(owner).is_some();
        if closed {
            self.bump();
        }
        closed
    }

    /// `path` as `owner` sees it: its overlay if it has one, else the bytes on disk.
    #[must_use]
    pub fn file(&self, path: &str, owner: Option<&OverlayOwner>) -> Option<FileView> {
        owner
            .and_then(|owner| self.overlays.get(owner)?.get(path))
            .map(|document| &document.view)
            .or_else(|| self.files.get(path))
            .cloned()
    }

    /// Every path indexed or recorded as skipped.
    pub fn known_paths(&self) -> impl Iterator<Item = &str> {
        self.files
            .keys()
            .chain(self.skipped.keys())
            .map(String::as_str)
    }

    /// `owner`'s open overlays.
    #[must_use]
    pub fn overlays(&self, owner: Option<&OverlayOwner>) -> Vec<FileView> {
        owner
            .and_then(|owner| self.overlays.get(owner))
            .map(|documents| {
                documents
                    .values()
                    .map(|document| document.view.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The snapshot of the files on disk, rebuilt first if any changed.
    pub fn snapshot(&mut self) -> Arc<Snapshot> {
        if let Some(snapshot) = &self.snapshot
            && self.is_current(snapshot)
        {
            return Arc::clone(snapshot);
        }
        let snapshot = Arc::new(self.snapshot_job().build());
        self.snapshot = Some(Arc::clone(&snapshot));
        snapshot
    }

    /// What `owner` sees now, rebuilding the disk snapshot first if any file changed.
    pub fn view(&mut self, owner: Option<&OverlayOwner>) -> View {
        View::new(self.snapshot(), self.overlays(owner), self.generation)
    }

    /// What the disk snapshot is built from, so another thread can build it while this index
    /// takes changes. Hand the result back with [`Index::adopt`].
    #[must_use]
    pub fn snapshot_job(&self) -> SnapshotJob {
        SnapshotJob {
            generation: self.generation,
            views: self.files.values().cloned().collect(),
            limits: self.limits,
            coverage: self.coverage(),
        }
    }

    /// Keeps a snapshot built from a [`SnapshotJob`] as the last, unless a newer one is kept.
    pub fn adopt(&mut self, snapshot: Arc<Snapshot>) {
        let newer = self
            .snapshot
            .as_ref()
            .is_none_or(|kept| kept.generation() < snapshot.generation());
        if newer {
            self.snapshot = Some(snapshot);
        }
    }

    /// The last disk snapshot built, without rebuilding. Check it with [`Index::is_current`].
    #[must_use]
    pub fn last_snapshot(&self) -> Option<Arc<Snapshot>> {
        self.snapshot.clone()
    }

    /// Whether `snapshot` holds every change made on disk so far.
    #[must_use]
    pub const fn is_current(&self, snapshot: &Snapshot) -> bool {
        snapshot.generation() >= self.disk_changed
    }

    fn admit(&self, path: &str, text: &str) -> Result<Language, IndexError> {
        let language = language_of(path).ok_or_else(|| IndexError::UnsupportedLanguage {
            path: path.to_owned(),
        })?;
        let maximum = self.limits.extract.max_source_bytes;
        if text.len() > maximum {
            return Err(IndexError::Oversize {
                path: path.to_owned(),
                bytes: text.len(),
                maximum,
            });
        }
        Ok(language)
    }

    /// Returns whether the skip removed an indexed file.
    fn record_skip(&mut self, path: &str, skip: Skip) -> bool {
        self.skipped.insert(path.to_owned(), skip);
        self.files.remove(path).is_some()
    }

    fn bump(&mut self) -> u64 {
        self.generation += 1;
        self.generation
    }
}

fn parse(
    path: &str,
    text: &str,
    language: Language,
    previous: Option<&Tree>,
) -> Result<Tree, IndexError> {
    let mut parser = Parser::new();
    parser
        .set_language(&language.grammar())
        .map_err(|_| unparseable(path))?;
    parser
        .parse(text, previous)
        .ok_or_else(|| unparseable(path))
}

fn unparseable(path: &str) -> IndexError {
    IndexError::Unparseable {
        path: path.to_owned(),
    }
}

/// The single edit that turns `old` into `new`: everything between their common prefix and suffix.
fn input_edit(old: &str, new: &str) -> InputEdit {
    let (old_bytes, new_bytes) = (old.as_bytes(), new.as_bytes());
    let prefix = old_bytes
        .iter()
        .zip(new_bytes)
        .take_while(|(left, right)| left == right)
        .count();
    let suffix = old_bytes[prefix..]
        .iter()
        .rev()
        .zip(new_bytes[prefix..].iter().rev())
        .take_while(|(left, right)| left == right)
        .count();
    let old_end = old.len() - suffix;
    let new_end = new.len() - suffix;
    InputEdit {
        start_byte: prefix,
        old_end_byte: old_end,
        new_end_byte: new_end,
        start_position: point_at(old_bytes, prefix),
        old_end_position: point_at(old_bytes, old_end),
        new_end_position: point_at(new_bytes, new_end),
    }
}

fn point_at(bytes: &[u8], offset: usize) -> Point {
    let before = &bytes[..offset];
    let row = before.iter().filter(|byte| **byte == LINE_FEED).count();
    let line_start = before
        .iter()
        .rposition(|byte| *byte == LINE_FEED)
        .map_or(0, |newline| newline + 1);
    Point::new(row, offset - line_start)
}

#[cfg(test)]
mod tests {
    use test_case::test_case;
    use workcell_source_code_graph::{FileFacts, extract};

    use super::*;

    const OWNER_A: &str = "a";
    const OWNER_B: &str = "b";
    const PATH: &str = "src/lib.rs";

    fn owner(name: &str) -> OverlayOwner {
        OverlayOwner(name.to_owned())
    }

    fn definition_names(view: &FileView) -> Vec<&str> {
        view.facts
            .definitions
            .iter()
            .map(|definition| definition.name.as_str())
            .collect()
    }

    fn snapshot_names(snapshot: &Snapshot) -> Vec<&str> {
        snapshot
            .facts()
            .definitions
            .iter()
            .map(|definition| definition.name.as_str())
            .collect()
    }

    #[test]
    fn owner_sees_its_overlay_and_others_see_disk() {
        let mut index = Index::new(IngestLimits::default());
        index.upsert_file(PATH, "fn on_disk() {}\n");
        index
            .open(&owner(OWNER_A), PATH, "fn in_draft() {}\n", 1)
            .unwrap();

        let mine = index.file(PATH, Some(&owner(OWNER_A))).unwrap();
        let theirs = index.file(PATH, Some(&owner(OWNER_B))).unwrap();
        assert_eq!(definition_names(&mine), ["in_draft"]);
        assert_eq!(definition_names(&theirs), ["on_disk"]);
        assert_eq!(mine.revision, Some(1));

        assert_eq!(
            definition_names(index.view(Some(&owner(OWNER_A))).file(PATH).unwrap()),
            ["in_draft"]
        );
        assert_eq!(
            definition_names(index.view(Some(&owner(OWNER_B))).file(PATH).unwrap()),
            ["on_disk"]
        );
    }

    #[test]
    fn snapshot_is_stale_until_rebuilt() {
        let mut index = Index::new(IngestLimits::default());
        index.upsert_file(PATH, "fn first() {}\n");
        let before = index.snapshot();
        assert!(index.is_current(&before));
        assert!(Arc::ptr_eq(&before, &index.snapshot()));

        let generation = index.generation();
        index.upsert_file(PATH, "fn second() {}\n");
        assert!(index.generation() > generation);
        assert!(!index.is_current(&before));
        let last = index.last_snapshot().unwrap();
        assert!(Arc::ptr_eq(&last, &before));

        let after = index.snapshot();
        assert!(index.is_current(&after));
        assert_eq!(snapshot_names(&after), ["second"]);
        assert_eq!(after.generation(), index.generation());
    }

    #[test]
    fn unchanged_text_keeps_the_generation() {
        let mut index = Index::new(IngestLimits::default());
        index.upsert_file(PATH, "fn same() {}\n");
        let generation = index.generation();
        assert_eq!(index.upsert_file(PATH, "fn same() {}\n"), Upsert::Unchanged);
        assert_eq!(index.generation(), generation);
    }

    #[test]
    fn overlay_changes_never_rebuild_the_disk_snapshot() {
        let mut index = Index::new(IngestLimits::default());
        index.upsert_file(PATH, "fn on_disk() {}\n");
        let disk = index.snapshot();
        let author = owner(OWNER_A);
        index.open(&author, PATH, "fn draft() {}\n", 1).unwrap();
        index.change(&author, PATH, "fn redraft() {}\n", 2).unwrap();
        let view = index.view(Some(&author));

        assert!(Arc::ptr_eq(view.disk(), &disk));
        assert_eq!(definition_names(view.file(PATH).unwrap()), ["redraft"]);
        assert_eq!(view.generation(), index.generation());
        assert!(index.close_owner(&author));
        assert!(Arc::ptr_eq(&index.snapshot(), &disk));
    }

    #[test]
    fn change_requires_an_open_document_and_a_newer_revision() {
        let mut index = Index::new(IngestLimits::default());
        let author = owner(OWNER_A);
        assert_eq!(
            index.change(&author, PATH, "", 1),
            Err(IndexError::NotOpen {
                path: PATH.to_owned()
            })
        );
        index.open(&author, PATH, "fn a() {}\n", 3).unwrap();
        assert_eq!(
            index.change(&author, PATH, "fn b() {}\n", 3),
            Err(IndexError::StaleRevision {
                path: PATH.to_owned(),
                current: 3,
                received: 3
            })
        );
    }

    #[test_case("fn a() {}\nfn b() {}\n", "fn a() {}\nfn bc() { x }\n" ; "append_inside")]
    #[test_case("fn a() {}\nfn b() {}\n", "fn b() {}\n" ; "delete_prefix")]
    #[test_case("fn 漢() {}\n", "fn 漢字() {}\nstruct S;\n" ; "multibyte")]
    #[test_case("fn a() {}\n", "fn a() {\n" ; "introduce_error")]
    fn incremental_reparse_matches_a_fresh_parse(before: &str, after: &str) {
        let mut index = Index::new(IngestLimits::default());
        let author = owner(OWNER_A);
        index.open(&author, PATH, before, 1).unwrap();
        index.change(&author, PATH, after, 2).unwrap();
        let incremental = index.file(PATH, Some(&author)).unwrap();
        let fresh = extract(after, Language::Rust, IngestLimits::default().extract).unwrap();

        let shape = |facts: &FileFacts| {
            (
                facts
                    .definitions
                    .iter()
                    .map(|definition| (definition.name.clone(), definition.span))
                    .collect::<Vec<_>>(),
                facts.syntax_errors.clone(),
            )
        };
        assert_eq!(shape(&incremental.facts), shape(&fresh));
    }

    #[test]
    fn file_limit_is_reported_as_truncation() {
        let limits = IngestLimits {
            max_files: 1,
            ..IngestLimits::default()
        };
        let mut index = Index::new(limits);
        let outcomes = index.upsert_files(vec![
            SourceInput {
                path: "a.rs".to_owned(),
                source: "fn a() {}".to_owned(),
            },
            SourceInput {
                path: "b.rs".to_owned(),
                source: "fn b() {}".to_owned(),
            },
            SourceInput {
                path: "notes.unknown".to_owned(),
                source: String::new(),
            },
        ]);
        assert_eq!(
            outcomes,
            [
                Upsert::Indexed,
                Upsert::FileLimit,
                Upsert::Skipped(SkipReason::UnknownLanguage)
            ]
        );
        assert_eq!(
            index.coverage(),
            Coverage {
                indexed: 1,
                skipped: 1,
                truncated: 1
            }
        );
        assert!(!index.coverage().complete());
    }

    #[test]
    fn an_adopted_job_is_the_current_snapshot_until_a_change() {
        let mut index = Index::new(IngestLimits::default());
        index.upsert_file(PATH, "fn first() {}\n");
        let job = index.snapshot_job();
        index.upsert_file(PATH, "fn second() {}\n");
        let early = Arc::new(job.build());
        index.adopt(Arc::clone(&early));
        assert!(!index.is_current(&early));

        let current = Arc::new(index.snapshot_job().build());
        index.adopt(Arc::clone(&current));
        index.adopt(early);
        assert!(Arc::ptr_eq(&index.last_snapshot().unwrap(), &current));
        assert!(Arc::ptr_eq(&index.snapshot(), &current));
    }

    #[test]
    fn snapshots_are_send_and_sync() {
        fn shareable<T: Send + Sync>() {}
        fn movable<T: Send>() {}
        shareable::<Arc<Snapshot>>();
        shareable::<View>();
        movable::<Index>();
    }
}
