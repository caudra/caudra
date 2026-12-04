//! The Source Control pane: what the repository has to say, and the things the
//! workbench can do about it.
//!
//! The pane is a stack of three sections — staged changes, unstaged changes,
//! and the commit graph — each with its own scroll, its own share of the
//! height, and its own fold. One cursor walks all three, so a single set of
//! arrow keys covers the pane the way it covers a single list.
//!
//! Local repositories retain the synchronous workbench semantics. Workspace
//! sessions are populated by the asynchronous structured backend and never
//! inspect the client host repository.

pub use caudra_files::scm::{backend, repo};
pub mod commit;
pub mod conflict;
pub mod diff;
pub mod graph;
pub mod hunk;
pub mod media;
pub(crate) mod reads;
pub(crate) mod remote;
pub(crate) mod syntax_diffs;
pub mod tree;

use std::collections::{HashMap, HashSet};
use std::iter;
use std::mem;
use std::path::Path;

use caudra_files::scm::graph::GraphRow;
use caudra_workspace::{
    ScmChangeKind, ScmRefKind, ScmRepository, ScmRepositoryRevisions, ScmRevision, ScmStatusEntry,
    WorkspacePath,
};

use crate::fs::confined::Root;
use crate::fs::tree::GitMark;
use conflict::Resolver;
use diff::DiffSides;
use graph::{History, Range};
use hunk::ChangeDiff;
use reads::{GRAPH_PAGE, GraphAnswer, ScmReads, SidesAnswer};
use repo::{
    BlobSides, Change, Commit, CommitFiles, CommitPath, Expected, HistoryCommit, HistorySource,
    HunkEdit, HunkError, Ref, RefKind, Repo, Resolution, ResolveError, ScmError, Upstream,
};
use tree::{Dir, Layout, Node, SEPARATOR};

/// The body rows a section asks for before the frame has any say. Eight lists a
/// useful number of files without crowding out the two sections underneath.
pub const DEFAULT_SECTION_ROWS: u16 = 8;
/// An expanded section always keeps one row of body, so collapsing stays the
/// only way to reduce it to its header and a drag cannot squeeze it away.
pub const MIN_SECTION_ROWS: u16 = 1;

const STAGED_TITLE: &str = "STAGED CHANGES";
const UNSTAGED_TITLE: &str = "CHANGES";
const GRAPH_TITLE: &str = "GRAPH";
/// Between a renamed file's name and the path it was moved from.
pub const RENAMED_FROM: &str = " \u{2190} ";
const MAX_WARNINGS: usize = 4;

/// What an expanded commit says when the walk found no blob to list, which is a
/// commit that only moved a reference or changed a mode.
const EMPTY_COMMIT: &str = "no files changed";
/// What an expanded commit says when its walk hit the per-commit cap.
const CUT_SHORT: &str = "more files not listed";
/// What the graph says after the last commit of a shallow clone's history.
const SHALLOW: &str = "history is shallow: older commits were not cloned";
/// How close to the end of the loaded graph the cursor or the scroll gets
/// before the next page is read.
const GRAPH_PREFETCH: usize = 20;
/// How many more pages one step of a graph search reads looking for the next
/// match before it wraps around to the first.
const SEARCH_PAGES: usize = 10;
/// The shortest query also read as the start of a commit id. Fewer hex
/// digits than this name most commits of any history.
const MIN_ID_PREFIX: usize = 4;
const NO_MATCH: &str = "no match";
/// Stands for the match number while the cursor is on none of them.
const OFF_MATCH: &str = "?";
pub const AUTO_SOURCE: &str = "Auto";
pub const ALL_SOURCE: &str = "All";
pub const LOCAL_SOURCE: &str = "Local";
pub const TRACKED_SOURCE: &str = "Local + Upstreams";

/// One band of the pane. The declaration order is the order they are stacked,
/// which is the order [`Section::ALL`] and every layout pass walk them in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Section {
    #[default]
    Staged,
    Unstaged,
    Graph,
}

impl Section {
    pub const ALL: [Self; 3] = [Self::Staged, Self::Unstaged, Self::Graph];
    pub const COUNT: usize = Self::ALL.len();

    pub const fn title(self) -> &'static str {
        match self {
            Self::Staged => STAGED_TITLE,
            Self::Unstaged => UNSTAGED_TITLE,
            Self::Graph => GRAPH_TITLE,
        }
    }

    pub(crate) const fn index(self) -> usize {
        self as usize
    }

    /// Whether the section lists paths that can be staged, which is what tells
    /// the two change sections from the graph without matching twice.
    pub(crate) const fn is_changes(self) -> bool {
        matches!(self, Self::Staged | Self::Unstaged)
    }
}

/// A row of a section's body. Changes, folders and commits are held by index so
/// the pane keeps one copy of each and a row stays [`Copy`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Row {
    Directory(usize),
    Change {
        index: usize,
        depth: usize,
    },
    Commit(usize),
    /// One path an expanded commit touched: where the commit sits in the log,
    /// and where the path sits in what that commit changed.
    CommitFile {
        commit: usize,
        index: usize,
        depth: usize,
    },
    /// One line an expanded commit has to say for itself instead of a path.
    Note(&'static str),
    /// The line under the changes of a status cut short, and how many it listed.
    CutShort(usize),
    /// The incoming or outgoing row of the graph, by its index among the
    /// graph's rows.
    Marker(usize),
    /// One path an expanded incoming or outgoing row covers: the marker's
    /// index among the graph's rows, and where the path sits in its changes.
    RangeFile {
        marker: usize,
        index: usize,
        depth: usize,
    },
}

/// Where the pane's one cursor is. `row` is `None` on the section's header,
/// which is how the keyboard reaches a fold without the header having to live
/// in the scrolling body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Cursor {
    pub section: Section,
    pub row: Option<usize>,
}

/// What a press of the discard key did. Throwing away a worktree change cannot
/// be undone from anywhere, so the first press only arms it and the second
/// carries it out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Discard {
    Nothing,
    Armed(String),
    Done(String),
}

/// Where the cursor was before a rebuild, in the only terms that survive one.
/// Row indices do not on their own: staging a file takes it out of one section
/// and puts it in the other, so the row is only the fallback for a path that
/// has gone from this section entirely.
struct Anchor {
    section: Section,
    row: Option<usize>,
    identity: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SectionState {
    collapsed: bool,
    /// Body rows this section asks for. The frame has the final say, and the
    /// last expanded section flexes to fill whatever is left.
    height: u16,
    scroll: usize,
    follow_pending: bool,
    rows: Vec<Row>,
    dirs: Vec<Dir>,
    /// Paths or commits behind the rows, which is what the header counts. Rows
    /// cannot answer for it: a folded folder hides the files under it.
    count: usize,
}

impl Default for SectionState {
    fn default() -> Self {
        Self {
            collapsed: false,
            height: DEFAULT_SECTION_ROWS,
            scroll: 0,
            follow_pending: false,
            rows: Vec::new(),
            dirs: Vec::new(),
            count: 0,
        }
    }
}

/// What the reader asked of the graph: whose history it walks, and what `/`
/// looked for in it.
struct GraphView {
    source: HistorySource,
    search: Option<GraphSearch>,
}

impl Default for GraphView {
    fn default() -> Self {
        Self {
            source: HistorySource::Auto,
            search: None,
        }
    }
}

struct GraphSearch {
    /// Lowercased, which is how every field it is matched against is read.
    needle: String,
    /// The loaded commits that answer to it, by index into the log.
    matches: Vec<usize>,
    /// The next match looked for in pages still to read.
    seeking: Option<Seeking>,
}

/// A match looked for below the commit `after`, with `pages` more pages left to read for it.
struct Seeking {
    after: Option<usize>,
    pages: usize,
}

#[derive(Default)]
pub struct Scm {
    repo: Option<Repo>,
    workspace_repo: Option<ScmRepository>,
    workspace_status: Vec<ScmStatusEntry>,
    changes: Vec<Change>,
    /// Whether the status listed more changes than `changes` holds.
    changes_cut_short: bool,
    history: History,
    /// The local branches the last read of the graph found, which it can walk instead.
    branches: Vec<String>,
    view: GraphView,
    sections: [SectionState; Section::COUNT],
    cursor: Cursor,
    /// Folders the reader closed, keyed on the repository-relative path. Shared
    /// by both change sections, so a path that is both staged and dirty folds
    /// the same way under each; a folder under a commit is keyed under that
    /// commit's id, so two commits touching the same folder fold apart.
    folded: HashSet<String>,
    /// What every expanded commit changed, by commit id, and every expanded
    /// incoming or outgoing row, by its range's key. A row is in here exactly
    /// while it is open, which makes the map both the answer to "is it
    /// expanded" and the read that answer was built from.
    opened: HashMap<String, CommitFiles>,
    /// Whether the change sections nest their paths under folders. Tree is the
    /// default; flat is the escape hatch for a wide change set.
    flat: bool,
    head: Option<String>,
    error: Option<String>,
    warnings: Vec<String>,
    armed: Option<String>,
    reads: ScmReads,
    /// Whether the pane was opened since the last status landed, which lands
    /// the cursor on the first row.
    opening: bool,
}

impl Scm {
    /// Points the pane at a repository, forgetting whatever it was showing.
    /// Discovery only fails when there is no worktree repository above `root`,
    /// which leaves nothing to act on and nothing to report beyond an empty
    /// pane, so the rest of the workbench carries on unchanged.
    pub fn open(&mut self, root: &Path) {
        let carried = (self.flat, self.sections.clone());
        *self = Self::default();
        self.flat = carried.0;
        self.sections = carried.1;
        for state in &mut self.sections {
            state.scroll = 0;
            state.follow_pending = false;
            state.rows.clear();
            state.dirs.clear();
        }
        if let Ok(repo) = Repo::discover(root) {
            self.repo = Some(repo);
            self.opening = true;
            self.refresh();
        }
    }

    pub fn open_workspace(&mut self) {
        let carried = (self.flat, self.sections.clone());
        *self = Self::default();
        self.flat = carried.0;
        self.sections = carried.1;
        for state in &mut self.sections {
            state.scroll = 0;
            state.follow_pending = false;
            state.rows.clear();
            state.dirs.clear();
        }
        self.error = Some("Loading remote source control…".to_owned());
    }

    pub fn apply_workspace_snapshot(&mut self, snapshot: backend::Snapshot) {
        let previous = self.anchor();
        self.head = Some(snapshot.repository.revisions.head.as_str().to_owned());
        self.workspace_repo = Some(snapshot.repository);
        self.workspace_status = snapshot.status;
        self.warnings = snapshot.warnings;
        self.error = None;
        self.changes = workspace_changes(&self.workspace_status);
        let mut refs: HashMap<ScmRevision, Vec<Ref>> = HashMap::new();
        for reference in snapshot.refs {
            refs.entry(reference.target).or_default().push(Ref {
                kind: ref_kind(reference.kind),
                name: reference.name,
            });
        }
        let entries = snapshot
            .commits
            .into_iter()
            .map(|commit| HistoryCommit {
                refs: refs.remove(&commit.id).unwrap_or_default(),
                boundary: false,
                remote_only: false,
                commit: Commit {
                    id: commit.id.as_str().to_owned(),
                    summary: commit.summary,
                    body: commit.body,
                    author: commit.author_name,
                    email: commit.author_email,
                    committed: commit.committed_unix_seconds,
                    parents: commit
                        .parents
                        .into_iter()
                        .map(|parent| parent.as_str().to_owned())
                        .collect(),
                },
            })
            .collect();
        self.history = History::laid_out(
            entries,
            snapshot.head.as_ref().map(ScmRevision::as_str),
            snapshot.upstream.map(|upstream| Upstream {
                name: upstream.name,
                tip: upstream.tip.map(|tip| tip.as_str().to_owned()),
                ahead: upstream.ahead as usize,
                behind: upstream.behind as usize,
                merge_base: upstream.merge_base.map(|base| base.as_str().to_owned()),
            }),
        );
        self.forget_unlisted();
        self.rebuild(previous);
        if self.cursor.row.is_none() {
            self.select_first_row();
        }
    }

    pub fn fail_workspace_refresh(&mut self, error: impl ToString) {
        let error = error.to_string();
        if self.workspace_repo.is_some() {
            if !self.warnings.contains(&error) {
                if self.warnings.len() == MAX_WARNINGS {
                    self.warnings.remove(0);
                }
                self.warnings.push(error);
            }
        } else {
            self.error = Some(error);
        }
    }

    pub fn clear_workspace_repository(&mut self) {
        self.open_workspace();
        self.error = None;
        for section in &mut self.sections {
            section.count = 0;
        }
    }

    /// Rereads the repository. The log costs a walk, so it is only reread when
    /// the graph is open to show it.
    pub fn refresh(&mut self) {
        self.reread(true);
    }

    /// Rereads the worktree and leaves the log where it is. Nothing a file
    /// write does can move the commit graph, and walking it is the expensive
    /// half of a refresh, so the watcher takes this path unless git itself is
    /// what moved.
    pub fn refresh_worktree(&mut self) {
        self.reread(false);
    }

    /// Asks for the worktree's status, and for the log when `graph` is set,
    /// which the pane keeps showing as they were until they land.
    fn reread(&mut self, graph: bool) {
        let Some(repo) = &self.repo else {
            return;
        };
        self.reads.ask_status(repo);
        self.error = None;
        if graph && !self.sections[Section::Graph.index()].collapsed {
            // As many commits as were showing, so a refresh never takes back
            // the pages the reader scrolled into.
            let count = self.history.len().max(GRAPH_PAGE);
            self.reads.ask_history(repo, &self.view.source, count);
        }
        self.land_status();
        self.land_graph();
    }

    /// Lays out the log or the page asked for last once it landed, and goes
    /// on looking for a search's match in it. Answers whether it had. A read
    /// refused as busy leaves the graph as it was.
    pub fn land_graph(&mut self) -> bool {
        if !self.land_graph_read() {
            return false;
        }
        if self
            .view
            .search
            .as_ref()
            .is_some_and(|search| search.seeking.is_some())
        {
            self.seek();
        }
        true
    }

    fn land_graph_read(&mut self) -> bool {
        let Some(answer) = self.reads.landed_graph() else {
            return false;
        };
        // Read before the lists are replaced: the rows index into them, so a
        // cursor read afterwards would name whatever slid into its slot.
        let previous = self.anchor();
        match answer {
            GraphAnswer::Listed(Ok((history, branches))) => {
                self.history = history;
                if let Some(branches) = branches {
                    self.branches = branches;
                }
                self.forget_unlisted();
            }
            GraphAnswer::Page {
                next,
                page: Ok(page),
            } if self.history.next() == Some(next) => self.history.extend(page),
            GraphAnswer::Page { page: Ok(_), .. }
            | GraphAnswer::Listed(Err(ScmError::Busy))
            | GraphAnswer::Page {
                page: Err(ScmError::Busy),
                ..
            } => return true,
            GraphAnswer::Listed(Err(error)) => {
                self.history = History::default();
                self.forget_unlisted();
                self.error = Some(error.to_string());
            }
            GraphAnswer::Page {
                page: Err(error), ..
            } => self.error = Some(error.to_string()),
        }
        self.rebuild(previous);
        true
    }

    /// Lists the status asked for last once it landed. Answers whether it
    /// had. A status refused as busy leaves the lists as they were.
    pub fn land_status(&mut self) -> bool {
        let Some(answer) = self.reads.landed_status() else {
            return false;
        };
        let previous = self.anchor();
        match answer {
            Ok(read) => {
                self.head = read.head;
                self.changes = read.changes;
                self.changes_cut_short = read.truncated;
            }
            Err(ScmError::Busy) => return false,
            Err(error) => {
                self.changes.clear();
                self.changes_cut_short = false;
                self.error = Some(error.to_string());
            }
        }
        self.rebuild(previous);
        if mem::take(&mut self.opening) {
            // Opening the pane lands on something actionable rather than on a
            // title, so the first key does what it looks like it will.
            self.select_first_row();
            self.follow_cursor();
        }
        true
    }

