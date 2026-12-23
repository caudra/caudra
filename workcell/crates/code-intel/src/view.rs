//! What one owner sees: the published snapshot of the disk under the owner's open overlays.
//!
//! Nothing is rebuilt when an overlay changes. A query about one file reads that file's view, and
//! a query that resolves names builds a small snapshot of only the files those names need, so its
//! cost follows the files involved rather than the size of the tree.

use std::{collections::BTreeSet, sync::Arc};

use workcell_source_code_graph::{Link, Resolver};

use crate::{
    query::name_at,
    snapshot::{FileView, Snapshot},
};

/// How far a focused snapshot reaches beyond the files that define a name.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Reach {
    /// What the name at the cursor names.
    Definitions,
    /// Every use of it as well.
    Uses,
    /// Every use, and what its definitions call.
    Calls,
}

pub struct View {
    disk: Arc<Snapshot>,
    /// Sorted by path.
    overlays: Vec<FileView>,
    generation: u64,
}

impl View {
    /// `overlays` in any order; `generation` is the index generation the view reflects.
    #[must_use]
    pub fn new(disk: Arc<Snapshot>, mut overlays: Vec<FileView>, generation: u64) -> Self {
        overlays.sort_by(|left, right| left.path.cmp(&right.path));
        Self {
            disk,
            overlays,
            generation,
        }
    }

    #[must_use]
    pub const fn disk(&self) -> &Arc<Snapshot> {
        &self.disk
    }

    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    #[must_use]
    pub fn overlays(&self) -> &[FileView] {
        &self.overlays
    }

    #[must_use]
    pub fn overlay(&self, path: &str) -> Option<&FileView> {
        self.overlays
            .binary_search_by(|view| view.path.as_ref().cmp(path))
            .ok()
            .map(|index| &self.overlays[index])
    }

    /// `path` as the owner sees it: its overlay, else the bytes on disk.
    #[must_use]
    pub fn file(&self, path: &str) -> Option<&FileView> {
        self.overlay(path)
            .or_else(|| self.disk.file(path).map(|(_, view)| view))
    }

    /// A snapshot that resolves the name at `offset` in `path` as the whole view would: the disk
    /// snapshot itself while no overlay is open, else the overlays, `path`, and the disk files
    /// that define that name and its qualifier, plus what `reach` asks for.
    pub(crate) fn focus(&self, path: &str, offset: usize, reach: Reach) -> Option<Arc<Snapshot>> {
        let file = self.file(path)?;
        if self.overlays.is_empty() {
            return Some(Arc::clone(&self.disk));
        }
        let mut focus = Focus {
            view: self,
            paths: BTreeSet::from([file.path.as_ref()]),
        };
        if let Some((name, qualifier)) = name_at(file, offset) {
            focus.defining(name);
            focus.defining_all(qualifier);
            if reach != Reach::Definitions {
                focus.using(name);
            }
            if reach == Reach::Calls {
                focus.called_by(name);
            }
        }
        let views = focus
            .paths
            .into_iter()
            .filter(|path| self.overlay(path).is_none())
            .filter_map(|path| self.disk.file(path).map(|(_, view)| view.clone()))
            .chain(self.overlays.iter().cloned())
            .collect();
        Some(Arc::new(Snapshot::within(&self.disk, views)))
    }

    /// A snapshot of the overlays alone, for definitions the disk snapshot does not hold.
    pub(crate) fn overlaid(&self) -> Snapshot {
        Snapshot::within(&self.disk, self.overlays.clone())
    }

    /// `name` and every name it can stand for through a renamed import or re-export.
    fn originals(&self, name: &str) -> BTreeSet<String> {
        self.renamed(name, Resolver::originals, |link| {
            (link.local.as_deref(), link.original.as_deref())
        })
    }

    /// `name` and every name it can be imported or re-exported under.
    fn spellings(&self, name: &str) -> BTreeSet<String> {
        self.renamed(name, Resolver::spellings, |link| {
            (link.original.as_deref(), link.local.as_deref())
        })
    }

    /// `name` and all it leads to through the renames on disk and in the overlays, where `step`
    /// reads one rename as `(from, to)`.
    fn renamed(
        &self,
        name: &str,
        on_disk: impl Fn(&Resolver, &str) -> Vec<String>,
        step: impl Fn(&Link) -> (Option<&str>, Option<&str>),
    ) -> BTreeSet<String> {
        let mut names = BTreeSet::new();
        let mut pending = vec![name.to_owned()];
        while let Some(name) = pending.pop() {
            for reached in on_disk(self.disk.resolver(), &name) {
                if names.contains(&reached) {
                    continue;
                }
                pending.extend(
                    self.overlays
                        .iter()
                        .flat_map(|overlay| &overlay.facts.links)
                        .filter_map(|link| match step(link) {
                            (Some(from), Some(to)) if from == reached => Some(to.to_owned()),
                            _ => None,
                        }),
                );
                names.insert(reached);
            }
        }
        names
    }
}

/// The paths one focused snapshot holds besides the overlays, which it always holds.
struct Focus<'a> {
    view: &'a View,
    paths: BTreeSet<&'a str>,
}

impl<'a> Focus<'a> {
    fn defining(&mut self, name: &str) {
        let disk: &'a Snapshot = &self.view.disk;
        for original in self.view.originals(name) {
            self.paths.extend(
                disk.definitions_named(&original)
                    .map(|definition| disk.path(definition.file)),
            );
        }
    }

    fn defining_all<'n>(&mut self, names: impl IntoIterator<Item = &'n str>) {
        for name in names {
            self.defining(name);
        }
    }

    /// Adds the files that use `name`, and what defines each use's qualifier.
    fn using(&mut self, name: &str) {
        let view = self.view;
        let spellings: BTreeSet<String> = view
            .originals(name)
            .iter()
            .flat_map(|original| view.spellings(original))
            .collect();
        let mut qualifiers: BTreeSet<&str> = BTreeSet::new();
        for spelling in &spellings {
            for (_, reference) in view.disk.references_named(spelling) {
                self.paths.insert(view.disk.path(reference.file));
                qualifiers.extend(reference.qualifier.as_deref());
            }
        }
        for overlay in &view.overlays {
            qualifiers.extend(
                overlay
                    .facts
                    .references
                    .iter()
                    .filter(|reference| spellings.contains(&reference.name))
                    .filter_map(|reference| reference.qualifier.as_deref()),
            );
        }
        self.defining_all(qualifiers);
    }

    /// Adds what the bodies of `name`'s definitions call, so outgoing calls resolve.
    fn called_by(&mut self, name: &str) {
        let view = self.view;
        let disk = &view.disk;
        let names = view.originals(name);
        let definers: Vec<&FileView> = view
            .overlays
            .iter()
            .chain(
                names
                    .iter()
                    .flat_map(|name| disk.definitions_named(name))
                    .filter_map(|definition| disk.view(definition.file)),
            )
            .collect();
        let mut called: BTreeSet<&str> = BTreeSet::new();
        for file in definers {
            let facts = &file.facts;
            for reference in &facts.references {
                let inside = reference
                    .enclosing
                    .and_then(|local| facts.definitions.get(local))
                    .is_some_and(|definition| names.contains(&definition.name));
                if inside {
                    called.insert(&reference.name);
                    called.extend(reference.qualifier.as_deref());
                }
            }
        }
        self.defining_all(called);
    }
}
