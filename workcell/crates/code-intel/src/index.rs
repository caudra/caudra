//! One root's files, overlays and snapshots, owned by a single thread.

use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

use thiserror::Error;
use tree_sitter::{InputEdit, Parser, Point, Tree};
use workcell_source_code_graph::{
    IngestLimits, SkipReason, SourceInput,
    extract::{ExtractItem, extract_batch, worker_threads},
    extract_from_tree,
};
use workcell_source_languages::Language;

use crate::{
    model::OverlayOwner,
    snapshot::{Coverage, FileView, Snapshot, language_of},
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

/// One view's files at one generation, detached from the [`Index`] that produced it.
pub struct SnapshotJob {
    generation: u64,
    owner: Option<OverlayOwner>,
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
    pub const fn owner(&self) -> Option<&OverlayOwner> {
        self.owner.as_ref()
    }

    #[must_use]
    pub fn build(self) -> Snapshot {
        Snapshot::build(
            self.generation,
            self.owner,
            self.views,
            self.limits,
            self.coverage,
        )
    }
}

/// The files on disk under one root, every owner's overlays, and the snapshots built from them.
///
/// Plain data with no locks: one thread owns it and publishes `Arc<Snapshot>` to the rest. Every
/// change bumps [`Index::generation`]; a snapshot is rebuilt only when a query asks for a view that
/// changed since its last build.
pub struct Index {
    limits: IngestLimits,
    files: BTreeMap<String, FileView>,
    skipped: HashMap<String, Skip>,
    overlays: HashMap<OverlayOwner, BTreeMap<String, Document>>,
    generation: u64,
    disk_changed: u64,
    owner_changed: HashMap<OverlayOwner, u64>,
    snapshots: HashMap<Option<OverlayOwner>, Arc<Snapshot>>,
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
            owner_changed: HashMap::new(),
            snapshots: HashMap::new(),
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
            let Some(facts) = facts else {
                self.record_skip(&input.path, Skip::Reason(SkipReason::ParserTimeout));
                outcomes[position] = Upsert::Skipped(SkipReason::ParserTimeout);
                continue;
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
        let tree = parse(path, text, language, None)?;
        let facts = extract_from_tree(&tree, text, language, self.limits.extract);
        let view = FileView::new(path, language, Arc::from(text), facts, Some(revision));
        self.overlays
            .entry(owner.clone())
            .or_default()
            .insert(path.to_owned(), Document { view, tree });
        self.owner_bumped(owner);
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
        document.tree.edit(&input_edit(&document.view.text, text));
        let tree = parse(path, text, language, Some(&document.tree))?;
        let facts = extract_from_tree(&tree, text, language, self.limits.extract);
        *document = Document {
            view: FileView::new(path, language, Arc::from(text), facts, Some(revision)),
            tree,
        };
        self.owner_bumped(owner);
        Ok(())
    }

    pub fn close(&mut self, owner: &OverlayOwner, path: &str) -> bool {
        let Some(documents) = self.overlays.get_mut(owner) else {
            return false;
        };
        let closed = documents.remove(path).is_some();
        if documents.is_empty() {
            self.forget_owner(owner);
        } else if closed {
            self.owner_bumped(owner);
        }
        closed
    }

    /// Drops every overlay `owner` holds, as when its connection ends.
    pub fn close_owner(&mut self, owner: &OverlayOwner) -> bool {
        let closed = self.overlays.contains_key(owner);
        self.forget_owner(owner);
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

    /// The snapshot `owner` sees, rebuilt first if anything in its view changed.
    pub fn snapshot(&mut self, owner: Option<&OverlayOwner>) -> Arc<Snapshot> {
        let key = self.view_owner(owner);
        if let Some(snapshot) = self.snapshots.get(&key)
            && snapshot.generation() >= self.changed_at(key.as_ref())
        {
            return Arc::clone(snapshot);
        }
        let snapshot = Arc::new(self.snapshot_job(key.as_ref()).build());
        self.snapshots.insert(key, Arc::clone(&snapshot));
        snapshot
    }

    /// What the snapshot of `owner`'s view is built from, so another thread can build it while this
    /// index takes changes. Hand the result back with [`Index::adopt`].
    #[must_use]
    pub fn snapshot_job(&self, owner: Option<&OverlayOwner>) -> SnapshotJob {
        let owner = self.view_owner(owner);
        let mut views: BTreeMap<&str, &FileView> = self
            .files
            .iter()
            .map(|(path, view)| (path.as_str(), view))
            .collect();
        if let Some(documents) = owner.as_ref().and_then(|owner| self.overlays.get(owner)) {
            views.extend(
                documents
                    .iter()
                    .map(|(path, document)| (path.as_str(), &document.view)),
            );
        }
        SnapshotJob {
            generation: self.generation,
            owner,
            views: views.into_values().cloned().collect(),
            limits: self.limits,
            coverage: self.coverage(),
        }
    }

    /// Keeps a snapshot built from a [`SnapshotJob`] as its view's last, unless a newer one is kept
    /// or its owner has closed every overlay since.
    pub fn adopt(&mut self, snapshot: Arc<Snapshot>) {
        let key = snapshot.owner().cloned();
        if key
            .as_ref()
            .is_some_and(|owner| !self.overlays.contains_key(owner))
        {
            return;
        }
        let newer = self
            .snapshots
            .get(&key)
            .is_none_or(|kept| kept.generation() < snapshot.generation());
        if newer {
            self.snapshots.insert(key, snapshot);
        }
    }

    /// The last snapshot built for `owner`'s view, or for disk when that view has none, without
    /// rebuilding. Check it with [`Index::is_current`].
    #[must_use]
    pub fn last_snapshot(&self, owner: Option<&OverlayOwner>) -> Option<Arc<Snapshot>> {
        self.snapshots
            .get(&self.view_owner(owner))
            .or_else(|| self.snapshots.get(&None))
            .cloned()
    }

    /// Whether `snapshot` is what [`Index::snapshot`] would return for `owner` now.
    #[must_use]
    pub fn is_current(&self, snapshot: &Snapshot, owner: Option<&OverlayOwner>) -> bool {
        let key = self.view_owner(owner);
        snapshot.owner() == key.as_ref() && snapshot.generation() >= self.changed_at(key.as_ref())
    }

    /// Whose view `owner` reads: its own while it has an overlay open, else disk's (`None`).
    #[must_use]
    pub fn view_owner(&self, owner: Option<&OverlayOwner>) -> Option<OverlayOwner> {
        owner
            .filter(|owner| self.overlays.contains_key(*owner))
            .cloned()
    }

    fn changed_at(&self, owner: Option<&OverlayOwner>) -> u64 {
        let owner_changed = owner
            .and_then(|owner| self.owner_changed.get(owner))
            .copied()
            .unwrap_or_default();
        self.disk_changed.max(owner_changed)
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

    fn owner_bumped(&mut self, owner: &OverlayOwner) {
        let generation = self.bump();
        self.owner_changed.insert(owner.clone(), generation);
    }

    fn forget_owner(&mut self, owner: &OverlayOwner) {
        self.overlays.remove(owner);
        self.owner_changed.remove(owner);
        self.snapshots.remove(&Some(owner.clone()));
        self.bump();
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
    let unparseable = || IndexError::Unparseable {
        path: path.to_owned(),
    };
    let mut parser = Parser::new();
    parser
        .set_language(&language.grammar())
        .map_err(|_| unparseable())?;
    parser.parse(text, previous).ok_or_else(unparseable)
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
            snapshot_names(&index.snapshot(Some(&owner(OWNER_A)))),
            ["in_draft"]
        );
        assert_eq!(
            snapshot_names(&index.snapshot(Some(&owner(OWNER_B)))),
            ["on_disk"]
        );
    }

    #[test]
    fn snapshot_is_stale_until_rebuilt() {
        let mut index = Index::new(IngestLimits::default());
        index.upsert_file(PATH, "fn first() {}\n");
        let before = index.snapshot(None);
        assert!(index.is_current(&before, None));
        assert!(Arc::ptr_eq(&before, &index.snapshot(None)));

        let generation = index.generation();
        index.upsert_file(PATH, "fn second() {}\n");
        assert!(index.generation() > generation);
        assert!(!index.is_current(&before, None));
        let last = index.last_snapshot(None).unwrap();
        assert!(Arc::ptr_eq(&last, &before));

        let after = index.snapshot(None);
        assert!(index.is_current(&after, None));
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
    fn overlay_change_leaves_the_disk_snapshot_current() {
        let mut index = Index::new(IngestLimits::default());
        index.upsert_file(PATH, "fn on_disk() {}\n");
        let disk = index.snapshot(None);
        index
            .open(&owner(OWNER_A), PATH, "fn draft() {}\n", 1)
            .unwrap();
        assert!(index.is_current(&disk, None));
        assert!(index.is_current(&disk, Some(&owner(OWNER_B))));
        assert!(!index.is_current(&disk, Some(&owner(OWNER_A))));

        assert!(index.close_owner(&owner(OWNER_A)));
        assert!(index.is_current(&disk, Some(&owner(OWNER_A))));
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
        let job = index.snapshot_job(None);
        index.upsert_file(PATH, "fn second() {}\n");
        let early = Arc::new(job.build());
        index.adopt(Arc::clone(&early));
        assert!(!index.is_current(&early, None));

        let current = Arc::new(index.snapshot_job(None).build());
        index.adopt(Arc::clone(&current));
        index.adopt(early);
        assert!(Arc::ptr_eq(&index.last_snapshot(None).unwrap(), &current));
        assert!(Arc::ptr_eq(&index.snapshot(None), &current));
    }

    #[test]
    fn a_closed_owners_snapshot_is_not_adopted() {
        let mut index = Index::new(IngestLimits::default());
        let author = owner(OWNER_A);
        index.open(&author, PATH, "fn draft() {}\n", 1).unwrap();
        let job = index.snapshot_job(Some(&author));
        index.close_owner(&author);
        index.adopt(Arc::new(job.build()));
        assert!(index.last_snapshot(Some(&author)).is_none());
    }

    #[test]
    fn snapshots_are_send_and_sync() {
        fn shareable<T: Send + Sync>() {}
        fn movable<T: Send>() {}
        shareable::<Arc<Snapshot>>();
        movable::<Index>();
    }
}