    /// Whether a read of the repository owes an answer.
    pub fn is_reading(&self) -> bool {
        self.reads.is_pending()
    }

    /// Stops the reads of the repository and drops what they would answer.
    pub(crate) fn cancel_reads(&mut self) {
        self.reads.cancel();
    }

    #[cfg(test)]
    pub(crate) fn reads_mut(&mut self) -> &mut ScmReads {
        &mut self.reads
    }

    /// A commit that has fallen out of the graph has no row to hang its files
    /// off, so its read is dropped rather than kept forever. So is a range
    /// whose ends moved, which no incoming or outgoing row stands for anymore.
    fn forget_unlisted(&mut self) {
        let commits = self.history.commits();
        let ranges: HashSet<String> = (0..self.history.rows().len())
            .filter_map(|row| self.history.range(row))
            .map(|range| range.key())
            .collect();
        self.opened.retain(|key, _| {
            ranges.contains(key) || commits.iter().any(|commit| &commit.id == key)
        });
    }

    /// Reads the next page of a local graph once `reach`, a row the reader can
    /// see or has selected, comes near the end of what is loaded.
    fn extend_graph(&mut self, reach: usize) {
        let state = &self.sections[Section::Graph.index()];
        if state.collapsed || reach.saturating_add(GRAPH_PREFETCH) < state.rows.len() {
            return;
        }
        if self.read_page() {
            self.land_graph();
        }
    }

    /// Asks for the next page of a local graph, unless a read of the graph
    /// owes an answer. Answers whether it asked.
    fn read_page(&mut self) -> bool {
        let (Some(repo), Some(next)) = (&self.repo, self.history.next()) else {
            return false;
        };
        self.reads.ask_page(repo, &self.view.source, next)
    }

    pub fn source(&self) -> &HistorySource {
        &self.view.source
    }

    /// Walks another history, read again from its first page.
    pub fn set_source(&mut self, source: HistorySource) {
        if self.repo.is_none() || self.view.source == source {
            return;
        }
        self.view.source = source;
        self.history = History::default();
        self.stop_graph_reads();
        self.refresh();
    }

    /// Stops the graph's read and the pages a search seeks, so nothing either would answer lands
    /// once the graph closed or walks another history.
    fn stop_graph_reads(&mut self) {
        self.reads.cancel_graph();
        if let Some(search) = &mut self.view.search {
            search.seeking = None;
        }
    }

    /// The local branches the graph can walk on their own, as its last read
    /// found them.
    pub fn branches(&self) -> &[String] {
        &self.branches
    }

    /// Looks for `query` in the loaded commits' messages and authors, and at
    /// the start of their ids, then lands on the first match from the cursor
    /// down. An empty query ends the search.
    pub fn search(&mut self, query: &str) -> bool {
        let needle = query.trim().to_lowercase();
        if needle.is_empty() {
            self.view.search = None;
            return false;
        }
        self.view.search = Some(GraphSearch {
            needle,
            matches: Vec::new(),
            seeking: None,
        });
        self.match_search();
        let after = self
            .cursor_commit()
            .and_then(|commit| commit.checked_sub(1));
        self.land_match(after, true)
    }

    /// Lands on the next match below the cursor, or the previous one above
    /// it, wrapping around at either end.
    pub fn search_step(&mut self, forward: bool) -> bool {
        if self.view.search.is_none() {
            return false;
        }
        self.land_match(self.cursor_commit(), forward)
    }

    pub fn search_query(&self) -> Option<&str> {
        self.view
            .search
            .as_ref()
            .map(|search| search.needle.as_str())
    }

    /// Ends the search. Answers whether there was one.
    pub fn clear_search(&mut self) -> bool {
        self.view.search.take().is_some()
    }

    /// Which match the cursor is on out of how many, or that none matched.
    pub fn search_status(&self) -> Option<String> {
        let matches = &self.view.search.as_ref()?.matches;
        if matches.is_empty() {
            return Some(NO_MATCH.to_owned());
        }
        let at = self
            .cursor_commit()
            .and_then(|commit| matches.iter().position(|found| *found == commit))
            .map_or_else(|| OFF_MATCH.to_owned(), |at| (at + 1).to_string());
        Some(format!("{at} of {}", matches.len()))
    }

    fn matches(&self) -> &[usize] {
        self.view
            .search
            .as_ref()
            .map_or(&[], |search| search.matches.as_slice())
    }

    fn match_search(&mut self) {
        let Some(search) = &mut self.view.search else {
            return;
        };
        let by_id = search.needle.len() >= MIN_ID_PREFIX
            && search.needle.bytes().all(|byte| byte.is_ascii_hexdigit());
        search.matches = self
            .history
            .commits()
            .iter()
            .enumerate()
            .filter(|(_, commit)| answers(commit, &search.needle, by_id))
            .map(|(index, _)| index)
            .collect();
    }

    fn land_match(&mut self, from: Option<usize>, forward: bool) -> bool {
        let found = match forward {
            true => self.next_match(from),
            false => self
                .matches()
                .iter()
                .rev()
                .copied()
                .find(|found| from.is_none_or(|from| *found < from))
                .or_else(|| self.matches().last().copied()),
        };
        found.is_some_and(|commit| self.land_on_commit(commit))
    }

    /// The first match below `after`, else, once up to [`SEARCH_PAGES`] more
    /// pages were read for one, the first match of all. `None` while those
    /// pages are read, which lands on the match once they are.
    fn next_match(&mut self, after: Option<usize>) -> Option<usize> {
        if let Some(found) = match_below(self.matches(), after) {
            return Some(found);
        }
        if let Some(search) = &mut self.view.search {
            search.seeking = Some(Seeking {
                after,
                pages: SEARCH_PAGES,
            });
        }
        self.seek()
    }

    /// Reads pages for the match a search is seeking, as long as each lands
    /// at once, and lands on it, or on the first match of all once the pages
    /// ran out. `None` while a read of the graph owes an answer, which goes
    /// on seeking once it lands.
    fn seek(&mut self) -> Option<usize> {
        loop {
            let search = self.view.search.as_mut()?;
            let seeking = search.seeking.as_mut()?;
            let found = match_below(&search.matches, seeking.after);
            if found.is_none() && seeking.pages > 0 && self.history.next().is_some() {
                if self.reads.is_graph_pending() {
                    return None;
                }
                seeking.pages -= 1;
                self.read_page();
                if !self.land_graph_read() {
                    return None;
                }
                continue;
            }
            search.seeking = None;
            let found = found.or_else(|| search.matches.first().copied())?;
            return self.land_on_commit(found).then_some(found);
        }
    }

    fn land_on_commit(&mut self, commit: usize) -> bool {
        if self.is_collapsed(Section::Graph) {
            self.set_collapsed(Section::Graph, false);
        }
        let Some(row) = self
            .rows(Section::Graph)
            .iter()
            .position(|row| *row == Row::Commit(commit))
        else {
            return false;
        };
        self.cursor = Cursor {
            section: Section::Graph,
            row: Some(row),
        };
        self.follow_cursor();
        true
    }

    /// The commit the graph cursor is on or listed under.
    fn cursor_commit(&self) -> Option<usize> {
        let row = self
            .cursor
            .row
            .filter(|_| self.cursor.section == Section::Graph)?;
        (0..=row)
            .rev()
            .find_map(|candidate| self.commit_at(Section::Graph, candidate))
    }

    pub fn is_repository(&self) -> bool {
        self.repo.is_some() || self.workspace_repo.is_some()
    }

    /// The repository's root, which is not the workbench's root when the
    /// workbench was opened in a subdirectory. Change paths are relative to it.
    pub fn workdir(&self) -> Option<&Path> {
        self.repo.as_ref().map(Repo::workdir)
    }

