//! The filesystem watcher.
//!
//! Caudra edits the same tree the workbench is showing, so panes that only
//! refreshed on `F5` would quietly disagree with the disk while the agent
//! works. The watcher turns that churn into three facts the panes can act on:
//! which files were written, whether the tree changed shape, and whether the
//! repository's own state moved.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::mem;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use flume::Receiver;
use ignore::WalkBuilder;
use notify::event::ModifyKind;
use notify::{
    Config, ErrorKind, Event, EventHandler, EventKind, EventKindMask, RecommendedWatcher,
    RecursiveMode, Result as Watched, Watcher as _,
};
use tracing::{info, warn};

use crate::fs::tree::GIT_DIR;

/// How long the tree has to stay quiet before a burst is reported.
const SETTLE: Duration = Duration::from_millis(200);
const REGISTER_THREAD_NAME: &str = "workbench-watch";
const REFS_DIR: &str = "refs";
const OBJECTS_DIR: &str = "objects";
const LOGS_DIR: &str = "logs";
const MAX_PENDING_EVENTS: usize = 4096;

#[derive(Default)]
struct GitMetadata {
    roots: Vec<PathBuf>,
}

impl GitMetadata {
    #[expect(
        clippy::disallowed_methods,
        reason = "a metadata helper: reads only the repository's paths"
    )]
    fn discover(root: &Path) -> Self {
        let Ok(repo) = workcell_git::discover(root) else {
            return Self::default();
        };
        let mut roots: Vec<_> = [repo.git_dir(), repo.common_dir()]
            .into_iter()
            .filter_map(|path| fs::canonicalize(path).ok())
            .collect();
        roots.sort();
        roots.dedup();
        Self { roots }
    }

    fn contains(&self, path: &Path) -> bool {
        self.roots.iter().any(|root| path.starts_with(root))
    }

    fn ignored(&self, path: &Path) -> bool {
        self.roots.iter().any(|root| {
            path.strip_prefix(root)
                .ok()
                .and_then(|relative| relative.components().next())
                .is_some_and(|part| part.as_os_str() == OBJECTS_DIR || part.as_os_str() == LOGS_DIR)
        })
    }

    fn register(&self, watcher: &mut RecommendedWatcher) -> usize {
        self.roots
            .iter()
            .map(|root| {
                let shallow = watcher.watch(root, RecursiveMode::NonRecursive).is_ok();
                let refs = watcher
                    .watch(&root.join(REFS_DIR), RecursiveMode::Recursive)
                    .is_ok();
                usize::from(shallow) + usize::from(refs)
            })
            .sum()
    }

    /// The kernel drops a watch along with its directory, so a `refs` directory
    /// made again is watched afresh.
    fn rewatch_refs(&self, watcher: &mut RecommendedWatcher, event: &Event) {
        for root in &self.roots {
            let refs = root.join(REFS_DIR);
            if event.paths.contains(&refs) {
                let _ = watcher.unwatch(&refs);
                let _ = watcher.watch(&refs, RecursiveMode::Recursive);
            }
        }
    }

    /// The metadata directories that sit under `dir`, spelled the way a walk of
    /// `dir` spells them rather than canonically.
    fn inside(&self, dir: &Path) -> HashSet<PathBuf> {
        let Ok(canonical) = fs::canonicalize(dir) else {
            return HashSet::new();
        };
        self.roots
            .iter()
            .filter_map(|root| root.strip_prefix(&canonical).ok())
            .filter(|relative| !relative.as_os_str().is_empty())
            .map(|relative| dir.join(relative))
            .collect()
    }
}

/// What a walk of a shown directory found.
#[derive(Debug, Default, PartialEq, Eq)]
struct Survey {
    /// The directory and every directory under it the tree shows.
    shown: HashSet<PathBuf>,
    /// Every other entry under it the tree shows.
    files: HashSet<PathBuf>,
    /// The directories beside shown ones that the tree leaves out: ignored
    /// ones, `.git`, and the repository's metadata.
    hidden: HashSet<PathBuf>,
    /// Watches that cover every shown directory and reach into no hidden one:
    /// a directory with nothing hidden anywhere under it is watched
    /// recursively, and one with something hidden is watched alone and split.
    watches: Vec<(PathBuf, RecursiveMode)>,
}

impl Survey {
    /// The root alone, watched without what lies under it.
    fn top(root: &Path) -> Self {
        Self {
            shown: HashSet::from([root.to_path_buf()]),
            watches: vec![(root.to_path_buf(), RecursiveMode::NonRecursive)],
            ..Self::default()
        }
    }
}

fn walker(dir: &Path, include_ignored: bool) -> WalkBuilder {
    let mut walk = WalkBuilder::new(dir);
    walk.hidden(false)
        .ignore(!include_ignored)
        .git_ignore(!include_ignored)
        .git_global(!include_ignored)
        .git_exclude(!include_ignored)
        .require_git(false);
    walk
}

/// Walks `dir`, which the tree shows. `top` is set for the root of the
/// watch, which is always watched alone, so an entry appearing beside the
/// subtrees is noticed without pulling in its neighbours. The walk stops,
/// with nothing surveyed, once `abandoned` holds.
fn survey(
    dir: &Path,
    top: bool,
    include_ignored: bool,
    git: &GitMetadata,
    abandoned: &dyn Fn() -> bool,
) -> Survey {
    let metadata = git.inside(dir);
    let mut shown = HashSet::from([dir.to_path_buf()]);
    let mut files = HashSet::new();
    let entries = walker(dir, include_ignored)
        .filter_entry(move |entry| entry.file_name() != GIT_DIR && !metadata.contains(entry.path()))
        .build()
        .filter_map(Result::ok)
        .filter(|entry| entry.depth() > 0);
    for entry in entries {
        if abandoned() {
            return Survey::default();
        }
        match entry.file_type().is_some_and(|kind| kind.is_dir()) {
            true => shown.insert(entry.into_path()),
            false => files.insert(entry.into_path()),
        };
    }
    let hidden: HashSet<PathBuf> = shown
        .iter()
        .filter_map(|parent| fs::read_dir(parent).ok())
        .flat_map(|entries| entries.flatten())
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .filter(|path| !shown.contains(path))
        .collect();
    let mut deepest_first: Vec<&PathBuf> = shown.iter().collect();
    deepest_first.sort_by_key(|path| Reverse(path.components().count()));
    let mut split: HashSet<&Path> = hidden.iter().filter_map(|path| path.parent()).collect();
    for path in deepest_first {
        if split.contains(path.as_path())
            && path != dir
            && let Some(parent) = path.parent()
        {
            split.insert(parent);
        }
    }
    if top {
        split.insert(dir);
    }
    let mode = |path: &Path| match split.contains(path) {
        true => RecursiveMode::NonRecursive,
        false => RecursiveMode::Recursive,
    };
    let mut watches: Vec<_> = shown
        .iter()
        .filter(|path| {
            path.as_path() == dir || path.parent().is_some_and(|parent| split.contains(parent))
        })
        .map(|path| (path.clone(), mode(path)))
        .collect();
    watches.sort_by(|a, b| a.0.cmp(&b.0));
    Survey {
        shown,
        files,
        hidden,
        watches,
    }
}

/// Whether the tree shows `path`, an entry of the shown directory `parent`.
fn shows(parent: &Path, path: &Path, include_ignored: bool, git: &GitMetadata) -> bool {
    path.file_name().is_some_and(|name| name != GIT_DIR)
        && !git.inside(parent).contains(path)
        && (include_ignored
            || walker(parent, false)
                .max_depth(Some(1))
                .build()
                .filter_map(Result::ok)
                .any(|entry| entry.depth() == 1 && entry.path() == path))
}

/// How much under its root a [`Watch`] covers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Reach {
    /// Every directory the tree shows.
    #[default]
    Tree,
    /// The root's own entries alone, for a directory whose files are open
    /// but whose tree is never shown, such as the home directory.
    Top,
}

