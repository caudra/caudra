//! The commit graph as the Source Control pane holds and draws it.
//!
//! The lanes come from the layout `caudra-files` computes, which a local
//! repository hands over with each page of history. What this module adds is the one terminal row each graph
//! row gets: two cells per lane, the lane's own cell and a gap a horizontal
//! line can cross. A row cannot show a curve over its own height, so a lane that
//! bends turns its corner on the row where it bends.

use caudra_files::scm::graph::{GraphRow, LaneColor, RowKind};

use crate::scm::repo::{Commit, GraphPage, Ref, Upstream};

/// The cells each lane takes: its line, and the gap to the next lane.
pub const LANE_WIDTH: usize = 2;
/// How much of a local commit's id the pane keeps, which is what the graph row
/// shows and what the detail tab is titled with.
const ID_LENGTH: usize = 7;
const NODE: char = '\u{25cf}';
const MERGE: char = '\u{25c9}';
const HEAD: char = '\u{25c6}';
/// The incoming and outgoing rows, which stand for commits rather than being
/// one.
const CHANGES: char = '\u{25cc}';
const VERTICAL: char = '\u{2502}';
const HORIZONTAL: char = '\u{2500}';
/// A line arriving from above that turns left, into a node or a lane.
const UP_LEFT: char = '\u{256f}';
/// A line arriving from the left that turns down.
const LEFT_DOWN: char = '\u{256e}';
/// A line arriving from the right that turns down.
const RIGHT_DOWN: char = '\u{256d}';
/// Where a line from above turns left as a line from the left turns down, as
/// when a merge's lane closes at the slot its next parent takes.
const LEFT_TEE: char = '\u{2524}';

/// One drawn cell of the graph column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stroke {
    pub glyph: char,
    pub color: LaneColor,
}

/// The changes between two commits, which is what an incoming or outgoing row
/// stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Range {
    pub base: String,
    pub head: String,
}

impl Range {
    /// What its folds and its open file list are keyed under.
    pub fn key(&self) -> String {
        format!("{}..{}", self.base, self.head)
    }
}

/// The commits the graph section shows, newest first, with the refs pointing
/// at each and the rows the layout gave them.
#[derive(Debug, Default)]
pub struct History {
    commits: Vec<Commit>,
    refs: Vec<Vec<Ref>>,
    /// Every row, the incoming and outgoing rows among the commits'.
    rows: Vec<GraphRow>,
    /// The row each commit sits on.
    nodes: Vec<usize>,
    max_lanes: usize,
    upstream: Option<Upstream>,
    /// Where the next page of a local history starts.
    next: Option<usize>,
    /// Whether the repository is a shallow clone, its history cut off at the
    /// clone's edge.
    shallow: bool,
}

impl History {
    /// Appends the next page of a local history.
    pub fn extend(&mut self, page: GraphPage) {
        self.upstream = page.upstream;
        self.next = page.history.next;
        self.shallow = page.history.shallow;
        for entry in page.history.commits {
            let mut commit = entry.commit;
            commit.id.truncate(ID_LENGTH);
            for parent in &mut commit.parents {
                parent.truncate(ID_LENGTH);
            }
            self.commits.push(commit);
            self.refs.push(entry.refs);
        }
        self.push_rows(page.layout.rows, page.layout.max_lanes);
    }

    fn push_rows(&mut self, rows: Vec<GraphRow>, max_lanes: usize) {
        for row in rows {
            if row.id.is_some() {
                self.nodes.push(self.rows.len());
            }
            self.rows.push(row);
        }
        self.max_lanes = self.max_lanes.max(max_lanes);
    }

    pub fn commits(&self) -> &[Commit] {
        &self.commits
    }

    pub fn len(&self) -> usize {
        self.commits.len()
    }

    /// Whether every page is loaded and the last one ends at a shallow
    /// clone's edge, the older commits never fetched.
    pub fn ends_shallow(&self) -> bool {
        self.shallow && self.next.is_none()
    }

    pub fn refs(&self, commit: usize) -> &[Ref] {
        self.refs.get(commit).map_or(&[], Vec::as_slice)
    }

    pub fn rows(&self) -> &[GraphRow] {
        &self.rows
    }

    /// The row commit `commit` sits on.
    pub fn node(&self, commit: usize) -> Option<&GraphRow> {
        self.rows.get(*self.nodes.get(commit)?)
    }

    /// The widest any loaded row gets, which every row is padded to so the
    /// summaries line up.
    pub fn max_lanes(&self) -> usize {
        self.max_lanes
    }

    /// The branch the checked-out branch tracks, which the incoming row names.
    pub fn upstream(&self) -> Option<&str> {
        self.upstream
            .as_ref()
            .map(|upstream| upstream.name.as_str())
    }