    pub fn head(&self) -> Option<&str> {
        self.head.as_deref()
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn workspace_repository(&self) -> Option<&ScmRepository> {
        self.workspace_repo.as_ref()
    }

    pub fn revisions(&self) -> Option<&ScmRepositoryRevisions> {
        self.workspace_repo
            .as_ref()
            .map(|repository| &repository.revisions)
    }

    pub fn repository_state(&self) -> Option<String> {
        let revisions = self.revisions()?;
        let warning = if self.warnings().is_empty() {
            ""
        } else {
            "  incomplete"
        };
        Some(format!(
            "repo {}  head {}  index {}  worktree {}{warning}",
            revisions.repository.as_str(),
            revisions.head.as_str(),
            revisions.index.as_str(),
            revisions.worktree.as_str(),
        ))
    }

    pub fn workspace_status(&self) -> &[ScmStatusEntry] {
        &self.workspace_status
    }

    fn warnings(&self) -> &[String] {
        &self.warnings
    }

    pub fn workspace_paths(
        &self,
    ) -> Result<Vec<WorkspacePath>, caudra_workspace::WorkspacePathError> {
        self.scope().into_iter().map(WorkspacePath::new).collect()
    }

    /// Which of `paths` a workspace session can discard: tracked ones with
    /// working tree edits or a conflict.
    pub fn discardable_workspace_paths(
        &self,
        paths: &[String],
    ) -> Result<Vec<WorkspacePath>, caudra_workspace::WorkspacePathError> {
        let selected: HashSet<_> = paths
            .iter()
            .cloned()
            .map(WorkspacePath::new)
            .collect::<Result<_, _>>()?;
        Ok(self
            .workspace_status()
            .iter()
            .filter(|entry| {
                selected.contains(&entry.path)
                    && !entry.untracked
                    && (entry.unstaged.is_some() || entry.conflicted)
            })
            .map(|entry| entry.path.clone())
            .collect())
    }

    pub fn is_flat(&self) -> bool {
        self.flat
    }

    pub fn cursor(&self) -> Cursor {
        self.cursor
    }

    pub fn rows(&self, section: Section) -> &[Row] {
        &self.sections[section.index()].rows
    }

    pub fn dir(&self, section: Section, index: usize) -> Option<&Dir> {
        self.sections[section.index()].dirs.get(index)
    }

    pub fn scroll(&self, section: Section) -> usize {
        self.sections[section.index()].scroll
    }

    pub fn count(&self, section: Section) -> usize {
        self.sections[section.index()].count
    }

    pub fn is_collapsed(&self, section: Section) -> bool {
        self.sections[section.index()].collapsed
    }

    pub fn height(&self, section: Section) -> u16 {
        self.sections[section.index()].height
    }

    pub fn change(&self, index: usize) -> Option<&Change> {
        self.changes.get(index)
    }

    pub fn commit(&self, index: usize) -> Option<&Commit> {
        self.history.commits().get(index)
    }

    /// The graph's commits, newest first. Read by the host to answer for a
    /// `#hash` in the composer, which needs the same history the pane shows.
    pub fn log(&self) -> &[Commit] {
        self.history.commits()
    }

    pub fn history(&self) -> &History {
        &self.history
    }

    pub fn refs(&self, id: &str) -> &[Ref] {
        self.log()
            .iter()
            .position(|commit| commit.id == id)
            .map_or(&[], |index| self.history.refs(index))
    }

    pub fn commit_file(&self, commit: usize, index: usize) -> Option<&CommitPath> {
        let id = &self.commit(commit)?.id;
        self.opened.get(id)?.files.get(index)
    }

    /// What an expanded commit changed, or `None` for one nobody has opened. A
    /// workspace session only has this once the asynchronous walk has landed.
    pub fn commit_files(&self, id: &str) -> Option<&CommitFiles> {
        self.opened.get(id)
    }

    /// Whether a commit is showing what it changed, which is what its row's
    /// fold marker says.
    pub fn is_expanded(&self, commit: usize) -> bool {
        self.commit(commit)
            .is_some_and(|entry| self.opened.contains_key(&entry.id))
    }

    /// One path an expanded incoming or outgoing row covers.
    pub fn range_file(&self, marker: usize, index: usize) -> Option<&CommitPath> {
        let key = self.history.range(marker)?.key();
        self.opened.get(&key)?.files.get(index)
    }

    /// Whether an incoming or outgoing row is showing the paths it covers.
    pub fn is_range_expanded(&self, marker: usize) -> bool {
        self.history
            .range(marker)
            .is_some_and(|range| self.opened.contains_key(&range.key()))
    }

    /// The graph row a body row is listed under: the commit or the incoming
    /// or outgoing row on the row itself, or the nearest above it.
    pub fn owner(&self, row: usize) -> Option<&GraphRow> {
        (0..=row)
            .rev()
            .find_map(|candidate| self.graph_row(self.row_at(Section::Graph, candidate)?))
    }

    /// The graph row a commit or an incoming or outgoing row is drawn on.
    pub fn graph_row(&self, row: Row) -> Option<&GraphRow> {
        match row {
            Row::Commit(commit) => self.history.node(commit),
            Row::Marker(marker) => self.history.rows().get(marker),
            _ => None,
        }
    }

    /// Whether every section has nothing to list, which is when the pane says
    /// so in one line instead of drawing three empty bands.
    pub fn is_empty(&self) -> bool {
        self.sections.iter().all(|state| state.count == 0)
    }

    /// Swaps the change sections between nesting paths under folders and
    /// listing them whole.
    pub fn toggle_flat(&mut self) {
        self.flat = !self.flat;
        let previous = self.anchor();
        self.rebuild(previous);
        self.follow_cursor();
    }

    pub fn set_collapsed(&mut self, section: Section, collapsed: bool) {
        let was_collapsed = self.is_collapsed(section);
        self.sections[section.index()].collapsed = collapsed;
        if collapsed && self.cursor.section == section {
            self.cursor.row = None;
        }
        if collapsed && section == Section::Graph && !was_collapsed {
            self.stop_graph_reads();
        }
        // The log is only walked while the graph is open, so opening it is the
        // moment that walk has to happen.
        if !collapsed && section == Section::Graph && (was_collapsed || self.log().is_empty()) {
            self.refresh();
        }
        self.follow_cursor();
    }

    pub fn toggle_collapsed(&mut self, section: Section) {
        self.set_collapsed(section, !self.is_collapsed(section));
    }

    pub fn set_height(&mut self, section: Section, height: u16) {
        self.sections[section.index()].height = height.max(MIN_SECTION_ROWS);
        self.follow_cursor();
    }

    /// Moves by `delta` cursor stops, counting a section's header as one and
    /// stepping over the body of a folded section.
    pub fn move_cursor(&mut self, delta: isize) {
        let stops = self.stops();
        let Some(last) = stops.len().checked_sub(1) else {
            return;
        };
        let current = stops
            .iter()
            .position(|stop| *stop == self.cursor)
            .unwrap_or_default();
        self.cursor = stops[current.saturating_add_signed(delta).min(last)];
        self.follow_cursor();
        self.extend_under_cursor();
    }

    pub fn select_first(&mut self) {
        self.cursor = self.stops().first().copied().unwrap_or_default();
        self.follow_cursor();
    }

    pub fn select_last(&mut self) {
        self.cursor = self.stops().last().copied().unwrap_or_default();
        self.follow_cursor();
        self.extend_under_cursor();
    }

    fn extend_under_cursor(&mut self) {
        if let Cursor {
            section: Section::Graph,
            row: Some(row),
        } = self.cursor
        {
            self.extend_graph(row);
        }
    }

    /// Puts the cursor on the first row of the first section that has one,
    /// leaving it where it was when every section is empty.
    fn select_first_row(&mut self) {
        if let Some(stop) = self.stops().into_iter().find(|stop| stop.row.is_some()) {
            if self.cursor.section != stop.section {
                self.sections[self.cursor.section.index()].follow_pending = false;
            }
            self.cursor = stop;
        }
    }

    fn follow_cursor(&mut self) {
        for section in Section::ALL {
            self.sections[section.index()].follow_pending = section == self.cursor.section;
        }
    }

    /// Points the cursor at the change for `relative`, opening whatever folder
    /// hides it, so the pane agrees with what the editor is showing. A path the
    /// repository has nothing to say about leaves the cursor where it is rather
    /// than moving it somewhere arbitrary.
    pub fn reveal(&mut self, relative: &str) {
        // A path can be listed on both sides at once, and the cursor may
        // already be on either of them. Moving it to the other one would
        // overrule the reader for no gain, so being on it at all is enough.
        let on_it = self
            .cursor
            .row
            .and_then(|row| self.identity(self.cursor.section, row))
            .is_some_and(|identity| identity == relative);
        if on_it {
            self.follow_cursor();
            return;
        }
        let Some(section) = self.section_of(relative) else {
            return;
        };
        if self.unfold_above(relative) {
            let previous = self.anchor();
            self.rebuild(previous);
        }
        if let Some(row) = self.row_of(section, relative) {
            if self.is_collapsed(section) {
                self.set_collapsed(section, false);
            }
            self.select(section, Some(row));
        }
    }

    /// Which side lists `relative`. The working tree wins when both do: it is
    /// the copy the editor has open.
    fn section_of(&self, relative: &str) -> Option<Section> {
        self.changes
            .iter()
            .filter(|change| change.relative == relative)
            .map(|change| change.staged)
            .min()
            .map(|staged| match staged {
                true => Section::Staged,
                false => Section::Unstaged,
            })
    }

    /// Opens every folder above `relative`, since a path inside a folded one
    /// has no row to put the cursor on. Reports whether anything moved, because
    /// the rows only take account of it after a rebuild.
    fn unfold_above(&mut self, relative: &str) -> bool {
        let mut opened = false;
        let mut at = relative;
        while let Some((parent, _)) = at.rsplit_once('/') {
            opened |= self.folded.remove(parent);
            at = parent;
        }
        opened
    }

    /// Lands the cursor on a stop the pointer named. A row past the end of a
    /// section is ignored rather than clamped: it is empty space under the
    /// list, and clicking nothing should select nothing.
    pub fn select(&mut self, section: Section, row: Option<usize>) {
        let cursor = Cursor { section, row };
        if self.stops().contains(&cursor) {
            self.cursor = cursor;
            self.follow_cursor();
        }
    }

    /// Keeps a section's scroll inside its list, and pulls it far enough to
    /// show the cursor when the cursor is in this section.
    pub fn clamp_scroll(&mut self, section: Section, viewport: usize) {
        let state = &mut self.sections[section.index()];
        if viewport > 0 && !state.collapsed && state.follow_pending {
            if let Some(row) = self.cursor.row.filter(|_| self.cursor.section == section) {
                if row < state.scroll {
                    state.scroll = row;
                } else if row >= state.scroll.saturating_add(viewport) {
                    state.scroll = row - (viewport - 1);
                }
            }
            state.follow_pending = false;
        }
        state.scroll = state.scroll.min(state.rows.len().saturating_sub(viewport));
    }

    pub fn scroll_by(&mut self, section: Section, delta: isize, viewport: usize) {
        let state = &mut self.sections[section.index()];
        state.follow_pending = false;
        let max = state.rows.len().saturating_sub(viewport);
        state.scroll = state.scroll.saturating_add_signed(delta).min(max);
        if section == Section::Graph {
            let bottom = state.scroll + viewport;
            self.extend_graph(bottom);
        }
    }

    pub fn set_scroll(&mut self, section: Section, top: usize, viewport: usize) {
        let state = &mut self.sections[section.index()];
        state.follow_pending = false;
        state.scroll = top.min(state.rows.len().saturating_sub(viewport));
    }

    /// Folds what the cursor is on, or steps out to whatever holds it. This is
    /// what `Left` means in a tree, and it is the only way back to a header
    /// without walking the whole section.
    pub fn fold(&mut self) {
        self.follow_cursor();
        let section = self.cursor.section;
        let Some(row) = self.cursor.row else {
            self.set_collapsed(section, true);
            return;
        };
        if let Some(index) = self.dir_at(section, row)
            && self.dir_expanded(section, index)
        {
            self.fold_dir(section, index, true);
            return;
        }
        if self.fold_row(section, row, true) {
            return;
        }
        self.cursor.row = self.parent_of(section, row);
    }

    /// Unfolds what the cursor is on. Reports whether it had anything to open,
    /// so the caller can fall through to opening a file instead.
    pub fn unfold(&mut self) -> bool {
        self.follow_cursor();
        let section = self.cursor.section;
        let Some(row) = self.cursor.row else {
            let collapsed = self.is_collapsed(section);
            if collapsed {
                self.set_collapsed(section, false);
            }
            return collapsed;
        };
        if let Some(index) = self.dir_at(section, row) {
            if !self.dir_expanded(section, index) {
                self.fold_dir(section, index, false);
            }
            return true;
        }
        self.fold_row(section, row, false) || self.row_expanded(section, row)
    }

    /// Folds or unfolds whatever the cursor is on. Reports whether anything
    /// folded or unfolded, so `Enter` can go on to ask a workspace for what a
    /// commit changed, or open a file.
    pub fn toggle_fold(&mut self) -> bool {
        self.follow_cursor();
        let section = self.cursor.section;
        let Some(row) = self.cursor.row else {
            self.toggle_collapsed(section);
            return true;
        };
        if let Some(index) = self.dir_at(section, row) {
            let expanded = self.dir_expanded(section, index);
            self.fold_dir(section, index, expanded);
            return true;
        }
        let expanded = self.row_expanded(section, row);
        self.fold_row(section, row, expanded)
    }

    pub fn selected_change(&self) -> Option<&Change> {
        match self.row_at(self.cursor.section, self.cursor.row?)? {
            Row::Change { index, .. } => self.changes.get(index),
            _ => None,
        }
    }

    pub fn selected_commit(&self) -> Option<&Commit> {
        self.commit(self.commit_at(self.cursor.section, self.cursor.row?)?)
    }

    /// The range of the incoming or outgoing row under the cursor.
    pub fn selected_range(&self) -> Option<Range> {
        match self.row_at(self.cursor.section, self.cursor.row?)? {
            Row::Marker(marker) => self.history.range(marker),
            _ => None,
        }
    }

    /// Opens what a workspace said a commit, keyed by its id, or a range,
    /// keyed by [`Range::key`], changed.
    pub fn open_workspace_files(&mut self, key: &str, files: CommitFiles) {
        let previous = self.anchor();
        self.opened.insert(key.to_owned(), files);
        self.rebuild(previous);
    }

    /// Stages what the cursor covers, or unstages it when the cursor is in the
    /// staged section: one file, everything under one folder, or the whole
    /// section from its header.
    pub fn stage(&mut self) -> Result<(), ScmError> {
        let section = self.cursor.section;
        if !section.is_changes() {
            return Ok(());
        }
        let paths = self.scope();
        let Some(repo) = &self.repo else {
            return Ok(());
        };
        for relative in &paths {
            match section {
                Section::Staged => repo.unstage(relative)?,
                _ => repo.stage(relative)?,
            }
        }
        if !paths.is_empty() {
            self.refresh();
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn stage_path(&mut self, relative: &str) -> Result<(), ScmError> {
        if let Some(repo) = &self.repo {
            repo.stage(relative)?;
            self.refresh();
        }
        Ok(())
    }

    /// Throws away the worktree's copy of the selected change, restoring it
    /// from the index. A staged change stays staged: this only undoes what has
    /// not been recorded anywhere yet.
    ///
    /// One file, armed by the first call and done by the second. Anything
    /// wider goes through [`Scm::discard_scope`], which the caller has to ask
    /// about first.
    pub fn discard(&mut self) -> Result<Discard, ScmError> {
        let Some(change) = self.selected_change() else {
            return Ok(Discard::Nothing);
        };
        let relative = change.relative.clone();
        let moved_from = change.from.clone().filter(|_| !change.staged);
        if self.armed.as_deref() != Some(relative.as_str()) {
            self.armed = Some(relative.clone());
            return Ok(Discard::Armed(relative));
        }
        self.armed = None;
        if self.workspace_repo.is_some() {
            return Ok(Discard::Done(relative));
        }
        let Some(repo) = &self.repo else {
            return Ok(Discard::Nothing);
        };
        repo.discard(&relative)?;
        if let Some(from) = moved_from {
            repo.discard(&from)?;
        }
        self.refresh();
        Ok(Discard::Done(relative))
    }

    /// Throws away the worktree's copy of `paths`, the [`Self::scope`] a
    /// question showed when it went up.
    ///
    /// No arming here. This is the most destructive thing the pane can do and
    /// a repeated click is not a careful enough way to ask for it, so the
    /// caller raises a dialog and only calls this once it is answered.
    pub fn discard_paths(&mut self, paths: &[String]) -> Result<(), ScmError> {
        self.armed = None;
        let Some(repo) = &self.repo else {
            return Ok(());
        };
        for relative in paths {
            repo.discard(relative)?;
        }
        if !paths.is_empty() {
            self.refresh();
        }
        Ok(())
    }

    /// Whether the cursor is on a folder or a section header of a status cut
    /// short, where staging, unstaging or discarding the group would leave out
    /// the changes the status never listed.
    pub fn refuses_group(&self) -> bool {
        let section = self.cursor.section;
        self.changes_cut_short
            && section.is_changes()
            && !matches!(
                self.cursor.row.and_then(|row| self.row_at(section, row)),
                Some(Row::Change { .. })
            )
    }

    /// How many paths the cursor covers, which is what a question about
    /// throwing them all away has to say out loud before it is answered.
    pub fn scope_len(&self) -> usize {
        self.scope().len()
    }

    /// Cancels an armed discard, which every other key in the pane does.
    pub fn disarm(&mut self) {
        self.armed = None;
    }

    /// Asks for the bytes of both sides of the selected change, which
    /// [`Self::landed_sides`] answers. Answers whether a change is selected.
    pub fn ask_selected_sides(&mut self) -> bool {
        let Some(change) = self.selected_change().cloned() else {
            return false;
        };
        let Some(repo) = &self.repo else {
            return false;
        };
        self.reads.ask_sides(repo, change);
        true
    }

    /// The sides asked for last, once they landed, with the change they
    /// belong to.
    pub fn landed_sides(&mut self) -> Option<SidesAnswer> {
        self.reads.landed_sides()
    }

    /// The selected change when git left it conflicted, read as a merge.
    pub fn selected_conflict(&self) -> Result<Option<(Change, Resolver)>, ResolveError> {
        let Some(change) = self
            .selected_change()
            .filter(|change| change.mark == GitMark::Conflicted)
        else {
            return Ok(None);
        };
        Ok(self
            .conflict(&change.relative)?
            .map(|resolver| (change.clone(), resolver)))
    }

    /// The merge stages of `relative` and the file on disk a resolution
    /// replaces, or `None` once nothing is conflicted there.
    pub fn conflict(&self, relative: &str) -> Result<Option<Resolver>, ResolveError> {
        let Some(repo) = &self.repo else {
            return Ok(None);
        };
        let Some(sides) = repo.conflict_sides(relative)? else {
            return Ok(None);
        };
        let on_disk = repo.working_result(&Root::new(repo.workdir())?, relative)?;
        Ok(Some(Resolver::new(relative.to_owned(), sides, on_disk)))
    }

    /// Writes `resolution` to `relative` and stages it, which ends the
    /// conflict, unless the stages or the file moved since `expected` was read.
    pub fn resolve(
        &mut self,
        relative: &str,
        resolution: &Resolution,
        expected: &Expected,
    ) -> Result<(), ResolveError> {
        let Some(repo) = &self.repo else {
            return Ok(());
        };
        repo.resolve(
            &Root::new(repo.workdir())?,
            relative,
            resolution,
            expected,
            true,
        )?;
        self.refresh();
        Ok(())
    }

    /// The bytes of the two sides of a change in the working tree or the
    /// index, `None` for a side without the file, read as
    /// [`Self::selected_sides`] reads them.
    pub fn change_bytes(
        &self,
        relative: &str,
        from: Option<&str>,
        staged: bool,
    ) -> Result<Option<BlobSides>, ScmError> {
        self.repo
            .as_ref()
            .map(|repo| repo.side_bytes(relative, from, staged))
            .transpose()
    }

    /// The bytes of one path's two sides in a commit, read against its first
    /// parent.
    pub fn commit_file_bytes(
        &self,
        commit: &str,
        file: &CommitPath,
    ) -> Result<Option<BlobSides>, ScmError> {
        self.repo
            .as_ref()
            .map(|repo| repo.commit_bytes(commit, &file.relative, file.from.as_deref()))
            .transpose()
    }

    /// The bytes of one path's two sides at a range's two ends.
    pub fn range_file_bytes(
        &self,
        range: &Range,
        file: &CommitPath,
    ) -> Result<Option<BlobSides>, ScmError> {
        self.repo
            .as_ref()
            .map(|repo| {
                repo.range_sides(
                    &range.base,
                    &range.head,
                    &file.relative,
                    file.from.as_deref(),
                )
            })
            .transpose()
    }

    /// The two sides `diff` compares, read again.
    pub fn change_sides(&self, diff: &ChangeDiff) -> Result<Option<DiffSides>, ScmError> {
        let Some(repo) = &self.repo else {
            return Ok(None);
        };
        let (old, new) = repo.sides(diff.relative(), diff.from(), diff.staged())?;
        Ok(Some(DiffSides { old, new }))
    }

    /// Moves one hunk between `HEAD`, the index and the working tree, unless
    /// either side changed since the diff it was read from.
    pub fn apply_hunk(&mut self, edit: &HunkEdit) -> Result<(), HunkError> {
        let Some(repo) = &self.repo else {
            return Ok(());
        };
        repo.apply_hunk(&Root::new(repo.workdir())?, edit)?;
        self.refresh();
        Ok(())
    }

    /// The path under a commit the cursor is on, and the commit listing it.
    pub fn selected_commit_file(&self) -> Option<(&Commit, &CommitPath)> {
        let Row::CommitFile { commit, index, .. } =
            self.row_at(self.cursor.section, self.cursor.row?)?
        else {
            return None;
        };
        self.commit(commit).zip(self.commit_file(commit, index))
    }

    /// The path under an incoming or outgoing row the cursor is on, and the
    /// range that row stands for.
    pub fn selected_range_file(&self) -> Option<(Range, &CommitPath)> {
        let Row::RangeFile { marker, index, .. } =
            self.row_at(self.cursor.section, self.cursor.row?)?
        else {
            return None;
        };
        self.history
            .range(marker)
            .zip(self.range_file(marker, index))
    }

    /// The repository-relative path of the change, or of the path under a
    /// commit or an incoming or outgoing row, the cursor is on.
    pub fn selected_relative(&self) -> Option<&str> {
        self.selected_change()
            .map(|change| change.relative.as_str())
            .or_else(|| {
                self.selected_commit_file()
                    .map(|(_, file)| file.relative.as_str())
            })
            .or_else(|| {
                self.selected_range_file()
                    .map(|(_, file)| file.relative.as_str())
            })
    }

    /// The two sides of that one path, read against the commit's first parent.
    /// Only this path's blobs are fetched.
    pub fn selected_commit_file_sides(
        &self,
    ) -> Result<Option<(Commit, CommitPath, String, String)>, ScmError> {
        let Some((repo, (commit, file))) = self.repo.as_ref().zip(self.selected_commit_file())
        else {
            return Ok(None);
        };
        let (old, new) = repo.commit_sides(&commit.id, &file.relative, file.from.as_deref())?;
        Ok(Some((commit.clone(), file.clone(), old, new)))
    }

    /// The two sides of one path under an incoming or outgoing row, read at
    /// the range's two ends.
    pub fn selected_range_file_sides(
        &self,
    ) -> Result<Option<(Range, CommitPath, String, String)>, ScmError> {
        let Some((repo, (range, file))) = self.repo.as_ref().zip(self.selected_range_file()) else {
            return Ok(None);
        };
        let (old, new) = repo.range_sides(
            &range.base,
            &range.head,
            &file.relative,
            file.from.as_deref(),
        )?;
        Ok(Some((
            range,
            file.clone(),
            String::from_utf8_lossy(&old.unwrap_or_default()).into_owned(),
            String::from_utf8_lossy(&new.unwrap_or_default()).into_owned(),
        )))
    }

    /// The marks the explorer paints at the end of its rows. A path changed in
    /// both the index and the worktree keeps the worktree's mark, because that
    /// is the one describing the file the tree is showing.
    pub fn marks(&self) -> impl Fn(&Path) -> Option<GitMark> + '_ {
        move |path: &Path| {
            self.changes
                .iter()
                .filter(|change| change.path == path)
                .min_by_key(|change| u8::from(change.staged))
                .map(|change| change.mark)
        }
    }

    pub fn workspace_mark(&self, path: &WorkspacePath) -> Option<GitMark> {
        self.workspace_status
            .iter()
            .filter(|entry| &entry.path == path)
            .map(status_mark)
            .max_by_key(|mark| mark.rank())
    }

    pub fn workspace_folder_mark(&self, path: &WorkspacePath) -> Option<GitMark> {
        self.workspace_status
            .iter()
            .filter(|entry| workspace_path_contains(path, &entry.path))
            .map(status_mark)
            .max_by_key(|mark| mark.rank())
    }

    /// What a closed folder says about everything under it. The loudest mark
    /// wins, so a folder hiding a conflict never reads as merely modified.
    pub fn folder_marks(&self) -> impl Fn(&Path) -> Option<GitMark> + '_ {
        move |path: &Path| {
            self.changes
                .iter()
                .filter(|change| change.path.starts_with(path))
                .max_by_key(|change| change.mark.rank())
                .map(|change| change.mark)
        }
    }

    /// What the host stores between runs, per section and in stacking order.
    pub fn saved(&self) -> (bool, Vec<(u16, bool)>) {
        let sections = self
            .sections
            .iter()
            .map(|state| (state.height, state.collapsed))
            .collect();
        (self.flat, sections)
    }

    /// Puts a stored layout back. The sections are zipped rather than indexed,
    /// so a list written by a build that knew a different number of them keeps
    /// the defaults for whatever it does not name.
    pub fn restore(&mut self, flat: bool, sections: &[(u16, bool)]) {
        self.flat = flat;
        for (state, (height, collapsed)) in self.sections.iter_mut().zip(sections) {
            state.height = (*height).max(MIN_SECTION_ROWS);
            state.collapsed = *collapsed;
        }
        self.follow_cursor();
    }

    /// Every place the cursor can rest, in the order the pane draws them.
    fn stops(&self) -> Vec<Cursor> {
        let mut stops = Vec::new();
        for section in Section::ALL {
            stops.push(Cursor { section, row: None });
            let state = &self.sections[section.index()];
            if state.collapsed {
                continue;
            }
            stops.extend((0..state.rows.len()).map(|row| Cursor {
                section,
                row: Some(row),
            }));
        }
        stops
    }

    /// The repository-relative paths the cursor covers, which is what a staging
    /// key acts on. A rename covers the path it left as well as the one it
    /// made, so the two are staged, unstaged and discarded together.
    pub fn scope(&self) -> Vec<String> {
        let section = self.cursor.section;
        if !section.is_changes() {
            return Vec::new();
        }
        let staged = section == Section::Staged;
        let side = self
            .changes
            .iter()
            .filter(move |change| change.staged == staged);
        let covered: Vec<&Change> = match self.cursor.row.map(|row| self.row_at(section, row)) {
            None => side.collect(),
            Some(Some(Row::Change { index, .. })) => self.changes.get(index).into_iter().collect(),
            Some(Some(Row::Directory(index))) => {
                let Some(dir) = self.dir(section, index) else {
                    return Vec::new();
                };
                let prefix = format!("{}{SEPARATOR}", dir.path);
                side.filter(|change| change.relative.starts_with(&prefix))
                    .collect()
            }
            Some(_) => Vec::new(),
        };
        covered
            .into_iter()
            .flat_map(|change| iter::once(&change.relative).chain(&change.from))
            .cloned()
            .collect()
    }

    fn row_at(&self, section: Section, row: usize) -> Option<Row> {
        self.sections[section.index()].rows.get(row).copied()
    }

    fn dir_at(&self, section: Section, row: usize) -> Option<usize> {
        match self.row_at(section, row)? {
            Row::Directory(index) => Some(index),
            _ => None,
        }
    }

    fn dir_expanded(&self, section: Section, index: usize) -> bool {
        self.dir(section, index).is_some_and(|dir| dir.expanded)
    }

    fn fold_dir(&mut self, section: Section, index: usize, fold: bool) {
        let Some(dir) = self.dir(section, index) else {
            return;
        };
        let path = dir.path.clone();
        match fold {
            true => drop(self.folded.insert(path)),
            false => drop(self.folded.remove(&path)),
        }
        let previous = self.anchor();
        self.rebuild(previous);
    }

    /// What holds the row, which `Left` steps out to: the folder around it, or
    /// the commit or incoming or outgoing row it was listed under. A row at
    /// the top level of a change section has neither, and the header stands
    /// in for it.
    fn parent_of(&self, section: Section, row: usize) -> Option<usize> {
        let depth = match self.row_at(section, row)? {
            Row::Change { depth, .. }
            | Row::CommitFile { depth, .. }
            | Row::RangeFile { depth, .. } => depth,
            Row::Directory(index) => self.dir(section, index)?.depth,
            Row::Note(_) => 1,
            Row::Commit(_) | Row::Marker(_) | Row::CutShort(_) => return None,
        };
        (0..row).rev().find(|candidate| {
            let holds_it = self
                .dir_at(section, *candidate)
                .and_then(|index| self.dir(section, index))
                .is_some_and(|dir| dir.depth < depth);
            holds_it
                || matches!(
                    self.row_at(section, *candidate),
                    Some(Row::Commit(_) | Row::Marker(_))
                )
        })
    }

    fn rebuild(&mut self, previous: Option<Anchor>) {
        self.match_search();
        for section in [Section::Staged, Section::Unstaged] {
            let staged = section == Section::Staged;
            let paths: Vec<(usize, &str)> = self
                .changes
                .iter()
                .enumerate()
                .filter(|(_, change)| change.staged == staged)
                .map(|(index, change)| (index, change.relative.as_str()))
                .collect();
            let layout = Layout {
                flat: self.flat,
                ..Layout::default()
            };
            let (nodes, dirs) = tree::rows(&paths, layout, &self.folded);
            let state = &mut self.sections[section.index()];
            state.count = paths.len();
            state.rows = nodes
                .into_iter()
                .map(|node| match node {
                    Node::Dir(index) => Row::Directory(index),
                    Node::Leaf { index, depth } => Row::Change { index, depth },
                })
                .collect();
            state.dirs = dirs;
        }
        if self.changes_cut_short {
            let last = [Section::Unstaged, Section::Staged]
                .into_iter()
                .find(|section| self.sections[section.index()].count > 0)
                .unwrap_or(Section::Unstaged);
            self.sections[last.index()]
                .rows
                .push(Row::CutShort(self.changes.len()));
        }
        let (rows, dirs) = self.graph_rows();
        let graph = &mut self.sections[Section::Graph.index()];
        graph.count = self.history.len();
        graph.rows = rows;
        graph.dirs = dirs;

        if let Some(anchor) = previous {
            let found = anchor
                .identity
                .as_deref()
                .and_then(|identity| self.row_of(anchor.section, identity));
            self.cursor = Cursor {
                section: anchor.section,
                // A path that left this section leaves the cursor at the row it
                // held, so staging a run of files walks down the list instead
                // of chasing each one into the other section.
                row: found.or(anchor.row),
            };
        }
        self.clamp_cursor();
    }

    /// The graph's body: every commit and incoming or outgoing row, and under
    /// each expanded one the tree of paths it covers. Dir indices are shifted
    /// as the section's one `dirs` list grows, so a folder row still names the
    /// folder the pane holds.
    fn graph_rows(&self) -> (Vec<Row>, Vec<Dir>) {
        let mut rows = Vec::with_capacity(self.history.rows().len());
        let mut dirs = Vec::new();
        let mut commits = self.log().iter().enumerate();
        for (index, row) in self.history.rows().iter().enumerate() {
            if row.id.is_none() {
                rows.push(Row::Marker(index));
                if let Some(key) = self.history.range(index).map(|range| range.key()) {
                    self.list_files(&mut rows, &mut dirs, &key, |file, depth| Row::RangeFile {
                        marker: index,
                        index: file,
                        depth,
                    });
                }
                continue;
            }
            let Some((commit, entry)) = commits.next() else {
                break;
            };
            rows.push(Row::Commit(commit));
            self.list_files(&mut rows, &mut dirs, &entry.id, |index, depth| {
                Row::CommitFile {
                    commit,
                    index,
                    depth,
                }
            });
        }
        if self.history.ends_shallow() {
            rows.push(Row::Note(SHALLOW));
        }
        (rows, dirs)
    }

    /// The tree of paths opened under `key`, if it is open, with `leaf` making
    /// the row of each path from its index and depth.
    fn list_files(
        &self,
        rows: &mut Vec<Row>,
        dirs: &mut Vec<Dir>,
        key: &str,
        leaf: impl Fn(usize, usize) -> Row,
    ) {
        let Some(files) = self.opened.get(key) else {
            return;
        };
        if files.files.is_empty() {
            rows.push(Row::Note(EMPTY_COMMIT));
            return;
        }
        let paths: Vec<(usize, &str)> = files
            .files
            .iter()
            .enumerate()
            .map(|(index, file)| (index, file.relative.as_str()))
            .collect();
        let scope = commit_scope(key);
        let layout = Layout {
            flat: self.flat,
            scope: &scope,
            depth: 1,
        };
        let (nodes, found) = tree::rows(&paths, layout, &self.folded);
        let base = dirs.len();
        rows.extend(nodes.into_iter().map(|node| match node {
            Node::Dir(index) => Row::Directory(index + base),
            Node::Leaf { index, depth } => leaf(index, depth),
        }));
        dirs.extend(found);
        if files.truncated {
            rows.push(Row::Note(CUT_SHORT));
        }
    }

    /// Whether the commit or incoming or outgoing row at `row` is open.
    fn row_expanded(&self, section: Section, row: usize) -> bool {
        match self.row_at(section, row) {
            Some(Row::Commit(commit)) => self.is_expanded(commit),
            Some(Row::Marker(marker)) => self.is_range_expanded(marker),
            _ => false,
        }
    }

    /// Opens or closes the commit or incoming or outgoing row at `row`.
    /// Answers whether the graph changed.
    fn fold_row(&mut self, section: Section, row: usize, fold: bool) -> bool {
        match self.row_at(section, row) {
            Some(Row::Commit(commit)) => self.fold_commit(commit, fold),
            Some(Row::Marker(marker)) => {
                let Some(range) = self.history.range(marker) else {
                    return false;
                };
                self.fold_files(range.key(), fold, |repo, _| {
                    repo.range_files(&range.base, &range.head)
                })
            }
            _ => false,
        }
    }

    fn fold_commit(&mut self, commit: usize, fold: bool) -> bool {
        let Some(id) = self.commit(commit).map(|entry| entry.id.clone()) else {
            return false;
        };
        self.fold_files(id, fold, Repo::commit_files)
    }

    /// Reads what a commit or range changed and opens it under `key`, or
    /// closes one already open. Answers whether the graph changed, which is
    /// what tells `Right` on an open row from `Right` on a closed one.
    fn fold_files(
        &mut self,
        key: String,
        fold: bool,
        read: impl FnOnce(&Repo, &str) -> Result<CommitFiles, ScmError>,
    ) -> bool {
        if self.cursor.section == Section::Graph {
            self.follow_cursor();
        }
        if fold {
            let was_open = self.opened.remove(&key).is_some();
            // The folders under it are gone with it, and leaving their keys
            // behind would fold them again the next time it is opened.
            let scope = commit_scope(&key);
            self.folded.retain(|path| !path.starts_with(&scope));
            if was_open {
                let previous = self.anchor();
                self.rebuild(previous);
            }
            return was_open;
        }
        if self.opened.contains_key(&key) {
            return false;
        }
        let Some(repo) = &self.repo else {
            return false;
        };
        match read(repo, &key) {
            Ok(files) => drop(self.opened.insert(key, files)),
            Err(error) => {
                self.error = Some(error.to_string());
                return false;
            }
        }
        let previous = self.anchor();
        self.rebuild(previous);
        true
    }

    /// Opens a commit by id rather than by row, so the detail tab and the
    /// graph share one read of what it changed.
    pub fn expand_commit(&mut self, id: &str) {
        if let Some(index) = self.log().iter().position(|commit| commit.id == id) {
            self.fold_commit(index, false);
        }
    }

    fn commit_at(&self, section: Section, row: usize) -> Option<usize> {
        match self.row_at(section, row)? {
            Row::Commit(index) => Some(index),
            _ => None,
        }
    }

    /// Puts the cursor on the commit `id` abbreviates, if the graph is showing
    /// it. Reports whether it found one, so a caller can say so rather than
    /// moving the reader somewhere they did not ask to go.
    pub fn reveal_commit(&mut self, id: &str) -> bool {
        let Some(identity) = self
            .log()
            .iter()
            .find(|commit| commit.id.starts_with(id) || id.starts_with(&commit.id))
            .map(|commit| commit.id.clone())
        else {
            return false;
        };
        self.set_collapsed(Section::Graph, false);
        let Some(row) = self.row_of(Section::Graph, &identity) else {
            return false;
        };
        self.cursor = Cursor {
            section: Section::Graph,
            row: Some(row),
        };
        self.follow_cursor();
        true
    }

    fn anchor(&self) -> Option<Anchor> {
        let section = self.cursor.section;
        Some(Anchor {
            section,
            row: self.cursor.row,
            identity: self.cursor.row.and_then(|row| self.identity(section, row)),
        })
    }

    pub(crate) fn identity(&self, section: Section, row: usize) -> Option<String> {
        match self.row_at(section, row)? {
            Row::Change { index, .. } => Some(self.changes.get(index)?.relative.clone()),
            Row::Directory(index) => Some(self.dir(section, index)?.path.clone()),
            Row::Commit(index) => Some(self.commit(index)?.id.clone()),
            Row::CommitFile { commit, index, .. } => {
                let file = self.commit_file(commit, index)?;
                Some(format!(
                    "{}{}",
                    commit_scope(&self.commit(commit)?.id),
                    file.relative
                ))
            }
            Row::RangeFile { marker, index, .. } => {
                let file = self.range_file(marker, index)?;
                Some(format!(
                    "{}{}",
                    commit_scope(&self.history.range(marker)?.key()),
                    file.relative
                ))
            }
            Row::Note(_) | Row::CutShort(_) | Row::Marker(_) => None,
        }
    }

    fn row_of(&self, section: Section, identity: &str) -> Option<usize> {
        (0..self.sections[section.index()].rows.len())
            .find(|row| self.identity(section, *row).as_deref() == Some(identity))
    }

    /// Snaps the cursor back onto a row that exists, so a refresh that emptied
    /// a section leaves it on that section's header rather than past the end.
    fn clamp_cursor(&mut self) {
        let state = &self.sections[self.cursor.section.index()];
        let last = state.rows.len().checked_sub(1);
        self.cursor.row = match (self.cursor.row, state.collapsed) {
            (Some(row), false) => last.map(|last| row.min(last)),
            _ => None,
        };
    }
}

/// The first of `matches` below the commit `after`.
fn match_below(matches: &[usize], after: Option<usize>) -> Option<usize> {
    matches
        .iter()
        .copied()
        .find(|found| after.is_none_or(|after| *found > after))
}

/// Whether `commit` answers to a search for `needle`: in its message or its
/// author's name, whatever the case, or, when `by_id`, at the start of its id.
/// A local log keeps short ids, so a longer hash answers by starting with one.
fn answers(commit: &Commit, needle: &str, by_id: bool) -> bool {
    (by_id && (commit.id.starts_with(needle) || needle.starts_with(commit.id.as_str())))
        || [
            Some(&commit.summary),
            commit.body.as_ref(),
            Some(&commit.author),
        ]
        .into_iter()
        .flatten()
        .any(|field| field.to_lowercase().contains(needle))
}

/// What the graph header and the source menu call a history.
pub fn source_label(source: &HistorySource) -> &str {
    match source {
        HistorySource::Auto => AUTO_SOURCE,
        HistorySource::Local => LOCAL_SOURCE,
        HistorySource::Tracked => TRACKED_SOURCE,
        HistorySource::All { .. } => ALL_SOURCE,
        HistorySource::Ref(name) => name,
    }
}

fn ref_kind(kind: ScmRefKind) -> RefKind {
    match kind {
        ScmRefKind::Head => RefKind::Head,
        ScmRefKind::Branch => RefKind::Branch,
        ScmRefKind::Remote => RefKind::Remote,
        ScmRefKind::Tag => RefKind::Tag,
    }
}

fn workspace_changes(entries: &[ScmStatusEntry]) -> Vec<Change> {
    let mut changes = Vec::new();
    for entry in entries {
        if let Some(kind) = entry.staged {
            changes.push(Change {
                relative: entry.path.to_string(),
                from: None,
                path: entry.path.as_str().into(),
                staged: true,
                mark: change_mark(kind, entry.conflicted, false),
                repository: false,
            });
        }
        if let Some(kind) = entry
            .unstaged
            .or(entry.untracked.then_some(ScmChangeKind::Added))
        {
            changes.push(Change {
                relative: entry.path.to_string(),
                from: None,
                path: entry.path.as_str().into(),
                staged: false,
                mark: change_mark(kind, entry.conflicted, entry.untracked),
                repository: false,
            });
        } else if entry.conflicted {
            changes.push(Change {
                relative: entry.path.to_string(),
                from: None,
                path: entry.path.as_str().into(),
                staged: false,
                mark: GitMark::Conflicted,
                repository: false,
            });
        }
    }
    changes
}

fn status_mark(entry: &ScmStatusEntry) -> GitMark {
    let kind = entry
        .unstaged
        .or(entry.staged)
        .unwrap_or(ScmChangeKind::Modified);
    change_mark(kind, entry.conflicted, entry.untracked)
}

fn change_mark(kind: ScmChangeKind, conflicted: bool, untracked: bool) -> GitMark {
    if conflicted || kind == ScmChangeKind::Unmerged {
        return GitMark::Conflicted;
    }
    if untracked {
        return GitMark::Untracked;
    }
    match kind {
        ScmChangeKind::Added | ScmChangeKind::Copied => GitMark::Added,
        ScmChangeKind::Deleted => GitMark::Deleted,
        ScmChangeKind::Modified
        | ScmChangeKind::Renamed
        | ScmChangeKind::TypeChanged
        | ScmChangeKind::Unmerged => GitMark::Modified,
    }
}

pub(crate) fn workspace_change_mark(kind: ScmChangeKind) -> GitMark {
    change_mark(kind, false, false)
}

fn workspace_path_contains(parent: &WorkspacePath, candidate: &WorkspacePath) -> bool {
    parent.is_root()
        || candidate == parent
        || candidate
            .as_str()
            .strip_prefix(parent.as_str())
            .is_some_and(|suffix| suffix.starts_with('/'))
}

/// What the folders and files under a commit, or under an incoming or
/// outgoing row by its range's key, are keyed under, which keeps the same
/// folder in two commits — and in a change section — three separate folds.
fn commit_scope(id: &str) -> String {
    format!("{id}{SEPARATOR}")
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;

    use gix::actor::SignatureRef;
    use gix::objs::Tree;
    use gix::objs::tree::{Entry, EntryKind};
    use tempfile::TempDir;

    use caudra_files::scm::graph::RowKind;
    use caudra_workspace::{
        ResourceId, ScmChangeKind, ScmCommit, ScmRepository, ScmRepositoryRevisions, ScmRevision,
        ScmStatusEntry, WorkspacePath,
    };
    use test_case::test_case;

    use super::{
        CUT_SHORT, Change, Commit, CommitFiles, CommitPath, Cursor, EMPTY_COMMIT, GRAPH_PAGE,
        GitMark, History, HistoryCommit, HistorySource, MIN_ID_PREFIX, NO_MATCH, Row, SHALLOW, Scm,
        Section, Upstream,
    };
    use crate::scm::reads::ScmReads;

    /// Oldest first. Two answer to [`FIX`], whatever the case.
    const SEARCHED: [&str; 3] = ["alpha fix", "beta", "gamma FIX"];
    const FIX: &str = "fix";
    const NOTHING_LIKE_IT: &str = "zeta";
    const PAGED_MESSAGE: &str = "commit ";
    const TOPIC: &str = "topic";
    const TOPIC_WORK: &str = "topic work";
    const FOUND: &str = "the search did not land on the commit that answers to it";
    const WRONG_STATUS: &str = "the search does not count its matches the way it should";
    const WRONG_SOURCE: &str = "the graph does not walk the history it was asked for";

    const MINE: &str = "mine";
    const THEIRS: &str = "theirs";
    const BASE: &str = "base";
    const UPSTREAM: &str = "origin/main";
    const ORIGIN_REF: &str = "refs/remotes/origin/main";
    const THEIRS_FILE: &str = "theirs.rs";
    const THEIRS_TEXT: &[u8] = b"fn theirs() {}\n";
    const WRONG_RANGE: &str =
        "an incoming or outgoing row does not list the paths its range covers";

    /// More than a page of history, and less than two.
    const PAGED_COMMITS: usize = GRAPH_PAGE + GRAPH_PAGE / 4;
    const WRONG_PAGES: &str = "the graph did not read the pages of history it was walked into";

    const WRONG_STOP: &str = "the cursor is not where walking the pane should have put it";
    const SELECTION_LOST: &str = "the cursor must stay on the change it was on";
    const MARK_WRONG: &str = "the explorer must show the worktree's mark";
    const WRONG_SCOPE: &str = "the staging scope does not cover the paths the cursor names";
    const WRONG_COUNT: &str = "the section counts the wrong number of paths";
    const GRAPH_SHAPE: &str = "the graph does not have the shape its commits describe";
    const NOT_REVEALED: &str = "the cursor must land on the change for the path revealed";
    const CURSOR_MOVED: &str = "the cursor must stay where the reader left it";
    const STALE_LISTED: &str = "the lists must show the newest status that landed";
    const GRAPH_LANDED_EARLY: &str = "the graph must keep what it showed until its walk lands";
    const DROPPED_READ_LANDED: &str =
        "a graph read dropped when the graph closed or changed its history landed";
    const ONE: &str = "one";
    const TWO: &str = "two";
    const NO_MESSAGE: &str = "the commit does not say what its message says";
    const AUTHOR_EMAIL: &str = "author@example.test";
    const COMMITTED: i64 = 1_700_000_000;
    const SCROLL_ROWS: usize = 10;
    const VIEWPORT: usize = 3;
    const MANUAL_TOP: usize = 4;
    const CLAMP_PASSES: usize = 2;
    const WRONG_SCROLL: &str =
        "the section must retain manual scroll unless explicitly followed or bounded";
    const WRONG_FOLLOW: &str =
        "cursor follow must remain pending only until a visible viewport consumes it";

    fn scm_revision(value: &str) -> ScmRevision {
        ScmRevision::new(value).expect("valid revision")
    }

    /// `commits` laid out as a workspace log naming no refs, `HEAD` on the
    /// first.
    fn laid_out(commits: Vec<Commit>) -> History {
        let head = commits.first().map(|commit| commit.id.clone());
        let entries = commits
            .into_iter()
            .map(|commit| HistoryCommit {
                commit,
                refs: Vec::new(),
                boundary: false,
                remote_only: false,
            })
            .collect();
        History::laid_out(entries, head.as_deref(), None)
    }

    #[test]
    fn workspace_snapshot_preserves_both_sides_and_structured_states() {
        let path = WorkspacePath::new("src/both.rs").expect("valid path");
        let renamed = WorkspacePath::new("renamed.rs").expect("valid path");
        let untracked = WorkspacePath::new("new.rs").expect("valid path");
        let revisions = ScmRepositoryRevisions {
            repository: scm_revision("repository-1"),
            head: scm_revision("head-1"),
            index: scm_revision("index-1"),
            worktree: scm_revision("worktree-1"),
        };
        let snapshot = super::backend::Snapshot {
            repository: ScmRepository {
                handle: ResourceId::new("repo-handle").expect("valid handle"),
                resource_id: ResourceId::new("repo-resource").expect("valid resource"),
                root: WorkspacePath::root(),
                identity: scm_revision("repo-identity"),
                revisions: revisions.clone(),
            },
            status: vec![
                ScmStatusEntry {
                    path: path.clone(),
                    staged: Some(ScmChangeKind::Renamed),
                    unstaged: Some(ScmChangeKind::Modified),
                    untracked: false,
                    conflicted: true,
                },
                ScmStatusEntry {
                    path: renamed.clone(),
                    staged: Some(ScmChangeKind::Renamed),
                    unstaged: None,
                    untracked: false,
                    conflicted: false,
                },
                ScmStatusEntry {
                    path: untracked.clone(),
                    staged: None,
                    unstaged: None,
                    untracked: true,
                    conflicted: false,
                },
            ],
            commits: vec![ScmCommit {
                id: scm_revision("commit-1"),
                parents: vec![scm_revision("parent-1")],
                author_name: "Author".to_owned(),
                author_email: "author@example.test".to_owned(),
                committed_unix_seconds: 1,
                summary: "summary".to_owned(),
                body: None,
            }],
            refs: Vec::new(),
            head: Some(scm_revision("commit-1")),
            upstream: None,
            warnings: vec!["Remote status is incomplete".to_owned()],
        };
        let mut scm = Scm::default();

        scm.open_workspace();
        scm.apply_workspace_snapshot(snapshot);

        assert_eq!(scm.count(Section::Staged), 2, "{WRONG_COUNT}");
        assert_eq!(scm.count(Section::Unstaged), 2, "{WRONG_COUNT}");
        assert_eq!(scm.count(Section::Graph), 1, "{WRONG_COUNT}");
        assert_eq!(
            scm.workspace_status()[0].staged,
            Some(ScmChangeKind::Renamed)
        );
        assert!(scm.workspace_status()[0].conflicted);
        assert_eq!(scm.workspace_mark(&untracked), Some(GitMark::Untracked));
        assert_eq!(scm.revisions(), Some(&revisions));
        assert!(
            scm.repository_state()
                .expect("repository state")
                .contains("incomplete")
        );
    }

    /// A workspace log page and nothing else, which is all the message tests
    /// need: the body only ever arrives with the log.
    fn commit_snapshot(commits: Vec<ScmCommit>) -> super::backend::Snapshot {
        super::backend::Snapshot {
            repository: ScmRepository {
                handle: ResourceId::new("repo-handle").expect("valid handle"),
                resource_id: ResourceId::new("repo-resource").expect("valid resource"),
                root: WorkspacePath::root(),
                identity: scm_revision("repo-identity"),
                revisions: ScmRepositoryRevisions {
                    repository: scm_revision("repository-1"),
                    head: scm_revision("head-1"),
                    index: scm_revision("index-1"),
                    worktree: scm_revision("worktree-1"),
                },
            },
            status: Vec::new(),
            head: commits.first().map(|commit| commit.id.clone()),
            commits,
            refs: Vec::new(),
            upstream: None,
            warnings: Vec::new(),
        }
    }

    /// The workspace protocol has no read that returns one commit, so a body
    /// dropped here is one no later request can recover.
    #[test]
    fn a_workspace_snapshot_keeps_the_whole_message_and_who_wrote_it() {
        let mut scm = Scm::default();
        scm.open_workspace();

        scm.apply_workspace_snapshot(commit_snapshot(vec![ScmCommit {
            id: scm_revision("commit-1"),
            parents: vec![scm_revision("parent-1")],
            author_name: "Author".to_owned(),
            author_email: AUTHOR_EMAIL.to_owned(),
            committed_unix_seconds: COMMITTED,
            summary: ONE.to_owned(),
            body: Some(TWO.to_owned()),
        }]));

        let commit = scm.commit(0).expect("the commit");
        assert_eq!(commit.summary, ONE, "{NO_MESSAGE}");
        assert_eq!(commit.body.as_deref(), Some(TWO), "{NO_MESSAGE}");
        assert_eq!(commit.email, AUTHOR_EMAIL, "{NO_MESSAGE}");
        assert_eq!(commit.committed, COMMITTED, "{NO_MESSAGE}");
    }

    fn change(relative: &str, staged: bool, mark: GitMark) -> Change {
        Change {
            path: PathBuf::from("/repo").join(relative),
            relative: relative.to_owned(),
            from: None,
            staged,
            mark,
            repository: false,
        }
    }

    fn pane(changes: Vec<Change>) -> Scm {
        let mut scm = Scm {
            changes,
            flat: true,
            ..Scm::default()
        };
        scm.rebuild(None);
        scm
    }

    fn nested() -> Scm {
        let mut scm = pane(vec![
            change("src/a.rs", false, GitMark::Modified),
            change("src/b.rs", false, GitMark::Modified),
            change("top.rs", false, GitMark::Modified),
        ]);
        scm.flat = false;
        scm.rebuild(None);
        scm
    }

    #[test]
    fn each_section_counts_only_its_own_side() {
        let scm = pane(vec![
            change("staged.rs", true, GitMark::Added),
            change("dirty.rs", false, GitMark::Modified),
            change("other.rs", false, GitMark::Modified),
        ]);

        assert_eq!(scm.count(Section::Staged), 1, "{WRONG_COUNT}");
        assert_eq!(scm.count(Section::Unstaged), 2, "{WRONG_COUNT}");
        assert_eq!(scm.count(Section::Graph), 0, "{WRONG_COUNT}");
    }

    #[test]
    fn the_cursor_starts_on_the_first_header() {
        let scm = pane(vec![change("dirty.rs", false, GitMark::Modified)]);
        assert_eq!(scm.cursor(), Cursor::default(), "{WRONG_STOP}");
    }

    #[test]
    fn walking_down_crosses_from_one_section_into_the_next() {
        let mut scm = pane(vec![change("staged.rs", true, GitMark::Added)]);

        scm.move_cursor(1);
        assert_eq!(
            scm.cursor(),
            Cursor {
                section: Section::Staged,
                row: Some(0)
            },
            "{WRONG_STOP}"
        );

        scm.move_cursor(1);
        assert_eq!(
            scm.cursor(),
            Cursor {
                section: Section::Unstaged,
                row: None
            },
            "{WRONG_STOP}"
        );
    }

    #[test]
    fn a_folded_section_offers_its_header_and_nothing_else() {
        let mut scm = pane(vec![change("staged.rs", true, GitMark::Added)]);
        scm.set_collapsed(Section::Staged, true);

        scm.move_cursor(1);

        assert_eq!(
            scm.cursor(),
            Cursor {
                section: Section::Unstaged,
                row: None
            },
            "{WRONG_STOP}"
        );
    }

    #[test]
    fn walking_past_the_end_stops_on_the_last_stop() {
        let mut scm = pane(vec![change("dirty.rs", false, GitMark::Modified)]);
        scm.move_cursor(50);
        assert_eq!(
            scm.cursor(),
            Cursor {
                section: Section::Graph,
                row: None
            },
            "{WRONG_STOP}"
        );
    }

    #[test]
    fn a_click_past_the_end_of_a_section_selects_nothing() {
        let mut scm = pane(vec![change("dirty.rs", false, GitMark::Modified)]);
        let before = scm.cursor();

        scm.select(Section::Unstaged, Some(9));

        assert_eq!(scm.cursor(), before, "{WRONG_STOP}");
    }

    #[test]
    fn a_rebuild_keeps_the_cursor_on_the_change_it_was_on() {
        let mut scm = pane(vec![
            change("a.rs", false, GitMark::Modified),
            change("b.rs", false, GitMark::Modified),
        ]);
        scm.select(Section::Unstaged, Some(1));

        let previous = scm.anchor();
        scm.changes
            .insert(0, change("new.rs", false, GitMark::Added));
        scm.rebuild(previous);

        assert_eq!(
            scm.selected_change().map(|change| change.relative.as_str()),
            Some("b.rs"),
            "{SELECTION_LOST}"
        );
    }

    #[test]
    fn staging_a_change_leaves_the_cursor_in_the_section_it_was_in() {
        let mut scm = pane(vec![
            change("a.rs", false, GitMark::Modified),
            change("b.rs", false, GitMark::Modified),
        ]);
        scm.select(Section::Unstaged, Some(1));

        // What staging does to the lists, without a repository to do it with.
        let previous = scm.anchor();
        scm.changes[1].staged = true;
        scm.rebuild(previous);

        // Staying put is what lets a run of presses stage a run of files,
        // rather than chasing each one up into the staged section.
        assert_eq!(scm.cursor().section, Section::Unstaged, "{SELECTION_LOST}");
        assert_eq!(
            scm.selected_change().map(|change| change.relative.as_str()),
            Some("a.rs"),
            "{SELECTION_LOST}"
        );
    }

    #[test]
    fn a_refresh_that_emptied_the_section_leaves_the_cursor_on_its_header() {
        let mut scm = pane(vec![change("a.rs", false, GitMark::Modified)]);
        scm.select(Section::Unstaged, Some(0));

        scm.changes.clear();
        scm.rebuild(None);

        assert_eq!(scm.cursor().row, None, "{WRONG_STOP}");
    }

    #[test_case(Section::Staged ; "staged")]
    #[test_case(Section::Unstaged ; "unstaged")]
    fn a_header_covers_every_path_on_its_own_side(section: Section) {
        let mut scm = pane(vec![
            change("staged.rs", true, GitMark::Added),
            change("dirty.rs", false, GitMark::Modified),
        ]);
        scm.select(section, None);

        let expected = match section {
            Section::Staged => vec!["staged.rs"],
            _ => vec!["dirty.rs"],
        };
        assert_eq!(scm.scope(), expected, "{WRONG_SCOPE}");
    }

    #[test]
    fn a_folder_covers_the_paths_under_it_and_no_others() {
        let mut scm = nested();
        scm.select(Section::Unstaged, Some(0));

        assert!(
            matches!(scm.rows(Section::Unstaged)[0], Row::Directory(_)),
            "{WRONG_SCOPE}"
        );
        assert_eq!(scm.scope(), vec!["src/a.rs", "src/b.rs"], "{WRONG_SCOPE}");
    }

    #[test]
    fn a_file_covers_only_itself() {
        let mut scm = nested();
        scm.select(Section::Unstaged, Some(1));
        assert_eq!(scm.scope(), vec!["src/a.rs"], "{WRONG_SCOPE}");
    }

    #[test]
    fn the_graph_has_nothing_to_stage() {
        let mut scm = pane(vec![change("dirty.rs", false, GitMark::Modified)]);
        scm.select(Section::Graph, None);
        assert!(scm.scope().is_empty(), "{WRONG_SCOPE}");
    }

    #[test]
    fn revealing_a_path_lands_the_cursor_on_its_change() {
        let mut scm = nested();
        scm.select(Section::Unstaged, Some(3));

        scm.reveal("src/b.rs");

        assert_eq!(
            scm.identity(Section::Unstaged, scm.cursor().row.unwrap())
                .as_deref(),
            Some("src/b.rs"),
            "{NOT_REVEALED}"
        );
    }

    /// A path inside a folded folder has no row at all, so revealing it has to
    /// open the folder before it has anything to land on.
    #[test]
    fn revealing_a_path_opens_the_folder_hiding_it() {
        let mut scm = nested();
        scm.select(Section::Unstaged, Some(0));
        scm.fold();
        assert_eq!(scm.rows(Section::Unstaged).len(), 2, "{WRONG_STOP}");

        scm.reveal("src/a.rs");

        assert_eq!(
            scm.identity(Section::Unstaged, scm.cursor().row.unwrap())
                .as_deref(),
            Some("src/a.rs"),
            "{NOT_REVEALED}"
        );
    }

    #[test]
    fn revealing_a_path_the_repository_does_not_list_leaves_the_cursor_alone() {
        let mut scm = nested();
        scm.select(Section::Unstaged, Some(1));
        let before = scm.cursor();

        scm.reveal("untouched.rs");

        assert_eq!(scm.cursor(), before, "{CURSOR_MOVED}");
    }

    /// The working tree wins when a path is on both sides, but only when the
    /// cursor is not already on the staged row the reader chose.
    #[test]
    fn revealing_a_path_the_cursor_is_already_on_does_not_cross_sides() {
        let mut scm = pane(vec![
            change("both.rs", true, GitMark::Added),
            change("both.rs", false, GitMark::Modified),
        ]);
        scm.select(Section::Staged, Some(0));
        let before = scm.cursor();

        scm.reveal("both.rs");

        assert_eq!(scm.cursor(), before, "{CURSOR_MOVED}");
    }

    #[test]
    fn folding_a_folder_hides_its_files_and_keeps_the_cursor_on_it() {
        let mut scm = nested();
        scm.select(Section::Unstaged, Some(0));

        scm.fold();

        assert_eq!(scm.rows(Section::Unstaged).len(), 2, "{WRONG_STOP}");
        assert_eq!(scm.cursor().row, Some(0), "{WRONG_STOP}");
    }

    #[test]
    fn folding_a_file_steps_out_to_the_folder_holding_it() {
        let mut scm = nested();
        scm.select(Section::Unstaged, Some(1));

        scm.fold();

        assert_eq!(scm.cursor().row, Some(0), "{WRONG_STOP}");
    }

    #[test]
    fn folding_a_top_level_file_steps_out_to_the_header() {
        let mut scm = nested();
        scm.select(Section::Unstaged, Some(3));

        scm.fold();

        assert_eq!(scm.cursor().row, None, "{WRONG_STOP}");
    }

    #[test]
    fn folding_a_header_collapses_the_section() {
        let mut scm = pane(vec![change("a.rs", false, GitMark::Modified)]);
        scm.select(Section::Unstaged, None);

        scm.fold();

        assert!(scm.is_collapsed(Section::Unstaged), "{WRONG_STOP}");
    }

    #[test]
    fn switching_to_flat_drops_the_folders() {
        let mut scm = nested();
        assert!(
            matches!(scm.rows(Section::Unstaged)[0], Row::Directory(_)),
            "{WRONG_SHAPE_TREE}"
        );

        scm.toggle_flat();

        assert!(
            scm.rows(Section::Unstaged)
                .iter()
                .all(|row| matches!(row, Row::Change { .. })),
            "{WRONG_SHAPE_TREE}"
        );
    }

    const WRONG_SHAPE_TREE: &str = "the change section is not in the mode it was switched to";

    #[test]
    fn a_stored_layout_shorter_than_the_pane_keeps_the_rest_of_the_defaults() {
        let mut scm = Scm::default();
        let before = scm.height(Section::Graph);

        scm.restore(true, &[(3, true)]);

        assert_eq!(scm.height(Section::Staged), 3, "{WRONG_COUNT}");
        assert!(scm.is_collapsed(Section::Staged), "{WRONG_COUNT}");
        assert_eq!(scm.height(Section::Graph), before, "{WRONG_COUNT}");
        assert!(scm.is_flat(), "{WRONG_COUNT}");
    }

    #[test]
    fn a_stored_height_below_the_floor_is_lifted_to_it() {
        let mut scm = Scm::default();
        scm.restore(false, &[(0, false)]);
        assert_eq!(scm.height(Section::Staged), super::MIN_SECTION_ROWS);
    }

    #[test]
    fn the_scroll_follows_the_cursor_into_the_section_it_is_in() {
        let mut scm = pane(
            (0..10)
                .map(|n| change(&format!("f{n}.rs"), false, GitMark::Modified))
                .collect(),
        );
        scm.select(Section::Unstaged, Some(9));

        scm.clamp_scroll(Section::Unstaged, 4);

        assert_eq!(scm.scroll(Section::Unstaged), 6, "{WRONG_STOP}");
    }

    #[test]
    fn the_scroll_of_another_section_is_left_alone_by_the_cursor() {
        let mut scm = pane(
            (0..10)
                .map(|n| change(&format!("f{n}.rs"), true, GitMark::Added))
                .collect(),
        );
        scm.select(Section::Staged, Some(9));

        scm.clamp_scroll(Section::Unstaged, 4);

        assert_eq!(scm.scroll(Section::Unstaged), 0, "{WRONG_STOP}");
    }

    fn scrollable() -> Scm {
        let mut scm = pane(
            [false, true]
                .into_iter()
                .flat_map(|staged| {
                    (0..SCROLL_ROWS)
                        .map(move |n| change(&format!("f{n}.rs"), staged, GitMark::Modified))
                })
                .collect(),
        );
        scm.history = laid_out((0..SCROLL_ROWS).map(|n| commit(&format!("f{n}"))).collect());
        scm.rebuild(None);
        scm
    }

    #[test_case(Section::Staged; "staged")]
    #[test_case(Section::Unstaged; "unstaged")]
    #[test_case(Section::Graph; "graph")]
    fn manual_scroll_cancels_follow_and_survives_repeated_clamps(section: Section) {
        let mut scm = scrollable();
        scm.select(section, Some(0));
        scm.scroll_by(section, MANUAL_TOP as isize, VIEWPORT);
        for _ in 0..CLAMP_PASSES {
            scm.clamp_scroll(section, VIEWPORT);
            assert_eq!(scm.scroll(section), MANUAL_TOP, "{WRONG_SCROLL}");
        }
        scm.select(section, Some(SCROLL_ROWS - 1));
        scm.set_scroll(section, 0, VIEWPORT);
        for _ in 0..CLAMP_PASSES {
            scm.clamp_scroll(section, VIEWPORT);
            assert_eq!(scm.scroll(section), 0, "{WRONG_SCROLL}");
        }
        assert!(
            !scm.sections[section.index()].follow_pending,
            "{WRONG_FOLLOW}"
        );
    }

    #[test_case(Section::Staged, Some(0), 1, Some(1), 1; "upward_follow")]
    #[test_case(Section::Graph, Some(8), 1, Some(9), 7; "downward_follow")]
    #[test_case(Section::Graph, Some(9), 1, Some(9), 7; "last_row_boundary")]
    #[test_case(Section::Staged, None, -1, None, MANUAL_TOP; "first_header_boundary")]
    fn explicit_movement_follows_even_at_boundaries(
        section: Section,
        row: Option<usize>,
        delta: isize,
        expected_row: Option<usize>,
        expected_scroll: usize,
    ) {
        let mut scm = scrollable();
        scm.select(section, row);
        scm.set_scroll(section, MANUAL_TOP, VIEWPORT);
        scm.move_cursor(delta);
        scm.clamp_scroll(section, VIEWPORT);
        assert_eq!(
            scm.cursor(),
            Cursor {
                section,
                row: expected_row
            },
            "{WRONG_STOP}"
        );
        assert_eq!(scm.scroll(section), expected_scroll, "{WRONG_SCROLL}");
        assert!(
            !scm.sections[section.index()].follow_pending,
            "{WRONG_FOLLOW}"
        );
    }

    #[test_case(Scm::select_first, Section::Staged, None, MANUAL_TOP; "first_header")]
    #[test_case(Scm::select_last, Section::Graph, Some(SCROLL_ROWS - 1), SCROLL_ROWS - VIEWPORT; "last_row")]
    fn endpoint_selection_requests_follow_even_when_already_selected(
        navigate: fn(&mut Scm),
        section: Section,
        row: Option<usize>,
        expected_scroll: usize,
    ) {
        let mut scm = scrollable();
        for _ in 0..CLAMP_PASSES {
            scm.set_scroll(section, MANUAL_TOP, VIEWPORT);
            navigate(&mut scm);
            assert_eq!(scm.cursor(), Cursor { section, row }, "{WRONG_STOP}");
            assert!(
                scm.sections[section.index()].follow_pending,
                "{WRONG_FOLLOW}"
            );
            scm.clamp_scroll(section, VIEWPORT);
            assert_eq!(scm.scroll(section), expected_scroll, "{WRONG_SCROLL}");
        }
    }

    #[test_case(Section::Staged, false; "already_selected_staged")]
    #[test_case(Section::Unstaged, false; "already_selected_unstaged")]
    #[test_case(Section::Graph, false; "already_selected_commit")]
    #[test_case(Section::Unstaged, true; "collapsed_changes")]
    #[test_case(Section::Graph, true; "collapsed_graph")]
    fn explicit_reveal_follows_and_opens_the_target(section: Section, collapsed: bool) {
        let mut scm = scrollable();
        scm.select(section, Some(0));
        scm.set_scroll(section, MANUAL_TOP, VIEWPORT);
        if collapsed {
            scm.set_collapsed(section, true);
        }
        if section == Section::Graph {
            assert!(scm.reveal_commit("f0"), "{NOT_REVEALED}");
        } else {
            scm.reveal("f0.rs");
        }
        scm.clamp_scroll(section, VIEWPORT);
        assert_eq!(
            scm.cursor(),
            Cursor {
                section,
                row: Some(0)
            },
            "{NOT_REVEALED}"
        );
        assert!(!scm.is_collapsed(section), "{NOT_REVEALED}");
        assert_eq!(scm.scroll(section), 0, "{WRONG_SCROLL}");
    }

    #[test_case(Section::Staged; "staged")]
    #[test_case(Section::Unstaged; "unstaged")]
    #[test_case(Section::Graph; "graph")]
    fn zero_viewport_defers_follow_without_resetting_scroll(section: Section) {
        let mut scm = scrollable();
        scm.set_scroll(section, MANUAL_TOP, VIEWPORT);
        scm.select(section, Some(SCROLL_ROWS - 1));
        scm.clamp_scroll(section, 0);
        assert_eq!(scm.scroll(section), MANUAL_TOP, "{WRONG_SCROLL}");
        assert!(
            scm.sections[section.index()].follow_pending,
            "{WRONG_FOLLOW}"
        );
        scm.clamp_scroll(section, VIEWPORT);
        assert_eq!(
            scm.scroll(section),
            SCROLL_ROWS - VIEWPORT,
            "{WRONG_SCROLL}"
        );
        assert!(
            !scm.sections[section.index()].follow_pending,
            "{WRONG_FOLLOW}"
        );
        scm.clamp_scroll(section, 1);
        assert_eq!(
            scm.scroll(section),
            SCROLL_ROWS - VIEWPORT,
            "{WRONG_SCROLL}"
        );
    }

    #[test_case(0; "hidden")]
    #[test_case(VIEWPORT; "visible")]
    fn collapsed_sections_keep_pending_follow_until_expanded(viewport: usize) {
        let mut scm = scrollable();
        let section = Section::Unstaged;
        scm.select(section, Some(0));
        scm.set_scroll(section, MANUAL_TOP, VIEWPORT);
        scm.set_collapsed(section, true);
        scm.clamp_scroll(section, viewport);
        assert_eq!(scm.scroll(section), MANUAL_TOP, "{WRONG_SCROLL}");
        assert!(
            scm.sections[section.index()].follow_pending,
            "{WRONG_FOLLOW}"
        );
        scm.unfold();
        scm.clamp_scroll(section, VIEWPORT);
        assert_eq!(scm.scroll(section), MANUAL_TOP, "{WRONG_SCROLL}");
        assert!(
            !scm.sections[section.index()].follow_pending,
            "{WRONG_FOLLOW}"
        );
    }

    #[test]
    fn section_switches_discard_old_follow_without_touching_other_scroll_positions() {
        let mut scm = scrollable();
        for section in Section::ALL {
            scm.set_scroll(section, MANUAL_TOP + section.index(), VIEWPORT);
        }
        scm.select(Section::Staged, Some(0));
        scm.select(Section::Graph, Some(SCROLL_ROWS - 1));
        scm.scroll_by(Section::Unstaged, 1, VIEWPORT);
        for section in Section::ALL {
            scm.clamp_scroll(section, VIEWPORT);
        }
        assert_eq!(scm.scroll(Section::Staged), MANUAL_TOP, "{WRONG_SCROLL}");
        assert_eq!(
            scm.scroll(Section::Unstaged),
            MANUAL_TOP + 2,
            "{WRONG_SCROLL}"
        );
        assert_eq!(
            scm.scroll(Section::Graph),
            SCROLL_ROWS - VIEWPORT,
            "{WRONG_SCROLL}"
        );
        assert!(
            scm.sections.iter().all(|state| !state.follow_pending),
            "{WRONG_FOLLOW}"
        );
    }

    #[test_case(SCROLL_ROWS, VIEWPORT; "unchanged")]
    #[test_case(5, VIEWPORT; "shorter_list")]
    #[test_case(0, VIEWPORT; "empty_list")]
    #[test_case(SCROLL_ROWS, SCROLL_ROWS; "larger_viewport")]
    #[test_case(2, 0; "hidden_shorter_list")]
    fn passive_rebuilds_only_bound_manual_scroll(rows: usize, viewport: usize) {
        let mut scm = scrollable();
        scm.select(Section::Unstaged, Some(0));
        for section in Section::ALL {
            scm.set_scroll(section, MANUAL_TOP, VIEWPORT);
        }
        let previous = scm.anchor();
        scm.changes
            .retain(|change| (0..rows).any(|n| change.relative == format!("f{n}.rs")));
        scm.history = laid_out(scm.log()[..rows].to_vec());
        scm.rebuild(previous);
        for section in Section::ALL {
            scm.clamp_scroll(section, viewport);
            assert_eq!(
                scm.scroll(section),
                MANUAL_TOP.min(rows.saturating_sub(viewport)),
                "{WRONG_SCROLL}"
            );
            assert!(
                !scm.sections[section.index()].follow_pending,
                "{WRONG_FOLLOW}"
            );
        }
    }

    #[test_case(Some(0); "selected_row")]
    #[test_case(None; "selected_header")]
    fn workspace_refresh_keeps_manual_scroll_even_when_selecting_a_first_row(row: Option<usize>) {
        let mut scm = scrollable();
        let mut snapshot = commit_snapshot(
            scm.log()
                .iter()
                .map(|commit| ScmCommit {
                    id: scm_revision(&commit.id),
                    parents: Vec::new(),
                    author_name: commit.author.clone(),
                    author_email: commit.email.clone(),
                    committed_unix_seconds: commit.committed,
                    summary: commit.summary.clone(),
                    body: commit.body.clone(),
                })
                .collect(),
        );
        snapshot.status = (0..SCROLL_ROWS)
            .map(|n| ScmStatusEntry {
                path: WorkspacePath::new(format!("f{n}.rs")).expect("valid path"),
                staged: Some(ScmChangeKind::Modified),
                unstaged: Some(ScmChangeKind::Modified),
                untracked: false,
                conflicted: false,
            })
            .collect();
        scm.select(Section::Graph, row);
        for section in Section::ALL {
            scm.set_scroll(section, MANUAL_TOP, VIEWPORT);
        }
        scm.apply_workspace_snapshot(snapshot);
        for section in Section::ALL {
            scm.clamp_scroll(section, VIEWPORT);
            assert_eq!(scm.scroll(section), MANUAL_TOP, "{WRONG_SCROLL}");
            assert!(
                !scm.sections[section.index()].follow_pending,
                "{WRONG_FOLLOW}"
            );
        }
    }

    #[test]
    fn arriving_commit_files_do_not_revive_cancelled_follow() {
        let mut scm = scrollable();
        scm.select(Section::Graph, Some(0));
        scm.unfold();
        scm.set_scroll(Section::Graph, MANUAL_TOP, VIEWPORT);
        scm.open_workspace_files("f0", touched(&["src/a.rs"]));
        scm.clamp_scroll(Section::Graph, VIEWPORT);
        assert_eq!(scm.scroll(Section::Graph), MANUAL_TOP, "{WRONG_SCROLL}");
    }

    #[test_case(Scm::fold; "fold")]
    #[test_case(|scm| { scm.unfold(); }; "unfold_already_open")]
    #[test_case(|scm| { scm.toggle_fold(); }; "toggle_fold")]
    fn folder_actions_follow_the_selected_folder(action: fn(&mut Scm)) {
        let mut scm = nested();
        let section = Section::Unstaged;
        scm.select(section, Some(0));
        scm.set_scroll(section, VIEWPORT, 1);
        action(&mut scm);
        scm.clamp_scroll(section, 1);
        assert_eq!(scm.scroll(section), 0, "{WRONG_SCROLL}");
        scm.set_scroll(section, 1, 1);
        scm.unfold();
        scm.clamp_scroll(section, 1);
        assert_eq!(scm.scroll(section), 0, "{WRONG_SCROLL}");
    }

    #[test_case(Scm::toggle_flat; "tree_layout")]
    #[test_case(|scm| scm.set_height(Section::Staged, VIEWPORT as u16); "section_height")]
    #[test_case(|scm| scm.set_collapsed(Section::Staged, true); "other_section_collapsed")]
    fn explicit_layout_changes_follow_only_the_current_section(action: fn(&mut Scm)) {
        let mut scm = scrollable();
        scm.select(Section::Unstaged, Some(0));
        for section in Section::ALL {
            scm.set_scroll(section, MANUAL_TOP, VIEWPORT);
        }
        action(&mut scm);
        for section in Section::ALL {
            scm.clamp_scroll(section, VIEWPORT);
            let expected = if section == Section::Unstaged {
                0
            } else {
                MANUAL_TOP
            };
            assert_eq!(scm.scroll(section), expected, "{WRONG_SCROLL}");
        }
    }

    #[test_case(0; "zero_viewport")]
    #[test_case(VIEWPORT; "visible_viewport")]
    #[test_case(usize::MAX; "oversized_viewport")]
    fn manual_scroll_extremes_stay_bounded(viewport: usize) {
        let mut scm = scrollable();
        let section = Section::Unstaged;
        let max = SCROLL_ROWS.saturating_sub(viewport);
        scm.set_scroll(section, usize::MAX, viewport);
        assert_eq!(scm.scroll(section), max, "{WRONG_SCROLL}");
        scm.scroll_by(section, isize::MIN, viewport);
        assert_eq!(scm.scroll(section), 0, "{WRONG_SCROLL}");
        scm.scroll_by(section, isize::MAX, viewport);
        assert_eq!(scm.scroll(section), max, "{WRONG_SCROLL}");
    }

    #[test]
    fn the_worktree_mark_wins_when_a_path_changed_on_both_sides() {
        let scm = pane(vec![
            change("both.rs", true, GitMark::Added),
            change("both.rs", false, GitMark::Modified),
        ]);
        let marks = scm.marks();
        assert_eq!(
            marks(&PathBuf::from("/repo/both.rs")),
            Some(GitMark::Modified),
            "{MARK_WRONG}"
        );
    }

    #[test_case("/repo/src" => Some(GitMark::Conflicted) ; "the loudest change under a folder is the one it wears")]
    #[test_case("/repo/src/new.rs" => Some(GitMark::Untracked) ; "a file still answers for itself alone")]
    #[test_case("/repo/docs" => None ; "a folder with nothing under it stays quiet")]
    fn a_folder_answers_for_everything_under_it(path: &str) -> Option<GitMark> {
        let scm = pane(vec![
            change("src/new.rs", false, GitMark::Untracked),
            change("src/deep/merge.rs", false, GitMark::Conflicted),
        ]);
        scm.folder_marks()(&PathBuf::from(path))
    }

    fn commit(id: &str) -> Commit {
        Commit {
            id: id.to_owned(),
            summary: format!("{id} summary"),
            body: None,
            author: "Tester".to_owned(),
            email: String::new(),
            committed: 0,
            parents: Vec::new(),
        }
    }

    fn touched(paths: &[&str]) -> CommitFiles {
        CommitFiles {
            files: paths
                .iter()
                .map(|relative| CommitPath {
                    relative: (*relative).to_owned(),
                    from: None,
                    mark: GitMark::Modified,
                    stats: None,
                })
                .collect(),
            truncated: false,
            total: paths.len(),
        }
    }

    #[test]
    fn walking_to_the_end_of_the_graph_reads_the_next_page_and_a_refresh_keeps_it() {
        let dir = TempDir::new().expect("a directory");
        let repo = gix::init(dir.path()).expect("a repository");
        let tree = repo.write_object(Tree::empty()).expect("a tree").detach();
        let who = SignatureRef {
            name: "Workbench Test".into(),
            email: "test@example.invalid".into(),
            time: "1700000000 +0000",
        };
        let mut parent = None;
        for index in 0..PAGED_COMMITS {
            let message = format!("commit {index}");
            parent = Some(
                repo.commit_as(who, who, "HEAD", message, tree, parent)
                    .expect("a commit")
                    .detach(),
            );
        }
        let mut scm = Scm::default();
        scm.open(dir.path());
        assert_eq!(scm.log().len(), GRAPH_PAGE, "{WRONG_PAGES}");

        scm.select_last();
        assert_eq!(scm.log().len(), PAGED_COMMITS, "{WRONG_PAGES}");

        scm.refresh();
        assert_eq!(scm.log().len(), PAGED_COMMITS, "{WRONG_PAGES}");
    }

    /// The pane open on an empty repository whose reads the test runs by hand.
    fn read_by_hand() -> (TempDir, Scm) {
        let (dir, _) = committed([ONE.to_owned()]);
        let mut scm = Scm::default();
        scm.open(dir.path());
        *scm.reads_mut() = ScmReads::manual();
        (dir, scm)
    }

    fn listed(scm: &Scm) -> Vec<&str> {
        scm.changes
            .iter()
            .map(|change| change.relative.as_str())
            .collect()
    }

    #[test]
    fn the_lists_keep_the_last_status_until_the_next_one_lands() {
        let (dir, mut scm) = read_by_hand();
        fs::write(dir.path().join(ONE), ONE).expect("a file");

        scm.refresh_worktree();
        assert!(listed(&scm).is_empty(), "{STALE_LISTED}");
        assert!(scm.is_reading());

        scm.reads_mut().finish_next();
        assert!(scm.land_status());
        assert_eq!(listed(&scm), [ONE], "{STALE_LISTED}");
        assert!(!scm.is_reading());
    }

    #[test]
    fn a_status_asked_before_the_last_one_never_lands() {
        let (dir, mut scm) = read_by_hand();
        fs::write(dir.path().join(ONE), ONE).expect("a file");
        scm.refresh_worktree();
        fs::write(dir.path().join(TWO), TWO).expect("a file");
        scm.refresh_worktree();

        scm.reads_mut().finish_next();
        assert!(scm.land_status());
        assert_eq!(listed(&scm), [ONE, TWO], "{STALE_LISTED}");
    }

    /// Opening the graph asks for its walk and returns before it ran: the
    /// graph shows what it held until the read, run by hand, lands.
    #[test]
    fn opening_the_graph_walks_it_off_the_asking_thread() {
        let (dir, mut scm) = read_by_hand();
        let repo = gix::open(dir.path()).expect("a repository");
        let tree = repo.write_object(Tree::empty()).expect("a tree").detach();
        let head = repo.head_id().expect("a commit").detach();
        repo.commit_as(signature(), signature(), "HEAD", TWO, tree, [head])
            .expect("a commit");
        scm.set_collapsed(Section::Graph, true);

        scm.set_collapsed(Section::Graph, false);
        assert_eq!(scm.log().len(), 1, "{GRAPH_LANDED_EARLY}");
        assert!(scm.is_reading());

        scm.reads_mut().finish_next();
        scm.reads_mut().finish_next();
        assert!(scm.land_graph());
        assert_eq!(scm.log().len(), 2, "{GRAPH_LANDED_EARLY}");
        assert!(!scm.reads_mut().is_graph_pending());
    }

    /// Closing the graph while its walk runs drops the walk: what it read never lands.
    #[test]
    fn closing_the_graph_drops_its_walk() {
        let (dir, mut scm) = read_by_hand();
        let repo = gix::open(dir.path()).expect("a repository");
        let tree = repo.write_object(Tree::empty()).expect("a tree").detach();
        let head = repo.head_id().expect("a commit").detach();
        repo.commit_as(signature(), signature(), "HEAD", TWO, tree, [head])
            .expect("a commit");
        scm.refresh();

        scm.set_collapsed(Section::Graph, true);
        scm.reads_mut().finish_next();
        scm.reads_mut().finish_next();

        assert!(!scm.land_graph(), "{DROPPED_READ_LANDED}");
        assert_eq!(scm.log().len(), 1, "{DROPPED_READ_LANDED}");
        assert!(!scm.reads_mut().is_graph_pending());
    }

    fn signature() -> SignatureRef<'static> {
        SignatureRef {
            name: "Workbench Test".into(),
            email: "test@example.invalid".into(),
            time: "1700000000 +0000",
        }
    }