/// Where the watches sit, and what the tree shows and leaves out.
#[derive(Default)]
struct Layout {
    reach: Reach,
    include_ignored: bool,
    shown: HashSet<PathBuf>,
    hidden: HashSet<PathBuf>,
    /// The shown directories watched alone, so a directory appearing in one
    /// needs a watch of its own.
    alone: HashSet<PathBuf>,
    placed: HashSet<PathBuf>,
}

impl Layout {
    fn absorb(&mut self, survey: Survey, watcher: Option<&mut RecommendedWatcher>) -> usize {
        self.shown.extend(survey.shown);
        self.hidden.extend(survey.hidden);
        let Some(watcher) = watcher else {
            return 0;
        };
        survey
            .watches
            .into_iter()
            .filter(|(dir, mode)| {
                if *mode == RecursiveMode::NonRecursive {
                    self.alone.insert(dir.clone());
                }
                watcher.watch(dir, *mode).is_ok() && self.placed.insert(dir.clone())
            })
            .count()
    }

    /// Keeps the watches and what the tree shows in step with `path`, an
    /// entry that appeared, vanished or moved. A directory made again is a
    /// new directory to the kernel, so a shown one is surveyed afresh. What a
    /// directory that appeared already holds was written before its watch, so
    /// those entries are returned to be told as changed.
    fn follow(
        &mut self,
        watcher: &mut RecommendedWatcher,
        path: &Path,
        git: &GitMetadata,
    ) -> HashSet<PathBuf> {
        let Some(parent) = path.parent() else {
            return HashSet::new();
        };
        if self.reach == Reach::Top || !self.shown.contains(parent) {
            return HashSet::new();
        }
        if self.shown.contains(path) {
            self.forget(watcher, path);
        }
        if !fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir()) {
            return HashSet::new();
        }
        if !shows(parent, path, self.include_ignored, git) {
            self.hidden.insert(path.to_path_buf());
            return HashSet::new();
        }
        self.hidden.remove(path);
        let mut survey = survey(path, false, self.include_ignored, git, &|| false);
        let mut appeared = mem::take(&mut survey.files);
        appeared.extend(survey.shown.iter().cloned());
        let alone = self.alone.contains(parent);
        self.absorb(survey, alone.then_some(watcher));
        appeared
    }

    fn forget(&mut self, watcher: &mut RecommendedWatcher, gone: &Path) {
        self.shown.retain(|dir| !dir.starts_with(gone));
        self.alone.retain(|dir| !dir.starts_with(gone));
        self.placed.retain(|dir| {
            let kept = !dir.starts_with(gone);
            if !kept {
                let _ = watcher.unwatch(dir);
            }
            kept
        });
    }

    /// Whether `path` is a directory the watch leaves out, or sits in one. A
    /// `structural` event still reports the directory itself, so a tree that
    /// lists it sees it appear and vanish, while writes inside it stay quiet.
    fn hides(&self, path: &Path, structural: bool) -> bool {
        path.ancestors()
            .skip(usize::from(structural))
            .any(|dir| self.hidden.contains(dir))
    }
}

/// What moved under the root since the last drain.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Changes {
    /// Paths outside `.git` that were written, created or removed.
    pub files: HashSet<PathBuf>,
    /// Set when an entry appeared, vanished or was renamed, so the tree has to
    /// be reread rather than only remarked.
    pub structural: bool,
    /// Set when the repository's own state moved, which is what makes a
    /// staged-versus-working listing stale.
    pub git: bool,
    /// Set when the kernel dropped events, so what was listed may be stale
    /// anywhere and the watch itself may have missed a directory.
    pub overflow: bool,
}

impl Changes {
    pub fn is_empty(&self) -> bool {
        self.files.is_empty() && !self.structural && !self.git && !self.overflow
    }

    fn merge(&mut self, other: Self) {
        self.files.extend(other.files);
        self.structural |= other.structural;
        self.git |= other.git;
        self.overflow |= other.overflow;
    }
}

/// Holds a burst back until it stops. A build or a `git checkout` writes
/// thousands of paths, and rereading every pane for each of them would cost far
/// more than the answer is worth, so the panes catch up once instead.
#[derive(Default)]
struct Settle {
    pending: Changes,
    /// When the last event landed, and so what the quiet is measured from.
    since: Option<Instant>,
}

impl Settle {
    fn absorb(&mut self, fresh: Changes, now: Instant) {
        if fresh.is_empty() {
            return;
        }
        self.pending.merge(fresh);
        self.since = Some(now);
    }

    fn take(&mut self, now: Instant) -> Changes {
        if self
            .since
            .is_none_or(|since| now.duration_since(since) < SETTLE)
        {
            return Changes::default();
        }
        self.since = None;
        mem::take(&mut self.pending)
    }
}

/// A watch over the parts of the root the tree shows.
///
/// Registering an inotify watch costs one `inotify_add_watch` per directory
/// under what is asked for, and `notify` blocks the caller until every one of
/// them is in. A recursive watch on a Rust checkout's root would walk `target`,
/// and one on a web project would walk `node_modules`, which hold most of the
/// directories and none of the source, and whose churn during a build would
/// reach every pane. So nothing the repository ignores is watched: a directory
/// with something ignored under it is watched alone, and its shown
/// subdirectories each get a watch of their own. Registration runs on its own
/// thread, so opening the workbench costs nothing that scales with the tree,
/// and directories that appear later are watched as they appear, so the watch
/// never has to start over.
///
/// Dropping this stops the watch, so closing the workbench does not leave a
/// thread holding kernel handles for a tree nobody is looking at.
pub struct Watch {
    events: Receiver<Watched<Event>>,
    overflow: Arc<AtomicBool>,
    settle: Settle,
    /// Held only to keep the watch alive; every event arrives on the channel.
    /// Empty until registration hands it over.
    watcher: Option<RecommendedWatcher>,
    git: GitMetadata,
    layout: Layout,
    registered: Receiver<(RecommendedWatcher, GitMetadata, Layout)>,
}

impl Watch {
    pub fn start(root: &Path) -> Option<Self> {
        Self::start_with_ignored(root, false, Reach::Tree)
    }

    pub fn start_with_ignored(root: &Path, include_ignored: bool, reach: Reach) -> Option<Self> {
        let (sender, events) = flume::bounded(MAX_PENDING_EVENTS);
        let overflow = Arc::new(AtomicBool::new(false));
        let overrun = Arc::clone(&overflow);
        let mut watcher = watcher(move |event: Watched<Event>| {
            let rescan = event.as_ref().is_ok_and(Event::need_rescan);
            if rescan || event.is_err() || sender.try_send(event).is_err() {
                overrun.store(true, Ordering::Release);
            }
        })
        .ok()?;
        let (done, registered) = flume::bounded(1);
        let root = root.to_path_buf();
        thread::Builder::new()
            .name(REGISTER_THREAD_NAME.to_owned())
            .spawn(move || {
                let started = Instant::now();
                let git = GitMetadata::discover(&root);
                let metadata_watched = git.register(&mut watcher);
                let survey = match reach {
                    Reach::Tree => survey(&root, true, include_ignored, &git, &|| {
                        done.is_disconnected()
                    }),
                    Reach::Top => Survey::top(&root),
                };
                if done.is_disconnected() {
                    return;
                }
                let wanted = survey.watches.len();
                let mut layout = Layout {
                    reach,
                    include_ignored,
                    ..Layout::default()
                };
                let watched = layout.absorb(survey, Some(&mut watcher));
                info!(
                    ?reach,
                    wanted,
                    watched,
                    shown = layout.shown.len(),
                    hidden = layout.hidden.len(),
                    metadata_watched,
                    register_ms = started.elapsed().as_millis() as u64,
                    "workbench watch started"
                );
                // A workbench closed mid-registration has already dropped the
                // receiver, and the watcher falling out of the refused send is
                // what stops the watch.
                let _ = done.send((watcher, git, layout));
            })
            .ok()?;
        Some(Self {
            events,
            overflow,
            settle: Settle::default(),
            watcher: None,
            git: GitMetadata::default(),
            layout: Layout::default(),
            registered,
        })
    }