    /// What the incoming or outgoing row `row` stands for: everything from
    /// where the branch and its upstream parted to the upstream's tip, or to
    /// `HEAD`.
    pub fn range(&self, row: usize) -> Option<Range> {
        let upstream = self.upstream.as_ref()?;
        let head = match self.rows.get(row)?.kind {
            RowKind::Incoming => upstream.tip.clone()?,
            RowKind::Outgoing => self
                .rows
                .iter()
                .find(|row| row.kind == RowKind::Head)?
                .id
                .clone()?,
            _ => return None,
        };
        Some(Range {
            base: upstream.merge_base.clone()?,
            head,
        })
    }

    pub fn next(&self) -> Option<usize> {
        self.next
    }
}

/// The part of `id` a row or a tab title shows.
pub fn short_id(id: &str) -> &str {
    id.get(..ID_LENGTH).unwrap_or(id)
}

/// The graph column of `row`, [`LANE_WIDTH`] cells per lane.
///
/// A lane that runs on keeps its line, and one whose index drops turns left
/// into its new place. Lanes waiting for the commit bend into its node, and the
/// lanes it opens for further parents bend out of it to the right.
pub fn strokes(row: &GraphRow) -> Vec<Option<Stroke>> {
    let lanes = row.input.len().max(row.output.len()).max(row.column + 1);
    let mut cells = vec![None; lanes * LANE_WIDTH];
    let ends_here = |id: &str| row.id.as_deref() == Some(id);
    let runs_on = row.input.iter().filter(|lane| !ends_here(&lane.id)).count();
    let opened = row.output.len() - runs_on;

    let mut corners = Vec::new();
    let mut straight = Vec::new();
    let mut below = 0;
    for (index, lane) in row.input.iter().enumerate() {
        if ends_here(&lane.id) {
            if index != row.column {
                corners.push((row.column, index, UP_LEFT, lane.color));
            }
            continue;
        }
        let target = below + usize::from(opened > 0 && row.column < index);
        below += 1;
        match target < index {
            true => {
                corners.push((target, index, UP_LEFT, lane.color));
                corners.push((target, target, RIGHT_DOWN, lane.color));
            }
            false => straight.push((index, lane.color)),
        }
    }
    for (index, lane) in row.output.iter().enumerate().skip(runs_on + 1) {
        corners.push((row.column, index, LEFT_DOWN, lane.color));
    }

    for &(from, to, _, color) in &corners {
        for cell in cells
            .iter_mut()
            .take(to * LANE_WIDTH)
            .skip(from * LANE_WIDTH + 1)
        {
            cell.get_or_insert(Stroke {
                glyph: HORIZONTAL,
                color,
            });
        }
    }
    for (_, at, glyph, color) in corners {
        let cell = &mut cells[at * LANE_WIDTH];
        let glyph = match cell {
            Some(Stroke { glyph: UP_LEFT, .. }) if glyph == LEFT_DOWN => LEFT_TEE,
            _ => glyph,
        };
        *cell = Some(Stroke { glyph, color });
    }
    for (at, color) in straight {
        cells[at * LANE_WIDTH] = Some(Stroke {
            glyph: VERTICAL,
            color,
        });
    }
    cells[row.column * LANE_WIDTH] = Some(Stroke {
        glyph: node(row.kind),
        color: row.color,
    });
    cells
}

/// The graph column of a row listed under a commit: every lane leaving the
/// commit, carried straight down.
pub fn under(row: &GraphRow) -> Vec<Option<Stroke>> {
    row.output
        .iter()
        .flat_map(|lane| {
            [
                Some(Stroke {
                    glyph: VERTICAL,
                    color: lane.color,
                }),
                None,
            ]
        })
        .collect()
}