    /// A repository with one empty commit on `HEAD` for each of `messages`,
    /// the first one oldest, and their ids in that order.
    fn committed(messages: impl IntoIterator<Item = String>) -> (TempDir, Vec<String>) {
        let dir = TempDir::new().expect("a directory");
        let repo = gix::init(dir.path()).expect("a repository");
        let tree = repo.write_object(Tree::empty()).expect("a tree").detach();
        let mut ids: Vec<gix::ObjectId> = Vec::new();
        for message in messages {
            let id = repo
                .commit_as(
                    signature(),
                    signature(),
                    "HEAD",
                    message,
                    tree,
                    ids.last().copied(),
                )
                .expect("a commit")
                .detach();
            ids.push(id);
        }
        (dir, ids.iter().map(ToString::to_string).collect())
    }

    /// [`SEARCHED`] committed, oldest first, with the pane open on them.
    fn searched() -> (TempDir, Vec<String>, Scm) {
        let (dir, ids) = committed(SEARCHED.map(str::to_owned));
        let mut scm = Scm::default();
        scm.open(dir.path());
        (dir, ids, scm)
    }

    fn selected_summary(scm: &Scm) -> Option<String> {
        scm.selected_commit().map(|commit| commit.summary.clone())
    }

    #[test]
    fn a_search_lands_on_the_newest_match_and_counts_them() {
        let (_dir, _, mut scm) = searched();

        assert!(scm.search(FIX), "{FOUND}");

        assert_eq!(
            selected_summary(&scm).as_deref(),
            Some(SEARCHED[2]),
            "{FOUND}"
        );
        assert_eq!(
            scm.search_status().as_deref(),
            Some("1 of 2"),
            "{WRONG_STATUS}"
        );
    }