    /// Whether the watch is live. Registration runs on its own thread, so a
    /// change made before this holds is one the watch never saw.
    pub fn is_live(&mut self) -> bool {
        if let Ok((watcher, git, layout)) = self.registered.try_recv() {
            self.watcher = Some(watcher);
            self.settle.absorb(
                Changes {
                    git: !git.roots.is_empty(),
                    ..Changes::default()
                },
                Instant::now(),
            );
            self.git = git;
            self.layout = layout;
        }
        self.watcher.is_some()
    }

    /// Empty until the tree has been quiet for [`SETTLE`], so a caller can ask
    /// on every frame without paying for a walk on every write.
    pub fn drain(&mut self) -> Changes {
        if !self.is_live() {
            return Changes::default();
        }
        let now = Instant::now();
        let events: Vec<_> = self.events.try_iter().flatten().collect();
        let mut appeared = Changes::default();
        if let Some(watcher) = &mut self.watcher {
            for event in events.iter().filter(|event| reshapes(&event.kind)) {
                self.git.rewatch_refs(watcher, event);
                for path in &event.paths {
                    appeared
                        .files
                        .extend(self.layout.follow(watcher, path, &self.git));
                }
            }
        }
        appeared.structural = !appeared.files.is_empty();
        self.settle.absorb(appeared, now);
        self.settle.absorb(
            fold(events.into_iter(), Some(&self.git), Some(&self.layout)),
            now,
        );
        let mut changes = self.settle.take(now);
        if self.overflow.swap(false, Ordering::AcqRel) {
            changes.structural = true;
            changes.git = true;
            changes.overflow = true;
        }
        changes
    }
}

/// What became of a directory [`HostWatch::sync`] or [`DirWatch::sync`] was
/// asked to watch.
enum Placement {
    Watched,
    /// Absent when last asked, so each sync spends one `stat` on whether it
    /// has appeared since.
    Missing,
    /// Present but refused, for permissions or the watch limit, and not asked
    /// again while it stays listed.
    Refused,
}

/// Directories watched each on its own and never recursively, so every watch
/// is a single `inotify_add_watch` and nothing is left for a registration
/// thread to do.
#[derive(Default)]
struct Placements(HashMap<PathBuf, Placement>);

impl Placements {
    /// Watches exactly `dirs` from now on, answering whether any watch was
    /// placed afresh. A directory already watched or already refused costs
    /// nothing.
    fn sync(&mut self, watcher: &mut RecommendedWatcher, dirs: &HashSet<PathBuf>) -> bool {
        self.0.retain(|dir, placement| {
            let listed = dirs.contains(dir);
            if !listed && matches!(placement, Placement::Watched) {
                let _ = watcher.unwatch(dir);
            }
            listed
        });
        let mut placed = false;
        for dir in dirs {
            let retry = match self.0.get(dir) {
                None => true,
                Some(Placement::Missing) => dir.is_dir(),
                Some(Placement::Watched | Placement::Refused) => false,
            };
            if retry {
                let placement = place(watcher, dir);
                placed |= matches!(placement, Placement::Watched);
                self.0.insert(dir.clone(), placement);
            }
        }
        placed
    }

    /// Places `path` afresh when it is listed, answering whether it is
    /// watched now. The kernel drops a watch along with its directory, and one
    /// made again in its place is a new directory to watch.
    fn replace(&mut self, watcher: &mut RecommendedWatcher, path: &Path) -> bool {
        let Some(placement) = self.0.get_mut(path) else {
            return false;
        };
        if matches!(placement, Placement::Watched) {
            let _ = watcher.unwatch(path);
        }
        *placement = place(watcher, path);
        matches!(placement, Placement::Watched)
    }
}

/// A watch over directories outside the project: Caudra's own, the session's
/// scratch space, a folder the user added.
///
/// These sit wherever the machine keeps them, a home directory among them, so
/// each is watched on its own and never recursively. Every watch is then a
/// single `inotify_add_watch`, which leaves nothing for a registration thread
/// to do. A repository one of them belongs to is not the project's, so nothing
/// here asks git anything and [`Changes::git`] is never set.
///
/// Paths are reported as `notify` spells them under the directory passed to
/// [`HostWatch::sync`], so a caller that keys tabs by path should pass
/// directories spelled the way those keys are.
///
/// Dropping this stops every watch.
pub struct HostWatch {
    events: Receiver<Watched<Event>>,
    settle: Settle,
    /// Held only to keep the watches alive; every event arrives on the channel.
    watcher: RecommendedWatcher,
    placements: Placements,
}

impl HostWatch {
    pub fn start() -> Option<Self> {
        let (sender, events) = flume::unbounded();
        let watcher = watcher(sender).ok()?;
        Some(Self {
            events,
            settle: Settle::default(),
            watcher,
            placements: Placements::default(),
        })
    }

    /// Watches exactly `dirs` from now on. A directory already watched or
    /// already refused costs nothing, so this can run whenever the listing
    /// might have changed.
    pub fn sync(&mut self, dirs: &HashSet<PathBuf>) {
        self.placements.sync(&mut self.watcher, dirs);
    }

    /// Empty until the directories have been quiet for [`SETTLE`], like
    /// [`Watch::drain`].
    pub fn drain(&mut self) -> Changes {
        let now = Instant::now();
        let events: Vec<_> = self.events.try_iter().flatten().collect();
        for event in events.iter().filter(|event| reshapes(&event.kind)) {
            for path in &event.paths {
                self.placements.replace(&mut self.watcher, path);
            }
        }
        self.settle
            .absorb(fold(events.into_iter(), None, None), now);
        self.settle.take(now)
    }
}

/// What a [`DirWatch`] hears.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Heard<'a> {
    /// An entry of a watched directory appeared, vanished or changed.
    Changed(&'a Path),
    /// The kernel dropped events, so anything may have.
    Lost,
}

/// A watch over directories, each on its own and never recursively, that
/// tells its callback of every entry in them that appeared, vanished or
/// changed as it happens, where [`HostWatch`] waits to be drained. Nothing is
/// filtered, `.git` included, so it suits a caller that watches git's own
/// records.
///
/// The callback runs on the watcher's own thread, which also places every
/// watch, so it has to return promptly and never reach back into this watch.
///
/// Dropping this stops every watch.
pub struct DirWatch {
    watcher: RecommendedWatcher,
    placements: Placements,
    /// Entries the callback heard appear, vanish or move since the last sync,
    /// which may be watched directories the kernel dropped.
    reshaped: Arc<Mutex<HashSet<PathBuf>>>,
}

impl DirWatch {
    pub fn start(on_change: impl Fn(Heard<'_>) + Send + 'static) -> Option<Self> {
        let reshaped = Arc::<Mutex<HashSet<PathBuf>>>::default();
        let heard = Arc::clone(&reshaped);
        let watcher = watcher(move |event: Watched<Event>| match event {
            Ok(event) if !event.need_rescan() => {
                if reshapes(&event.kind) {
                    heard
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .extend(event.paths.iter().cloned());
                }
                for path in &event.paths {
                    on_change(Heard::Changed(path));
                }
            }
            _ => on_change(Heard::Lost),
        })
        .ok()?;
        Some(Self {
            watcher,
            placements: Placements::default(),
            reshaped,
        })
    }

    /// Watches exactly `dirs` from now on, placing afresh a listed directory
    /// that vanished or was made again since, and answers whether any watch
    /// was placed afresh. What changed in a directory before its watch was
    /// placed was never heard, so a caller reads it again when this is true.
    pub fn sync(&mut self, dirs: &HashSet<PathBuf>) -> bool {
        let reshaped =
            mem::take(&mut *self.reshaped.lock().unwrap_or_else(PoisonError::into_inner));
        let mut placed = false;
        for path in &reshaped {
            placed |= self.placements.replace(&mut self.watcher, path);
        }
        self.placements.sync(&mut self.watcher, dirs) || placed
    }
}

/// A watcher told only of entries that appeared, vanished or changed. Every
/// read in a watched tree, the server's own git status among them, is an
/// access event, and those would fill the queue with nothing to report.
fn watcher(handler: impl EventHandler) -> Watched<RecommendedWatcher> {
    RecommendedWatcher::new(
        handler,
        Config::default().with_event_kinds(EventKindMask::CORE),
    )
}

/// Watches `dir` itself, never what sits under it.
fn place(watcher: &mut RecommendedWatcher, dir: &Path) -> Placement {
    match watcher.watch(dir, RecursiveMode::NonRecursive) {
        Ok(()) => Placement::Watched,
        Err(error) if matches!(error.kind, ErrorKind::PathNotFound) => Placement::Missing,
        Err(error) => {
            warn!(%error, dir = %dir.display(), "a directory refused a watch");
            Placement::Refused
        }
    }
}

/// Whether an entry appeared, vanished or moved, rather than changed in place.
fn reshapes(kind: &EventKind) -> bool {
    matches!(
        kind,
        EventKind::Create(_) | EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_))
    )
}