const fn node(kind: RowKind) -> char {
    match kind {
        RowKind::Node => NODE,
        RowKind::Merge => MERGE,
        RowKind::Head => HEAD,
        RowKind::Incoming | RowKind::Outgoing => CHANGES,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use caudra_files::scm::graph::{
        GraphCommit, GraphContext, GraphRow, Lane, LaneColor, RowKind, layout,
    };
    use test_case::test_case;

    use super::{History, Stroke, strokes};
    use crate::scm::repo::{Commit, HistoryCommit, Ref, RefKind, Upstream, lane_name};

    impl History {
        /// Lays out a log that arrived without lanes: the history of `HEAD` and
        /// its upstream, so it holds both sides of the incoming and outgoing rows.
        pub(crate) fn laid_out(
            entries: Vec<HistoryCommit>,
            head: Option<&str>,
            upstream: Option<Upstream>,
        ) -> Self {
            let (commits, refs): (Vec<Commit>, Vec<Vec<Ref>>) = entries
                .into_iter()
                .map(|entry| (entry.commit, entry.refs))
                .unzip();
            let graph: Vec<GraphCommit<'_>> = commits
                .iter()
                .map(|commit| GraphCommit {
                    id: &commit.id,
                    parents: &commit.parents,
                })
                .collect();
            let remotes = remotes_named_by(refs.iter().flatten());
            let lane_names: HashMap<String, String> = commits
                .iter()
                .zip(&refs)
                .filter_map(|(commit, refs)| {
                    Some((commit.id.clone(), lane_name(refs, &remotes)?.to_owned()))
                })
                .collect();
            let context = GraphContext {
                head,
                upstream: upstream.as_ref(),
                changes: true,
                lane_names: Some(&lane_names),
                ..GraphContext::default()
            };
            let layout = layout(&graph, &context, 0..graph.len());
            let mut history = Self {
                commits,
                refs,
                upstream,
                ..Self::default()
            };
            history.push_rows(layout.rows, layout.max_lanes);
            history
        }
    }

    /// The remotes `refs` name, read as what a remote-tracking branch has before
    /// its first `/`: a log laid out on its own carries no list of remotes, and a
    /// remote name rarely holds a `/`.
    fn remotes_named_by<'a>(refs: impl IntoIterator<Item = &'a Ref>) -> Vec<String> {
        let mut remotes: Vec<String> = refs
            .into_iter()
            .filter(|reference| reference.kind == RefKind::Remote)
            .filter_map(|reference| Some(reference.name.split_once('/')?.0.to_owned()))
            .collect();
        remotes.sort_unstable();
        remotes.dedup();
        remotes
    }

    const WRONG_NODES: &str = "a commit is not paired with the row the layout gave it";
    const WRONG_COLOR: &str = "a remote branch's line is not coloured as its local twin's";

    fn commit(id: &str, parents: &[&str]) -> Commit {
        Commit {
            id: id.to_owned(),
            summary: String::new(),
            body: None,
            author: String::new(),
            email: String::new(),
            committed: 0,
            parents: parents.iter().map(|id| (*id).to_owned()).collect(),
        }
    }

    fn lanes(ids: &[&str]) -> Vec<Lane> {
        ids.iter()
            .map(|id| Lane {
                id: (*id).to_owned(),
                color: LaneColor::Palette(0),
                remote_only: false,
            })
            .collect()
    }

    fn drawn(cells: &[Option<Stroke>]) -> String {
        cells
            .iter()
            .map(|cell| cell.as_ref().map_or(' ', |stroke| stroke.glyph))
            .collect::<String>()
            .trim_end()
            .to_owned()
    }

    #[test_case("h", &[], 0, &["b"], RowKind::Head => "\u{25c6}" ; "a tip starts its own lane")]
    #[test_case("c", &["c"], 0, &["b", "s"], RowKind::Merge => "\u{25c9}\u{2500}\u{256e}" ; "a merge opens a lane for its second parent")]
    #[test_case("a", &["a", "a"], 0, &[], RowKind::Node => "\u{25cf}\u{2500}\u{256f}" ; "a second lane waiting for the commit bends into it")]
    #[test_case("s", &["a", "s"], 1, &["a", "a"], RowKind::Node => "\u{2502} \u{25cf}" ; "a lane beside the node runs straight past")]
    #[test_case("a", &["x", "a", "y"], 1, &["x", "y"], RowKind::Node => "\u{2502} \u{25cf}\u{2500}\u{256f}" ; "a root closes its lane and the next one shifts left")]
    #[test_case("c", &["c", "x"], 0, &["b", "x", "s"], RowKind::Merge => "\u{25c9}\u{2500}\u{2502}\u{2500}\u{256e}" ; "a new lane crosses the lanes between")]
    #[test_case("c", &["c", "c"], 0, &["b", "s"], RowKind::Merge => "\u{25c9}\u{2500}\u{2524}" ; "a lane closing where a new one opens meets it in a tee")]
    fn a_row_draws_the_lanes_through_it(
        id: &str,
        input: &[&str],
        column: usize,
        output: &[&str],
        kind: RowKind,
    ) -> String {
        let row = GraphRow {
            id: Some(id.to_owned()),
            kind,
            column,
            color: LaneColor::Current,
            input: lanes(input),
            output: lanes(output),
        };
        drawn(&strokes(&row))
    }

    #[test]
    fn every_commit_is_paired_with_its_own_row() {
        let history = History::laid_out(
            [
                commit("m", &["b", "s"]),
                commit("s", &["a"]),
                commit("b", &["a"]),
                commit("a", &[]),
            ]
            .map(|commit| HistoryCommit {
                commit,
                refs: Vec::new(),
                boundary: false,
                remote_only: false,
            })
            .into(),
            Some("m"),
            None,
        );

        let ids: Vec<Option<&str>> = (0..history.len())
            .map(|index| history.node(index).and_then(|row| row.id.as_deref()))
            .collect();
        assert_eq!(
            ids,
            vec![Some("m"), Some("s"), Some("b"), Some("a")],
            "{WRONG_NODES}"
        );
        assert_eq!(history.max_lanes(), 2, "{WRONG_NODES}");
    }

    #[test]
    fn a_remote_branchs_line_takes_the_colour_of_its_local_name() {
        let history = History::laid_out(
            vec![HistoryCommit {
                commit: commit("o", &[]),
                refs: vec![Ref {
                    kind: RefKind::Remote,
                    name: "origin/feature".to_owned(),
                }],
                boundary: false,
                remote_only: false,
            }],
            None,
            None,
        );

        assert_eq!(
            history.node(0).map(|row| row.color),
            Some(LaneColor::named("feature")),
            "{WRONG_COLOR}"
        );
    }
}