    #[test_case(&[true] => SEARCHED[0] ; "next steps down to the older match")]
    #[test_case(&[true, true] => SEARCHED[2] ; "next wraps past the last match")]
    #[test_case(&[false] => SEARCHED[0] ; "previous wraps past the first match")]
    #[test_case(&[true, false] => SEARCHED[2] ; "previous steps back up")]
    fn stepping_a_search_lands_on_the_neighbouring_match(steps: &[bool]) -> &'static str {
        let (_dir, _, mut scm) = searched();
        scm.search(FIX);

        for forward in steps {
            assert!(scm.search_step(*forward), "{FOUND}");
        }

        let landed = selected_summary(&scm).expect("a commit");
        SEARCHED
            .into_iter()
            .find(|message| *message == landed)
            .expect("a searched commit")
    }

    #[test]
    fn a_search_that_matches_nothing_says_so_and_leaves_the_cursor() {
        let (_dir, _, mut scm) = searched();
        let before = scm.cursor();

        assert!(!scm.search(NOTHING_LIKE_IT), "{FOUND}");

        assert_eq!(scm.cursor(), before, "{CURSOR_MOVED}");
        assert_eq!(
            scm.search_status().as_deref(),
            Some(NO_MATCH),
            "{WRONG_STATUS}"
        );
    }