/// Kept apart from the watch so the classification can be tested against
/// events built by hand rather than against a real tree and a sleep.
///
/// `git` is the project's repository. Without one, as for a directory outside
/// the project, paths under `.git` are dropped rather than reported as
/// repository state, since no pane shows that repository.
/// `layout`, when given, leaves out what the tree does not show.
fn fold(
    events: impl Iterator<Item = Event>,
    git: Option<&GitMetadata>,
    layout: Option<&Layout>,
) -> Changes {
    let mut changes = Changes::default();
    for event in events {
        let structural = reshapes(&event.kind);
        if !structural && !matches!(event.kind, EventKind::Modify(_)) {
            continue;
        }
        for path in event.paths {
            if git.is_some_and(|git| git.ignored(&path)) {
                continue;
            }
            if in_git_dir(&path) || git.is_some_and(|git| git.contains(&path)) {
                changes.git |= git.is_some();
                continue;
            }
            if layout.is_some_and(|layout| layout.hides(&path, structural)) {
                continue;
            }
            changes.structural |= structural;
            changes.files.insert(path);
        }
    }
    changes
}

/// One commit rewrites a dozen paths under `.git`, and every one of them means
/// the same thing to the panes, so they collapse into a single flag.
fn in_git_dir(path: &Path) -> bool {
    path.components().any(|part| part.as_os_str() == GIT_DIR)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};
    use std::thread;
    use std::time::{Duration, Instant};

    use flume::Receiver;
    use notify::event::{CreateKind, MetadataKind, ModifyKind, RemoveKind, RenameMode};
    use notify::{Event, EventKind, RecursiveMode, Result as Watched};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        Changes, DirWatch, GitMetadata, Heard, HostWatch, Layout, MAX_PENDING_EVENTS, Reach,
        SETTLE, Settle, Survey, Watch, fold, survey,
    };

    /// Bounds a failure rather than pacing a success: a working watch answers in
    /// tens of milliseconds and the test ends there, while a broken one is only
    /// distinguishable from a slow one by giving up eventually.
    const DELIVERY_DEADLINE: Duration = Duration::from_secs(10);
    /// Short enough that the test ends as soon as the burst settles.
    const POLL: Duration = Duration::from_millis(10);

    const NOT_LISTED: &str = "a path that changed is missing from the drained set";
    const WRONG_SHAPE: &str = "the tree was told the wrong thing about its shape";
    const GIT_LEAKED: &str =
        "a path under .git was reported as a file rather than as repository state";
    const TOO_EAGER: &str = "a burst was reported before the tree went quiet";
    const HELD_BACK: &str = "a settled burst was not reported";
    const WRONG_TREES: &str =
        "the watch must cover the source trees and skip .git and whatever the repository ignores";
    const NEVER_LIVE: &str = "the watch never finished registering";
    const NOT_DELIVERED: &str = "a write under a watched subtree never reached the drain";
    const METADATA: &str = "metadata";
    const PROJECT: &str = "project";
    const HEAD: &str = "HEAD";
    const BRANCH: &str = "refs/heads/main";
    const HEAD_CONTENT: &str = "ref: refs/heads/main\n";
    const OBJECT_ID: &str = "0123456789012345678901234567890123456789\n";
    const WRONG_METADATA: &str = "repository metadata paths were not resolved or deduplicated";
    const OBJECT_CHURN: &str = "object or reflog churn must not refresh repository state";
    const STORAGE: &str = "storage";
    const SOURCE: &str = "source";
    const NEW_SOURCE: &str = "new-source";
    const SOURCE_FILE: &str = "new.rs";
    const SOURCE_CONTENT: &str = "fn main() {}\n";
    #[cfg(unix)]
    const WORKTREE_ALIAS: &str = "alias";
    const SENTINEL_FILE: &str = "sentinel.rs";
    const KEPT: &str = "kept";
    const DROPPED: &str = "dropped";
    const NESTED: &str = "nested";
    const LATER: &str = "later";
    const STILL_WATCHED: &str = "a directory dropped from the set was still reported";
    const TOO_DEEP: &str = "a host directory was watched recursively";
    const GIT_REFRESHED: &str = "a directory outside the project refreshed source control";
    const IGNORED_LEAKED: &str = "something the repository ignores reached the panes";
    const NOT_FOLLOWED: &str = "a directory that appeared was not watched";
    const READS_OVERFLOWED: &str = "reading files in the tree was reported as a change";
    const WEB: &str = "web";
    const DIST: &str = "dist";
    const NOT_PLACED: &str = "a directory newly watched was not reported as placed";
    const PLACED_AGAIN: &str = "a directory already watched was reported as placed again";
    const PLACED_MISSING: &str = "a missing directory was reported as placed";
    const EVENTS_LOST: &str = "the watch lost events";
    const TOP_TOO_DEEP: &str = "a watch of the root's own entries reported a change under it";
    const KEPT_WALKING: &str = "an abandoned survey kept walking";

    const CONTENT: EventKind = EventKind::Modify(ModifyKind::Data(notify::event::DataChange::Any));
    const CREATED: EventKind = EventKind::Create(CreateKind::File);
    const REMOVED: EventKind = EventKind::Remove(RemoveKind::File);
    const RENAMED: EventKind = EventKind::Modify(ModifyKind::Name(RenameMode::Any));
    const CHMOD: EventKind = EventKind::Modify(ModifyKind::Metadata(MetadataKind::Permissions));

    fn event(kind: EventKind, path: &str) -> Event {
        Event::new(kind).add_path(PathBuf::from(path))
    }

    fn drained(events: Vec<Event>) -> Changes {
        fold(events.into_iter(), Some(&GitMetadata::default()), None)
    }

    fn external_repository() -> TempDir {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join(PROJECT);
        fs::create_dir(&root).unwrap();
        gix::init(&root).unwrap();
        let metadata = dir.path().join(METADATA);
        fs::rename(root.join(super::GIT_DIR), &metadata).unwrap();
        fs::write(
            root.join(super::GIT_DIR),
            format!("gitdir: {}\n", metadata.display()),
        )
        .unwrap();
        dir
    }

    fn live_watch(root: &Path) -> Watch {
        let mut watch = Watch::start(root).unwrap();
        let deadline = Instant::now() + DELIVERY_DEADLINE;
        while !watch.is_live() {
            assert!(Instant::now() < deadline, "{NEVER_LIVE}");
            thread::yield_now();
        }
        git_change(&mut watch);
        watch
    }

    fn git_change(watch: &mut Watch) {
        let deadline = Instant::now() + DELIVERY_DEADLINE;
        loop {
            let changes = watch.drain();
            assert!(changes.files.is_empty(), "{GIT_LEAKED}");
            assert!(!changes.structural, "{WRONG_SHAPE}");
            if changes.git {
                return;
            }
            assert!(Instant::now() < deadline, "{NOT_DELIVERED}");
            thread::yield_now();
        }
    }

    fn file_change(watch: &mut Watch, path: &Path) {
        let deadline = Instant::now() + DELIVERY_DEADLINE;
        loop {
            if watch.drain().files.contains(path) {
                return;
            }
            assert!(Instant::now() < deadline, "{NOT_DELIVERED}");
            thread::yield_now();
        }
    }

    fn listed(dirs: &[&Path]) -> HashSet<PathBuf> {
        dirs.iter().map(|dir| dir.to_path_buf()).collect()
    }

    fn host_watch(dirs: &[&Path]) -> HostWatch {
        let mut watch = HostWatch::start().unwrap();
        watch.sync(&listed(dirs));
        watch
    }

    /// Everything drained until `path` shows up. A single inotify queue keeps
    /// its events in order, so a path written before `path` and missing from
    /// this was never reported, which is how a test proves a negative without
    /// waiting out a guess.
    fn host_change(watch: &mut HostWatch, path: &Path) -> Changes {
        let deadline = Instant::now() + DELIVERY_DEADLINE;
        let mut seen = Changes::default();
        loop {
            seen.merge(watch.drain());
            if seen.files.contains(path) {
                return seen;
            }
            assert!(Instant::now() < deadline, "{NOT_DELIVERED}");
            thread::sleep(POLL);
        }
    }

    #[test_case("HEAD", CONTENT ; "head")]
    #[test_case("index", RENAMED ; "index_replacement")]
    #[test_case("packed-refs", RENAMED ; "packed_refs_replacement")]
    #[test_case("refs/heads/main", CREATED ; "new_branch")]
    #[test_case("refs/heads/main", REMOVED ; "removed_branch")]
    #[test_case("refs/heads/main", RENAMED ; "branch_replacement")]
    fn external_metadata_events_only_refresh_git(relative: &str, kind: EventKind) {
        let root = PathBuf::from(METADATA);
        let changes = fold(
            [Event::new(kind).add_path(root.join(relative))].into_iter(),
            Some(&GitMetadata { roots: vec![root] }),
            None,
        );
        assert!(changes.git, "{NOT_DELIVERED}");
        assert!(changes.files.is_empty(), "{GIT_LEAKED}");
        assert!(!changes.structural, "{WRONG_SHAPE}");
    }

    #[test_case("objects/ab/cdef" ; "loose_object")]
    #[test_case("objects/pack/new.pack" ; "pack")]
    #[test_case("logs/HEAD" ; "reflog")]
    fn object_and_reflog_events_do_not_refresh_git(relative: &str) {
        let root = PathBuf::from(super::GIT_DIR);
        let changes = fold(
            [Event::new(CREATED).add_path(root.join(relative))].into_iter(),
            Some(&GitMetadata { roots: vec![root] }),
            None,
        );
        assert!(changes.is_empty(), "{OBJECT_CHURN}");
    }

    #[test_case(false ; "repository_root")]
    #[test_case(true ; "repository_subdirectory")]
    fn metadata_discovery_deduplicates_normal_repository_paths(nested: bool) {
        let dir = TempDir::new().unwrap();
        gix::init(dir.path()).unwrap();
        let root = if nested {
            let root = dir.path().join(PROJECT);
            fs::create_dir(&root).unwrap();
            root
        } else {
            dir.path().to_path_buf()
        };
        assert_eq!(
            GitMetadata::discover(&root).roots,
            vec![fs::canonicalize(dir.path().join(super::GIT_DIR)).unwrap()],
            "{WRONG_METADATA}"
        );
    }

    #[test]
    fn external_metadata_is_discovered_and_watched() {
        let dir = external_repository();
        let root = dir.path().join(PROJECT);
        let metadata = dir.path().join(METADATA);
        assert_eq!(
            GitMetadata::discover(&root).roots,
            vec![fs::canonicalize(&metadata).unwrap()],
            "{WRONG_METADATA}"
        );
        let mut watch = live_watch(&root);
        fs::write(metadata.join(HEAD), HEAD_CONTENT).unwrap();
        git_change(&mut watch);
    }

    #[test_case(false ; "direct_metadata")]
    #[test_case(true ; "nested_metadata")]
    fn source_watches_exclude_external_metadata_without_losing_siblings(nested: bool) {
        let dir = external_repository();
        let root = dir.path().join(PROJECT);
        let parent = if nested {
            let parent = root.join(STORAGE);
            fs::create_dir(&parent).unwrap();
            parent
        } else {
            root.clone()
        };
        let metadata = parent.join(METADATA);
        fs::rename(dir.path().join(METADATA), &metadata).unwrap();
        fs::write(
            root.join(super::GIT_DIR),
            format!("gitdir: {}\n", metadata.display()),
        )
        .unwrap();
        let source = parent.join(SOURCE);
        fs::create_dir(&source).unwrap();
        let watched = survey(&root, true, false, &GitMetadata::discover(&root), &|| false).watches;
        let new_source = parent.join(NEW_SOURCE);
        let expected = if nested {
            vec![
                (root.clone(), RecursiveMode::NonRecursive),
                (parent, RecursiveMode::NonRecursive),
                (source, RecursiveMode::Recursive),
            ]
        } else {
            vec![
                (root.clone(), RecursiveMode::NonRecursive),
                (source, RecursiveMode::Recursive),
            ]
        };
        assert_eq!(watched, expected, "{OBJECT_CHURN}");
        let mut watch = live_watch(&root);
        fs::create_dir(&new_source).unwrap();
        file_change(&mut watch, &new_source);
        let file = new_source.join(SOURCE_FILE);
        fs::write(&file, SOURCE_CONTENT).unwrap();
        file_change(&mut watch, &file);
    }

    #[cfg(unix)]
    #[test]
    fn source_watches_compare_canonical_metadata_paths() {
        let dir = external_repository();
        let root = dir.path().join(PROJECT);
        let metadata = root.join(METADATA);
        fs::rename(dir.path().join(METADATA), &metadata).unwrap();
        fs::write(
            root.join(super::GIT_DIR),
            format!("gitdir: {}\n", metadata.display()),
        )
        .unwrap();
        fs::create_dir(root.join(SOURCE)).unwrap();
        let alias = dir.path().join(WORKTREE_ALIAS);
        symlink(&root, &alias).unwrap();
        assert_eq!(
            survey(&alias, true, false, &GitMetadata::discover(&alias), &|| {
                false
            })
            .watches,
            vec![
                (alias.clone(), RecursiveMode::NonRecursive),
                (alias.join(SOURCE), RecursiveMode::Recursive),
            ],
            "{OBJECT_CHURN}"
        );
    }

    #[test_case(false ; "refs_created_after_registration")]
    #[test_case(true ; "refs_replaced_after_registration")]
    fn a_new_refs_directory_stays_watched(replace: bool) {
        let dir = external_repository();
        let root = dir.path().join(PROJECT);
        let metadata = dir.path().join(METADATA);
        let mut watch = live_watch(&root);
        fs::remove_dir_all(metadata.join(super::REFS_DIR)).unwrap();
        if !replace {
            git_change(&mut watch);
        }
        let branch = metadata.join(BRANCH);
        fs::create_dir_all(branch.parent().unwrap()).unwrap();
        fs::write(&branch, OBJECT_ID).unwrap();
        git_change(&mut watch);
        fs::write(&branch, OBJECT_ID).unwrap();
        git_change(&mut watch);
    }

    #[test]
    fn registration_reconciles_git_once_and_keeps_early_events() {
        let (sender, events) = flume::unbounded();
        let (done, registered) = flume::bounded(1);
        let mut watch = Watch {
            events,
            overflow: Default::default(),
            settle: Settle::default(),
            watcher: None,
            git: GitMetadata::default(),
            layout: Layout::default(),
            registered,
        };
        let metadata = PathBuf::from(METADATA);
        sender
            .send(Ok(Event::new(CONTENT).add_path(metadata.join(HEAD))))
            .unwrap();
        assert!(watch.drain().is_empty(), "{TOO_EAGER}");
        assert_eq!(watch.events.len(), 1, "{NOT_DELIVERED}");
        done.send((
            notify::recommended_watcher(|_: Watched<Event>| {}).unwrap(),
            GitMetadata {
                roots: vec![metadata],
            },
            Layout::default(),
        ))
        .unwrap();
        assert!(watch.is_live(), "{NEVER_LIVE}");
        assert!(watch.settle.pending.git, "{NOT_DELIVERED}");
        assert!(watch.drain().is_empty(), "{TOO_EAGER}");
        let changes = watch.settle.take(Instant::now() + SETTLE);
        assert!(changes.git, "{NOT_DELIVERED}");
        assert!(changes.files.is_empty(), "{GIT_LEAKED}");
        assert!(watch.is_live(), "{NEVER_LIVE}");
        assert!(
            watch.settle.take(Instant::now() + SETTLE).is_empty(),
            "{HELD_BACK}"
        );
        assert!(watch.drain().is_empty(), "{HELD_BACK}");
    }

    #[test]
    fn a_written_file_is_listed_without_disturbing_the_tree() {
        let changes = drained(vec![event(CONTENT, "/root/a.rs")]);
        assert!(
            changes.files.contains(&PathBuf::from("/root/a.rs")),
            "{NOT_LISTED}"
        );
        assert!(!changes.structural, "{WRONG_SHAPE}");
        assert!(!changes.git, "{GIT_LEAKED}");
    }

    #[test_case(CREATED ; "created")]
    #[test_case(REMOVED ; "removed")]
    #[test_case(RENAMED ; "renamed")]
    fn an_entry_appearing_or_leaving_makes_the_tree_stale(kind: EventKind) {
        assert!(
            drained(vec![event(kind, "/root/a.rs")]).structural,
            "{WRONG_SHAPE}"
        );
    }

    #[test_case(CONTENT ; "written")]
    #[test_case(CHMOD ; "chmod")]
    fn a_change_in_place_leaves_the_tree_alone(kind: EventKind) {
        assert!(
            !drained(vec![event(kind, "/root/a.rs")]).structural,
            "{WRONG_SHAPE}"
        );
    }

    #[test]
    fn everything_under_the_git_directory_collapses_into_one_flag() {
        let changes = drained(vec![
            event(CONTENT, "/root/.git/index"),
            event(CREATED, "/root/.git/refs/heads/main"),
        ]);
        assert!(changes.git, "{GIT_LEAKED}");
        assert!(changes.files.is_empty(), "{GIT_LEAKED}");
        assert!(!changes.structural, "{WRONG_SHAPE}");
    }

    #[test]
    fn repeated_writes_to_one_file_drain_as_a_single_path() {
        let changes = drained(vec![
            event(CONTENT, "/root/a.rs"),
            event(CONTENT, "/root/a.rs"),
        ]);
        assert_eq!(changes.files.len(), 1, "{NOT_LISTED}");
    }

    #[test]
    fn nothing_happening_drains_as_nothing() {
        assert!(drained(Vec::new()).is_empty(), "{NOT_LISTED}");
        assert!(
            drained(vec![Event::new(EventKind::Access(
                notify::event::AccessKind::Read
            ))])
            .is_empty(),
            "{NOT_LISTED}"
        );
    }

    #[test]
    fn a_burst_is_held_until_the_writing_stops() {
        let start = Instant::now();
        let mut settle = Settle::default();
        settle.absorb(drained(vec![event(CONTENT, "/root/a.rs")]), start);
        assert!(settle.take(start + SETTLE / 2).is_empty(), "{TOO_EAGER}");

        settle.absorb(drained(vec![event(CONTENT, "/root/b.rs")]), start + SETTLE);
        assert!(
            settle.take(start + SETTLE * 3 / 2).is_empty(),
            "{TOO_EAGER}"
        );

        let changes = settle.take(start + SETTLE * 2);
        assert_eq!(changes.files.len(), 2, "{HELD_BACK}");
    }

    #[test]
    fn a_reported_burst_is_not_reported_twice() {
        let start = Instant::now();
        let mut settle = Settle::default();
        settle.absorb(drained(vec![event(CREATED, "/root/a.rs")]), start);

        assert!(settle.take(start + SETTLE).structural, "{HELD_BACK}");
        assert!(settle.take(start + SETTLE * 2).is_empty(), "{HELD_BACK}");
    }

    /// The watch is now a set of subtrees rather than one recursive watch on
    /// the root, and nothing else covers the case where that set is registered
    /// but delivers nothing: the panes would simply stop noticing the disk.
    #[test]
    fn a_write_under_a_watched_subtree_is_delivered() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        fs::create_dir(root.join("src")).unwrap();
        let mut watch = Watch::start(root).expect("a watch over a plain directory");

        let deadline = Instant::now() + DELIVERY_DEADLINE;
        while !watch.is_live() {
            assert!(Instant::now() < deadline, "{NEVER_LIVE}");
            thread::yield_now();
        }

        let path = root.join("src/a.rs");
        fs::write(&path, "fn main() {}\n").unwrap();
        let delivered = loop {
            let changes = watch.drain();
            if !changes.is_empty() {
                break changes;
            }
            assert!(Instant::now() < deadline, "{NOT_DELIVERED}");
            thread::sleep(POLL);
        };

        assert!(delivered.files.contains(&path), "{NOT_DELIVERED}");
    }

    /// `target` is the whole reason the watch stopped being recursive: it holds
    /// far more directories than the source does and none of them are source.
    #[test]
    fn only_the_trees_the_repository_keeps_are_watched() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join(".git/objects")).unwrap();
        fs::create_dir_all(root.join("target/debug")).unwrap();
        fs::create_dir(root.join("src")).unwrap();
        fs::create_dir(root.join(".github")).unwrap();
        fs::write(root.join(".gitignore"), "target\n").unwrap();
        fs::write(root.join("Cargo.toml"), "").unwrap();

        assert_eq!(
            survey(root, true, false, &GitMetadata::default(), &|| false).watches,
            vec![
                (root.to_path_buf(), RecursiveMode::NonRecursive),
                (root.join(".github"), RecursiveMode::Recursive),
                (root.join("src"), RecursiveMode::Recursive),
            ],
            "{WRONG_TREES}"
        );
    }

    /// An ignored directory deep in a subtree is what a recursive watch on the
    /// subtree would reach, so the subtree is split around it instead.
    #[test]
    fn a_subtree_holding_an_ignored_directory_is_split_around_it() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        let web = root.join(WEB);
        fs::create_dir_all(web.join(DIST).join(NESTED)).unwrap();
        fs::create_dir_all(web.join(SOURCE).join(NESTED)).unwrap();
        fs::write(root.join(".gitignore"), format!("{DIST}\n")).unwrap();

        let found = survey(root, true, false, &GitMetadata::default(), &|| false);

        assert_eq!(
            found.watches,
            vec![
                (root.to_path_buf(), RecursiveMode::NonRecursive),
                (web.clone(), RecursiveMode::NonRecursive),
                (web.join(SOURCE), RecursiveMode::Recursive),
            ],
            "{WRONG_TREES}"
        );
        assert!(found.hidden.contains(&web.join(DIST)), "{WRONG_TREES}");
        assert!(
            survey(root, true, true, &GitMetadata::default(), &|| false)
                .watches
                .contains(&(web, RecursiveMode::Recursive)),
            "{WRONG_TREES}"
        );
    }

    #[test_case("/root/web/dist/a.js", true, true ; "inside")]
    #[test_case("/root/web/dist", true, false ; "itself_reshaped")]
    #[test_case("/root/web/dist", false, true ; "itself_written")]
    #[test_case("/root/web/src/a.js", true, false ; "beside")]
    fn a_path_in_a_hidden_directory_is_left_out(path: &str, structural: bool, hidden: bool) {
        let layout = Layout {
            hidden: HashSet::from([PathBuf::from("/root/web/dist")]),
            ..Layout::default()
        };
        assert_eq!(
            layout.hides(Path::new(path), structural),
            hidden,
            "{IGNORED_LEAKED}"
        );
    }

    #[test]
    fn a_directory_that_appears_is_watched_without_starting_over() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        let web = root.join(WEB);
        fs::create_dir_all(web.join(DIST)).unwrap();
        fs::write(root.join(".gitignore"), format!("{DIST}\n")).unwrap();
        let git = GitMetadata::default();
        let mut watcher = notify::recommended_watcher(|_: Watched<Event>| {}).unwrap();
        let mut layout = Layout::default();
        layout.absorb(
            survey(root, true, false, &git, &|| false),
            Some(&mut watcher),
        );

        let fresh = web.join(LATER);
        fs::create_dir_all(fresh.join(DIST)).unwrap();
        layout.follow(&mut watcher, &fresh, &git);
        assert!(layout.placed.contains(&fresh), "{NOT_FOLLOWED}");
        assert!(layout.alone.contains(&fresh), "{NOT_FOLLOWED}");
        assert!(
            layout.hidden.contains(&fresh.join(DIST)),
            "{IGNORED_LEAKED}"
        );

        let ignored = root.join(DIST);
        fs::create_dir(&ignored).unwrap();
        layout.follow(&mut watcher, &ignored, &git);
        assert!(!layout.placed.contains(&ignored), "{IGNORED_LEAKED}");
        assert!(
            layout.hides(&ignored.join(SOURCE_FILE), true),
            "{IGNORED_LEAKED}"
        );

        fs::remove_dir_all(&fresh).unwrap();
        layout.follow(&mut watcher, &fresh, &git);
        assert!(!layout.placed.contains(&fresh), "{STILL_WATCHED}");
        assert!(!layout.shown.contains(&fresh), "{STILL_WATCHED}");
    }

    #[test]
    fn an_abandoned_survey_walks_no_further() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join(WEB).join(NESTED)).unwrap();

        let found = survey(root, true, false, &GitMetadata::default(), &|| true);

        assert_eq!(found, Survey::default(), "{KEPT_WALKING}");
    }

    /// The home directory holds far too many directories to walk, and the
    /// files a terminal opens in it sit at its top.
    #[test]
    fn a_top_watch_hears_the_root_alone() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        fs::create_dir(root.join(NESTED)).unwrap();
        let mut watch = Watch::start_with_ignored(root, false, Reach::Top).unwrap();
        let deadline = Instant::now() + DELIVERY_DEADLINE;
        while !watch.is_live() {
            assert!(Instant::now() < deadline, "{NEVER_LIVE}");
            thread::yield_now();
        }

        let nested = root.join(NESTED).join(SOURCE_FILE);
        fs::write(&nested, SOURCE_CONTENT).unwrap();
        let later = root.join(LATER);
        fs::create_dir(&later).unwrap();
        let mut seen = Changes::default();
        let first = root.join(SENTINEL_FILE);
        fs::write(&first, SOURCE_CONTENT).unwrap();
        while !seen.files.contains(&first) {
            assert!(Instant::now() < deadline, "{NOT_DELIVERED}");
            seen.merge(watch.drain());
            thread::sleep(POLL);
        }
        let appeared = later.join(SOURCE_FILE);
        fs::write(&appeared, SOURCE_CONTENT).unwrap();
        let second = root.join(SOURCE_FILE);
        fs::write(&second, SOURCE_CONTENT).unwrap();
        while !seen.files.contains(&second) {
            assert!(Instant::now() < deadline, "{NOT_DELIVERED}");
            seen.merge(watch.drain());
            thread::sleep(POLL);
        }

        assert!(!seen.files.contains(&nested), "{TOP_TOO_DEEP}");
        assert!(!seen.files.contains(&appeared), "{TOP_TOO_DEEP}");
    }

    /// A build rewriting an ignored directory is what kept the panes busy, so
    /// nothing written there may reach them.
    #[test]
    fn a_write_under_an_ignored_directory_is_never_delivered() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        let web = root.join(WEB);
        fs::create_dir_all(web.join(DIST)).unwrap();
        fs::create_dir_all(web.join(SOURCE)).unwrap();
        fs::write(root.join(".gitignore"), format!("{DIST}\n")).unwrap();
        let mut watch = Watch::start(root).unwrap();
        let deadline = Instant::now() + DELIVERY_DEADLINE;
        while !watch.is_live() {
            assert!(Instant::now() < deadline, "{NEVER_LIVE}");
            thread::yield_now();
        }

        let ignored = web.join(DIST).join(SOURCE_FILE);
        fs::write(&ignored, SOURCE_CONTENT).unwrap();
        fs::create_dir(web.join(DIST).join(NESTED)).unwrap();
        let sentinel = web.join(SOURCE).join(SENTINEL_FILE);
        fs::write(&sentinel, SOURCE_CONTENT).unwrap();

        let mut seen = Changes::default();
        while !seen.files.contains(&sentinel) {
            assert!(Instant::now() < deadline, "{NOT_DELIVERED}");
            seen.merge(watch.drain());
            thread::sleep(POLL);
        }
        assert!(
            seen.files
                .iter()
                .all(|path| !path.starts_with(web.join(DIST))),
            "{IGNORED_LEAKED}"
        );
    }

    #[test]
    fn reading_the_tree_never_overflows_the_watch() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        let read = root.join(SOURCE_FILE);
        fs::write(&read, SOURCE_CONTENT).unwrap();
        let mut watch = Watch::start(root).unwrap();
        let deadline = Instant::now() + DELIVERY_DEADLINE;
        while !watch.is_live() {
            assert!(Instant::now() < deadline, "{NEVER_LIVE}");
            thread::yield_now();
        }

        for _ in 0..MAX_PENDING_EVENTS {
            fs::read(&read).unwrap();
        }
        let sentinel = root.join(SENTINEL_FILE);
        fs::write(&sentinel, SOURCE_CONTENT).unwrap();

        let mut seen = Changes::default();
        while !seen.overflow && !seen.files.contains(&sentinel) {
            assert!(Instant::now() < deadline, "{NOT_DELIVERED}");
            seen.merge(watch.drain());
            thread::sleep(POLL);
        }
        assert!(!seen.overflow, "{READS_OVERFLOWED}");
        assert!(!seen.files.contains(&read), "{READS_OVERFLOWED}");
    }

    #[test]
    fn a_quiet_tree_never_starts_the_clock() {
        let start = Instant::now();
        let mut settle = Settle::default();
        settle.absorb(Changes::default(), start);
        assert!(settle.take(start + SETTLE * 2).is_empty(), "{TOO_EAGER}");
    }

    #[test]
    fn without_a_repository_git_paths_are_dropped() {
        let changes = fold(
            [
                event(CONTENT, "/root/.git/index"),
                event(CREATED, "/root/.git/refs/heads/main"),
            ]
            .into_iter(),
            None,
            None,
        );
        assert!(changes.is_empty(), "{GIT_REFRESHED}");
    }

    #[test]
    fn a_write_in_a_host_directory_is_listed_without_disturbing_the_tree() {
        let tmp = TempDir::new().unwrap();
        let file = tmp.path().join(SOURCE_FILE);
        fs::write(&file, SOURCE_CONTENT).unwrap();
        let mut watch = host_watch(&[tmp.path()]);
        fs::write(&file, SOURCE_CONTENT).unwrap();
        let changes = host_change(&mut watch, &file);
        assert!(!changes.structural, "{WRONG_SHAPE}");
        assert!(!changes.git, "{GIT_REFRESHED}");
    }

    #[test_case(false ; "created")]
    #[test_case(true ; "removed")]
    fn an_entry_appearing_or_leaving_a_host_directory_makes_the_tree_stale(remove: bool) {
        let tmp = TempDir::new().unwrap();
        let file = tmp.path().join(SOURCE_FILE);
        if remove {
            fs::write(&file, SOURCE_CONTENT).unwrap();
        }
        let mut watch = host_watch(&[tmp.path()]);
        if remove {
            fs::remove_file(&file).unwrap();
        } else {
            fs::write(&file, SOURCE_CONTENT).unwrap();
        }
        assert!(host_change(&mut watch, &file).structural, "{WRONG_SHAPE}");
    }

    #[test]
    fn a_directory_dropped_from_the_set_is_no_longer_reported() {
        let tmp = TempDir::new().unwrap();
        let kept = tmp.path().join(KEPT);
        let dropped = tmp.path().join(DROPPED);
        fs::create_dir(&kept).unwrap();
        fs::create_dir(&dropped).unwrap();
        let mut watch = host_watch(&[&kept, &dropped]);
        let early = dropped.join(SOURCE_FILE);
        fs::write(&early, SOURCE_CONTENT).unwrap();
        host_change(&mut watch, &early);

        watch.sync(&listed(&[&kept]));
        let late = dropped.join(SENTINEL_FILE);
        fs::write(&late, SOURCE_CONTENT).unwrap();
        let sentinel = kept.join(SENTINEL_FILE);
        fs::write(&sentinel, SOURCE_CONTENT).unwrap();
        assert!(
            !host_change(&mut watch, &sentinel).files.contains(&late),
            "{STILL_WATCHED}"
        );
    }

    #[test]
    fn a_host_directory_is_not_watched_recursively() {
        let tmp = TempDir::new().unwrap();
        let nested = tmp.path().join(NESTED);
        fs::create_dir(&nested).unwrap();
        let mut watch = host_watch(&[tmp.path()]);
        let deep = nested.join(SOURCE_FILE);
        fs::write(&deep, SOURCE_CONTENT).unwrap();
        let sentinel = tmp.path().join(SENTINEL_FILE);
        fs::write(&sentinel, SOURCE_CONTENT).unwrap();
        assert!(
            !host_change(&mut watch, &sentinel).files.contains(&deep),
            "{TOO_DEEP}"
        );
    }

    #[test]
    fn a_directory_missing_at_sync_is_watched_once_it_exists() {
        let tmp = TempDir::new().unwrap();
        let later = tmp.path().join(LATER);
        let mut watch = host_watch(&[&later]);
        fs::create_dir(&later).unwrap();
        watch.sync(&listed(&[&later]));
        let file = later.join(SOURCE_FILE);
        fs::write(&file, SOURCE_CONTENT).unwrap();
        host_change(&mut watch, &file);
    }

    /// The kernel drops a watch along with its directory, so a directory
    /// removed and made again would otherwise fall silent while still listed.
    #[test]
    fn a_recreated_host_directory_is_watched_again() {
        let tmp = TempDir::new().unwrap();
        let nested = tmp.path().join(NESTED);
        fs::create_dir(&nested).unwrap();
        let mut watch = host_watch(&[tmp.path(), &nested]);
        fs::remove_dir(&nested).unwrap();
        host_change(&mut watch, &nested);
        fs::create_dir(&nested).unwrap();
        host_change(&mut watch, &nested);
        let file = nested.join(SOURCE_FILE);
        fs::write(&file, SOURCE_CONTENT).unwrap();
        host_change(&mut watch, &file);
    }

    #[test]
    fn a_repository_outside_the_project_never_refreshes_git() {
        let tmp = TempDir::new().unwrap();
        let repository = tmp.path();
        let mut watch = host_watch(&[repository]);
        gix::init(repository).unwrap();
        let metadata = repository.join(super::GIT_DIR);
        watch.sync(&listed(&[repository, &metadata]));
        fs::write(metadata.join(HEAD), HEAD_CONTENT).unwrap();
        let sentinel = repository.join(SENTINEL_FILE);
        fs::write(&sentinel, SOURCE_CONTENT).unwrap();
        let changes = host_change(&mut watch, &sentinel);
        assert!(!changes.git, "{GIT_REFRESHED}");
        assert!(
            changes
                .files
                .iter()
                .all(|path| !path.starts_with(&metadata)),
            "{GIT_LEAKED}"
        );
    }

    /// A [`DirWatch`] and what its callback hears, `None` for lost events.
    fn dir_watch(dirs: &[&Path]) -> (DirWatch, Receiver<Option<PathBuf>>) {
        let (sender, heard) = flume::unbounded();
        let mut watch = DirWatch::start(move |change| {
            let _ = sender.send(match change {
                Heard::Changed(path) => Some(path.to_path_buf()),
                Heard::Lost => None,
            });
        })
        .unwrap();
        assert!(watch.sync(&listed(dirs)), "{NOT_PLACED}");
        (watch, heard)
    }

    /// Everything heard until `path`, which a single inotify queue keeps in
    /// order, as [`host_change`] does.
    fn heard_until(heard: &Receiver<Option<PathBuf>>, path: &Path) -> Vec<PathBuf> {
        let deadline = Instant::now() + DELIVERY_DEADLINE;
        let mut seen = Vec::new();
        loop {
            let next = heard.recv_deadline(deadline).expect(NOT_DELIVERED);
            let next = next.expect(EVENTS_LOST);
            if next == path {
                return seen;
            }
            seen.push(next);
        }
    }

    #[test]
    fn a_dir_watch_hears_changes_under_git_as_they_happen() {
        let tmp = TempDir::new().unwrap();
        let metadata = tmp.path().join(super::GIT_DIR);
        fs::create_dir(&metadata).unwrap();
        let (_watch, heard) = dir_watch(&[&metadata]);

        let head = metadata.join(HEAD);
        fs::write(&head, HEAD_CONTENT).unwrap();

        heard_until(&heard, &head);
    }

    #[test]
    fn a_dir_watch_is_not_recursive() {
        let tmp = TempDir::new().unwrap();
        let nested = tmp.path().join(NESTED);
        fs::create_dir(&nested).unwrap();
        let (_watch, heard) = dir_watch(&[tmp.path()]);

        let deep = nested.join(SOURCE_FILE);
        fs::write(&deep, SOURCE_CONTENT).unwrap();
        let sentinel = tmp.path().join(SENTINEL_FILE);
        fs::write(&sentinel, SOURCE_CONTENT).unwrap();

        assert!(
            !heard_until(&heard, &sentinel).contains(&deep),
            "{TOO_DEEP}"
        );
    }

    #[test]
    fn a_dir_watch_places_only_what_it_has_not_placed() {
        let tmp = TempDir::new().unwrap();
        let later = tmp.path().join(LATER);
        let (mut watch, heard) = dir_watch(&[tmp.path()]);
        let both = listed(&[tmp.path(), &later]);

        assert!(!watch.sync(&listed(&[tmp.path()])), "{PLACED_AGAIN}");
        assert!(!watch.sync(&both), "{PLACED_MISSING}");
        fs::create_dir(&later).unwrap();
        heard_until(&heard, &later);
        assert!(watch.sync(&both), "{NOT_PLACED}");
        assert!(!watch.sync(&both), "{PLACED_AGAIN}");
        let file = later.join(SOURCE_FILE);
        fs::write(&file, SOURCE_CONTENT).unwrap();
        heard_until(&heard, &file);
    }

    /// The kernel drops a watch along with its directory, so the next sync
    /// places one made again in its place, and says so.
    #[test]
    fn a_recreated_directory_is_placed_again_at_the_next_sync() {
        let tmp = TempDir::new().unwrap();
        let nested = tmp.path().join(NESTED);
        fs::create_dir(&nested).unwrap();
        let dirs = listed(&[tmp.path(), &nested]);
        let (mut watch, heard) = dir_watch(&[tmp.path(), &nested]);

        fs::remove_dir(&nested).unwrap();
        fs::create_dir(&nested).unwrap();
        let sentinel = tmp.path().join(SENTINEL_FILE);
        fs::write(&sentinel, SOURCE_CONTENT).unwrap();
        heard_until(&heard, &sentinel);

        assert!(watch.sync(&dirs), "{NOT_PLACED}");
        let file = nested.join(SOURCE_FILE);
        fs::write(&file, SOURCE_CONTENT).unwrap();
        heard_until(&heard, &file);
    }
}