    #[test_case(None ; "a whole hash")]
    #[test_case(Some(MIN_ID_PREFIX) ; "its shortest prefix")]
    fn a_search_finds_a_commit_by_its_hash(length: Option<usize>) {
        let (_dir, ids, mut scm) = searched();
        let id = &ids[1];

        assert!(scm.search(&id[..length.unwrap_or(id.len())]), "{FOUND}");

        assert_eq!(
            selected_summary(&scm).as_deref(),
            Some(SEARCHED[1]),
            "{FOUND}"
        );
    }

    #[test]
    fn a_search_reads_further_pages_for_a_match() {
        let (dir, _) = committed((0..PAGED_COMMITS).map(|index| format!("{PAGED_MESSAGE}{index}")));
        let mut scm = Scm::default();
        scm.open(dir.path());
        let oldest = format!("{PAGED_MESSAGE}0");

        assert!(scm.search(&oldest), "{FOUND}");

        assert_eq!(scm.log().len(), PAGED_COMMITS, "{WRONG_PAGES}");
        assert_eq!(selected_summary(&scm), Some(oldest), "{FOUND}");
    }

    /// A search whose match lies past the loaded pages returns before they are
    /// read, and lands on the match once they are.
    #[test]
    fn a_search_lands_on_a_match_in_pages_read_after_it_returned() {
        let (dir, _) = committed((0..PAGED_COMMITS).map(|index| format!("{PAGED_MESSAGE}{index}")));
        let mut scm = Scm::default();
        scm.open(dir.path());
        *scm.reads_mut() = ScmReads::manual();
        let oldest = format!("{PAGED_MESSAGE}0");

        assert!(!scm.search(&oldest), "{FOUND}");
        assert_ne!(selected_summary(&scm).as_ref(), Some(&oldest), "{FOUND}");
        while scm.reads_mut().is_graph_pending() {
            scm.reads_mut().finish_next();
            assert!(scm.land_graph());
        }

        assert_eq!(scm.log().len(), PAGED_COMMITS, "{WRONG_PAGES}");
        assert_eq!(selected_summary(&scm), Some(oldest), "{FOUND}");
    }

    /// Closing the graph, or walking another history, while a search reads pages for a match
    /// drops the page read and the search's seeking: once the graph is read again, only its first
    /// page is, and the cursor stays off the match.
    #[test_case(|scm| scm.set_collapsed(Section::Graph, true) ; "closing_the_graph")]
    #[test_case(|scm| scm.set_source(HistorySource::all()) ; "walking_another_history")]
    fn a_search_seeks_no_further_once_its_history_changed(change: fn(&mut Scm)) {
        let (dir, _) = committed((0..PAGED_COMMITS).map(|index| format!("{PAGED_MESSAGE}{index}")));
        let mut scm = Scm::default();
        scm.open(dir.path());
        *scm.reads_mut() = ScmReads::manual();
        let oldest = format!("{PAGED_MESSAGE}0");
        assert!(!scm.search(&oldest), "{FOUND}");

        change(&mut scm);
        assert!(!scm.land_graph(), "{DROPPED_READ_LANDED}");
        scm.set_collapsed(Section::Graph, false);
        while scm.reads_mut().is_graph_pending() {
            scm.reads_mut().finish_next();
            scm.land_graph();
        }

        assert_eq!(scm.log().len(), GRAPH_PAGE, "{WRONG_PAGES}");
        assert_ne!(selected_summary(&scm), Some(oldest), "{FOUND}");
    }

    #[test]
    fn clearing_a_search_stops_counting() {
        let (_dir, _, mut scm) = searched();
        scm.search(FIX);

        assert!(scm.clear_search(), "{WRONG_STATUS}");

        assert_eq!(scm.search_status(), None, "{WRONG_STATUS}");
        assert!(!scm.search_step(true), "{WRONG_STATUS}");
    }

    #[test_case(HistorySource::Auto => false ; "its own history leaves the branch out")]
    #[test_case(HistorySource::all() => true ; "every branch takes it in")]
    #[test_case(HistorySource::Ref(TOPIC.to_owned()) => true ; "the branch on its own")]
    fn the_source_decides_whose_commits_the_graph_lists(source: HistorySource) -> bool {
        let (dir, ids) = committed([BASE.to_owned()]);
        let repo = gix::open(dir.path()).expect("a repository");
        let tree = repo.write_object(Tree::empty()).expect("a tree").detach();
        let base: gix::ObjectId = ids[0].parse().expect("an id");
        repo.commit_as(
            signature(),
            signature(),
            format!("refs/heads/{TOPIC}"),
            TOPIC_WORK,
            tree,
            [base],
        )
        .expect("a commit");
        let mut scm = Scm::default();
        scm.open(dir.path());
        assert!(scm.branches().contains(&TOPIC.to_owned()), "{WRONG_SOURCE}");

        scm.set_source(source.clone());

        assert_eq!(scm.source(), &source, "{WRONG_SOURCE}");
        scm.log().iter().any(|commit| commit.summary == TOPIC_WORK)
    }

    #[test_case(Some("1") => Some(Row::Note(SHALLOW)) ; "a shallow clone says where its history ends")]
    #[test_case(None => Some(Row::Commit(1)) ; "a full clone ends at its first commit")]
    fn the_graph_ends_with_a_note_at_a_shallow_edge(depth: Option<&str>) -> Option<Row> {
        let (origin, _) = committed([BASE.to_owned(), MINE.to_owned()]);
        let clone = TempDir::new().expect("a directory");
        let url = format!("file://{}", origin.path().display());
        let mut args = vec!["clone", "-q", url.as_str(), "."];
        if let Some(depth) = depth {
            args.extend(["--depth", depth]);
        }
        let cloned = Command::new("git")
            .args(&args)
            .current_dir(clone.path())
            .status()
            .expect("git runs");
        assert!(cloned.success(), "{GRAPH_SHAPE}");
        let mut scm = Scm::default();

        scm.open(clone.path());

        scm.rows(Section::Graph).last().copied()
    }

    /// A graph of two commits, each having touched the same folder, with
    /// `opened` standing in for the reads a repository would have answered.
    fn graph(opened: &[(&str, CommitFiles)]) -> Scm {
        let mut scm = Scm {
            history: laid_out(vec![commit(ONE), commit(TWO)]),
            opened: opened
                .iter()
                .map(|(id, files)| {
                    (
                        (*id).to_owned(),
                        CommitFiles {
                            files: files.files.clone(),
                            truncated: files.truncated,
                            total: files.total,
                        },
                    )
                })
                .collect(),
            ..Scm::default()
        };
        scm.rebuild(None);
        scm
    }

    #[test]
    fn a_collapsed_commit_lists_itself_and_nothing_under_it() {
        let scm = graph(&[]);

        assert_eq!(
            scm.rows(Section::Graph),
            &[Row::Commit(0), Row::Commit(1)],
            "{GRAPH_SHAPE}"
        );
    }

    #[test]
    fn an_expanded_commit_nests_the_paths_it_touched_under_itself() {
        let scm = graph(&[(ONE, touched(&["src/a.rs", "top.rs"]))]);

        assert_eq!(
            scm.rows(Section::Graph),
            &[
                Row::Commit(0),
                Row::Directory(0),
                Row::CommitFile {
                    commit: 0,
                    index: 0,
                    depth: 2
                },
                Row::CommitFile {
                    commit: 0,
                    index: 1,
                    depth: 1
                },
                Row::Commit(1),
            ],
            "{GRAPH_SHAPE}"
        );
        assert_eq!(scm.count(Section::Graph), 2, "{WRONG_COUNT}");
    }

    #[test]
    fn two_expanded_commits_keep_their_own_folders() {
        let scm = graph(&[(ONE, touched(&["src/a.rs"])), (TWO, touched(&["src/b.rs"]))]);

        let dirs: Vec<&str> = (0..2)
            .filter_map(|index| scm.dir(Section::Graph, index))
            .map(|dir| dir.path.as_str())
            .collect();
        assert_eq!(dirs, vec!["one/src", "two/src"], "{GRAPH_SHAPE}");
        assert_eq!(
            scm.rows(Section::Graph).last(),
            Some(&Row::CommitFile {
                commit: 1,
                index: 0,
                depth: 2
            }),
            "{GRAPH_SHAPE}"
        );
    }

    #[test]
    fn folding_a_folder_under_one_commit_leaves_the_other_open() {
        let mut scm = graph(&[(ONE, touched(&["src/a.rs"])), (TWO, touched(&["src/b.rs"]))]);

        scm.fold_dir(Section::Graph, 0, true);

        assert_eq!(
            scm.rows(Section::Graph),
            &[
                Row::Commit(0),
                Row::Directory(0),
                Row::Commit(1),
                Row::Directory(1),
                Row::CommitFile {
                    commit: 1,
                    index: 0,
                    depth: 2
                },
            ],
            "{GRAPH_SHAPE}"
        );
    }

    #[test]
    fn a_commit_that_changed_nothing_says_so_in_one_row() {
        let scm = graph(&[(ONE, touched(&[]))]);

        assert_eq!(
            scm.rows(Section::Graph),
            &[Row::Commit(0), Row::Note(EMPTY_COMMIT), Row::Commit(1)],
            "{GRAPH_SHAPE}"
        );
    }

    #[test]
    fn a_commit_cut_short_says_so_under_the_paths_it_did_list() {
        let mut files = touched(&["top.rs"]);
        files.truncated = true;

        let scm = graph(&[(ONE, files)]);

        assert_eq!(
            scm.rows(Section::Graph).get(2),
            Some(&Row::Note(CUT_SHORT)),
            "{GRAPH_SHAPE}"
        );
    }

    #[test]
    fn stepping_out_of_a_path_at_the_top_level_lands_on_its_commit() {
        let mut scm = graph(&[(ONE, touched(&["top.rs"]))]);
        scm.select(Section::Graph, Some(1));

        scm.fold();

        assert_eq!(scm.cursor().row, Some(0), "{WRONG_STOP}");
    }

    #[test]
    fn the_cursor_stays_on_a_path_under_a_commit_across_a_rebuild() {
        let mut scm = graph(&[(ONE, touched(&["src/a.rs", "top.rs"]))]);
        scm.select(Section::Graph, Some(3));

        let previous = scm.anchor();
        scm.rebuild(previous);

        assert_eq!(
            scm.rows(Section::Graph)[scm.cursor().row.expect("a row")],
            Row::CommitFile {
                commit: 0,
                index: 1,
                depth: 1
            },
            "{SELECTION_LOST}"
        );
    }

    #[test]
    fn nothing_in_the_graph_can_be_staged() {
        let mut scm = graph(&[(ONE, touched(&["top.rs"]))]);
        scm.select(Section::Graph, Some(1));

        assert_eq!(scm.scope_len(), 0, "{WRONG_SCOPE}");
    }

    /// `MINE` checked out a commit ahead of its upstream, which is at `THEIRS`
    /// a commit ahead of where the two parted.
    fn diverged() -> Scm {
        let on_base = |id: &str| Commit {
            parents: vec![BASE.to_owned()],
            ..commit(id)
        };
        let entries = [on_base(MINE), on_base(THEIRS), commit(BASE)]
            .into_iter()
            .map(|commit| HistoryCommit {
                commit,
                refs: Vec::new(),
                boundary: false,
                remote_only: false,
            })
            .collect();
        let upstream = Upstream {
            name: UPSTREAM.to_owned(),
            tip: Some(THEIRS.to_owned()),
            ahead: 1,
            behind: 1,
            merge_base: Some(BASE.to_owned()),
        };
        let mut scm = Scm {
            history: History::laid_out(entries, Some(MINE), Some(upstream)),
            ..Scm::default()
        };
        scm.rebuild(None);
        scm
    }

    /// The incoming or outgoing row of `kind`, by its index among the graph's
    /// rows, and the pane row it is drawn on.
    fn marker(scm: &Scm, kind: RowKind) -> (usize, usize) {
        let marker = scm
            .history
            .rows()
            .iter()
            .position(|row| row.kind == kind)
            .expect("a marker");
        let at = scm
            .rows(Section::Graph)
            .iter()
            .position(|row| *row == Row::Marker(marker))
            .expect("a marker row");
        (marker, at)
    }

    #[test_case(RowKind::Incoming => (BASE.to_owned(), THEIRS.to_owned()) ; "incoming runs to the upstream's tip")]
    #[test_case(RowKind::Outgoing => (BASE.to_owned(), MINE.to_owned()) ; "outgoing runs to head")]
    fn a_marker_stands_for_the_range_from_where_the_two_parted(kind: RowKind) -> (String, String) {
        let scm = diverged();
        let range = scm.history.range(marker(&scm, kind).0).expect("a range");
        (range.base, range.head)
    }

    #[test]
    fn an_expanded_marker_nests_the_paths_it_covers_under_itself() {
        let mut scm = diverged();
        let (marker, at) = marker(&scm, RowKind::Incoming);
        let key = scm.history.range(marker).expect("a range").key();

        scm.open_workspace_files(&key, touched(&["src/a.rs"]));

        assert!(scm.is_range_expanded(marker), "{WRONG_RANGE}");
        assert_eq!(
            &scm.rows(Section::Graph)[at..at + 3],
            &[
                Row::Marker(marker),
                Row::Directory(0),
                Row::RangeFile {
                    marker,
                    index: 0,
                    depth: 2
                },
            ],
            "{WRONG_RANGE}"
        );
    }

    #[test]
    fn stepping_out_of_a_path_under_a_marker_lands_on_it_and_folds_it() {
        let mut scm = diverged();
        let (marker, at) = marker(&scm, RowKind::Outgoing);
        let key = scm.history.range(marker).expect("a range").key();
        scm.open_workspace_files(&key, touched(&["top.rs"]));
        let closed = scm.rows(Section::Graph).len() - 1;
        scm.select(Section::Graph, Some(at + 1));

        scm.fold();
        assert_eq!(scm.cursor().row, Some(at), "{WRONG_STOP}");
        scm.fold();

        assert!(!scm.is_range_expanded(marker), "{WRONG_RANGE}");
        assert_eq!(scm.rows(Section::Graph).len(), closed, "{WRONG_RANGE}");
    }

    #[test]
    fn a_range_whose_ends_moved_is_forgotten() {
        let mut scm = diverged();
        let (marker, _) = marker(&scm, RowKind::Incoming);
        let key = scm.history.range(marker).expect("a range").key();
        scm.open_workspace_files(&key, touched(&["top.rs"]));

        scm.history = laid_out(vec![commit(MINE)]);
        scm.forget_unlisted();

        assert!(scm.opened.is_empty(), "{WRONG_RANGE}");
    }

    #[test]
    fn unfolding_the_incoming_row_reads_what_the_upstream_changed() {
        let dir = TempDir::new().expect("a directory");
        let repo = gix::init(dir.path()).expect("a repository");
        let who = SignatureRef {
            name: "Workbench Test".into(),
            email: "test@example.invalid".into(),
            time: "1700000000 +0000",
        };
        let tree_of = |name: &str| {
            let blob = repo.write_blob(THEIRS_TEXT).expect("a blob").detach();
            let tree = Tree {
                entries: vec![Entry {
                    mode: EntryKind::Blob.into(),
                    filename: name.into(),
                    oid: blob,
                }],
            };
            repo.write_object(tree).expect("a tree").detach()
        };
        let empty = repo.write_object(Tree::empty()).expect("a tree").detach();
        let base = repo
            .commit_as(who, who, "HEAD", BASE, empty, None::<gix::ObjectId>)
            .expect("a commit")
            .detach();
        repo.commit_as(who, who, ORIGIN_REF, THEIRS, tree_of(THEIRS_FILE), [base])
            .expect("a commit");
        repo.commit_as(who, who, "HEAD", MINE, tree_of("mine.rs"), [base])
            .expect("a commit");
        let branch = repo
            .head_name()
            .expect("a head")
            .expect("a branch")
            .shorten()
            .to_string();
        let config = dir.path().join(".git").join("config");
        let mut text = fs::read_to_string(&config).expect("a config");
        text.push_str(&format!(
            "[remote \"origin\"]\n\turl = .\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n\
             [branch \"{branch}\"]\n\tremote = origin\n\tmerge = refs/heads/{branch}\n"
        ));
        fs::write(&config, text).expect("a config written");
        let mut scm = Scm::default();
        scm.open(dir.path());
        let (_, at) = marker(&scm, RowKind::Incoming);
        scm.select(Section::Graph, Some(at));

        assert!(scm.unfold(), "{WRONG_RANGE}");
        scm.select(Section::Graph, Some(at + 1));

        let (_, file, old, new) = scm
            .selected_range_file_sides()
            .expect("a read")
            .expect("a path");
        assert_eq!(
            (file.relative.as_str(), old.as_str(), new.as_bytes()),
            (THEIRS_FILE, "", THEIRS_TEXT),
            "{WRONG_RANGE}"
        );
    }
}
