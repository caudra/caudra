//! Lanes for a commit graph, after the swimlane model of VS Code's Source
//! Control Graph.
//!
//! Each row of the graph has the lanes entering it from above and the lanes
//! leaving it below, and a lane is the commit it is waiting to reach. A commit
//! sits on the first lane waiting for it, or a new lane on the right when none
//! is. Below it that lane waits for its first parent, every other lane waiting
//! for it ends there, and each further parent opens a lane on the right. That
//! is all a renderer needs: a lane that keeps its index runs straight, one
//! whose index drops shifts left where a lane closed, a lane that ends at the
//! commit's column curves into the node, and a new lane curves out of it.
//!
//! The layout is a pure function of the commits before the window, so a page
//! laid out on its own matches the same rows of the whole history.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use serde::{Deserialize, Serialize};

use super::repo::Upstream;

/// How many accent colours the lines that are not the checked-out branch, its
/// upstream or their merge base pick from.
pub const PALETTE_SIZE: u8 = 10;
/// FNV-1a's 32-bit offset basis and prime.
const FNV_OFFSET: u32 = 0x811c_9dc5;
const FNV_PRIME: u32 = 0x0100_0193;

/// The colour a lane is drawn in, which a frontend maps to its theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LaneColor {
    /// The checked-out branch's line, from `HEAD` down.
    Current,
    /// The line of the branch the checked-out branch tracks, from its tip down.
    Remote,
    /// The shared line below where the branch and its upstream diverged.
    Base,
    /// The n-th of [`PALETTE_SIZE`] accent colours.
    Palette(u8),
}

impl LaneColor {
    /// The accent colour a line named `name` always takes, whatever opened
    /// before it or which history is shown.
    pub fn named(name: &str) -> Self {
        let hash = name.bytes().fold(FNV_OFFSET, |hash, byte| {
            (hash ^ u32::from(byte)).wrapping_mul(FNV_PRIME)
        });
        Self::Palette((hash % u32::from(PALETTE_SIZE)) as u8)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lane {
    /// The commit this lane runs down to.
    pub id: String,
    pub color: LaneColor,
    /// Whether only remote-tracking branches reach that commit. Left out when
    /// false, as nearly every lane is, to keep a page small.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub remote_only: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RowKind {
    Node,
    /// A commit with more than one parent.
    Merge,
    /// The commit `HEAD` points at.
    Head,
    /// Stands for what the upstream has that the branch lacks, just above
    /// their merge base on the upstream's lane.
    Incoming,
    /// Stands for what the branch has that the upstream lacks, just above
    /// `HEAD` on its lane.
    Outgoing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphRow {
    /// The commit on this row; `None` for an incoming or outgoing row.
    pub id: Option<String>,
    pub kind: RowKind,
    /// The lane the node sits on, counted from the left.
    pub column: usize,
    pub color: LaneColor,
    /// The lanes entering from above, which are the row above's `output`.
    pub input: Vec<Lane>,
    /// The lanes leaving below.
    pub output: Vec<Lane>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphLayout {
    pub rows: Vec<GraphRow>,
    /// The widest any row of the window gets, node included.
    pub max_lanes: usize,
}

/// One commit as the layout needs it.
pub struct GraphCommit<'a> {
    pub id: &'a str,
    pub parents: &'a [String],
}

/// What colours the lines and places the incoming and outgoing rows.
#[derive(Default)]
pub struct GraphContext<'a> {
    pub head: Option<&'a str>,
    pub upstream: Option<&'a Upstream>,
    /// Adds the incoming and outgoing rows. Only a history of `HEAD` and its
    /// upstream holds both sides of the divergence they stand for.
    pub changes: bool,
    /// The commits only remote-tracking branches reach, whose lanes say so.
    pub remote_only: Option<&'a HashSet<String>>,
    /// The branch each named commit gives the line it opens its colour by.
    /// A line opening at any other commit takes its colour by the commit id.
    pub lane_names: Option<&'a HashMap<String, String>>,
}

#[derive(Clone)]
struct Slot {
    target: usize,
    color: LaneColor,
}

/// Commit ids as indices, so a row compares and copies lanes without touching
/// a string.
#[derive(Default)]
struct Interner<'a> {
    indices: HashMap<&'a str, usize>,
    names: Vec<&'a str>,
}

impl<'a> Interner<'a> {
    fn intern(&mut self, id: &'a str) -> usize {
        *self.indices.entry(id).or_insert_with(|| {
            self.names.push(id);
            self.names.len() - 1
        })
    }

    fn lanes(&self, slots: &[Slot], remote_only: Option<&HashSet<String>>) -> Vec<Lane> {
        slots
            .iter()
            .map(|slot| {
                let id = self.names[slot.target];
                Lane {
                    id: id.to_owned(),
                    color: slot.color,
                    remote_only: remote_only.is_some_and(|remote_only| remote_only.contains(id)),
                }
            })
            .collect()
    }
}

/// The commits whose lines take a colour of their own.
struct Anchors {
    head: Option<usize>,
    upstream: Option<usize>,
    base: Option<usize>,
}

impl Anchors {
    fn color(&self, target: usize) -> Option<LaneColor> {
        let target = Some(target);
        if target == self.head {
            Some(LaneColor::Current)
        } else if target == self.upstream {
            Some(LaneColor::Remote)
        } else if target == self.base {
            Some(LaneColor::Base)
        } else {
            None
        }
    }
}

/// A row that stands for a set of commits rather than one, set on the lane
/// waiting for `target`.
struct Marker {
    target: usize,
    kind: RowKind,
    /// The lane it prefers among several waiting for `target`, and the colour
    /// of the one it opens when none is.
    color: LaneColor,
}

/// Lays out `commits`, which come children first, and returns the rows of
/// those in `window` with any incoming or outgoing row just above them.
/// Commits past the window are never read.
pub fn layout(
    commits: &[GraphCommit<'_>],
    context: &GraphContext<'_>,
    window: Range<usize>,
) -> GraphLayout {
    let mut builder = Builder::new(context);
    for (index, commit) in commits.iter().enumerate().take(window.end) {
        builder.commit(commit, window.contains(&index));
    }
    builder.layout
}

struct Builder<'a> {
    interner: Interner<'a>,
    remote_only: Option<&'a HashSet<String>>,
    lane_names: Option<&'a HashMap<String, String>>,
    anchors: Anchors,
    outgoing: Option<Marker>,
    incoming: Option<Marker>,
    lanes: Vec<Slot>,
    layout: GraphLayout,
}

impl<'a> Builder<'a> {
    fn new(context: &GraphContext<'a>) -> Self {
        let mut interner = Interner::default();
        let mut intern = |id: Option<&'a str>| id.map(|id| interner.intern(id));
        let head = intern(context.head);
        let tip = intern(
            context
                .upstream
                .and_then(|upstream| upstream.tip.as_deref()),
        );
        let base = intern(
            context
                .upstream
                .and_then(|upstream| upstream.merge_base.as_deref()),
        );
        let diverged = context
            .upstream
            .filter(|_| context.changes && tip.is_some() && base.is_some() && tip != head);
        let outgoing = diverged
            .filter(|upstream| upstream.ahead > 0)
            .and(head)
            .map(|target| Marker {
                target,
                kind: RowKind::Outgoing,
                color: LaneColor::Current,
            });
        let incoming = diverged
            .filter(|upstream| upstream.behind > 0)
            .and(base)
            .map(|target| Marker {
                target,
                kind: RowKind::Incoming,
                color: LaneColor::Remote,
            });
        Self {
            anchors: Anchors {
                head,
                upstream: tip,
                base,
            },
            interner,
            remote_only: context.remote_only,
            lane_names: context.lane_names,
            outgoing,
            incoming,
            lanes: Vec::new(),
            layout: GraphLayout::default(),
        }
    }

    fn commit(&mut self, commit: &GraphCommit<'a>, visible: bool) {
        let target = self.interner.intern(commit.id);
        let due = [&self.outgoing, &self.incoming].map(|marker| {
            marker
                .as_ref()
                .filter(|marker| marker.target == target)
                .map(|marker| (marker.kind, marker.color))
        });
        for (kind, color) in due.into_iter().flatten() {
            self.marker(target, kind, color, visible);
        }

        let column = self.lanes.iter().position(|lane| lane.target == target);
        let color = self
            .anchors
            .color(target)
            .or_else(|| column.map(|column| self.lanes[column].color))
            .unwrap_or_else(|| self.named(commit.id));
        let mut output = Vec::with_capacity(self.lanes.len() + commit.parents.len());
        let mut parents = commit.parents.iter();
        for (index, lane) in self.lanes.iter().enumerate() {
            if lane.target != target {
                output.push(lane.clone());
            } else if Some(index) == column
                && let Some(parent) = parents.next()
            {
                output.push(Slot {
                    target: self.interner.intern(parent),
                    color,
                });
            }
        }
        if column.is_none()
            && let Some(parent) = parents.next()
        {
            output.push(Slot {
                target: self.interner.intern(parent),
                color,
            });
        }
        for parent in parents {
            let target = self.interner.intern(parent);
            let color = self
                .anchors
                .color(target)
                .unwrap_or_else(|| self.named(parent));
            output.push(Slot { target, color });
        }

        let kind = if Some(target) == self.anchors.head {
            RowKind::Head
        } else if commit.parents.len() > 1 {
            RowKind::Merge
        } else {
            RowKind::Node
        };
        let column = column.unwrap_or(self.lanes.len());
        self.step(Some(commit.id), kind, column, color, output, visible);
    }

    /// The colour of a line opening at `id`, by the branch there if any.
    fn named(&self, id: &str) -> LaneColor {
        let name = self.lane_names.and_then(|names| names.get(id));
        LaneColor::named(name.map_or(id, String::as_str))
    }

    fn marker(&mut self, target: usize, kind: RowKind, color: LaneColor, visible: bool) {
        let waiting = |lane: &Slot| lane.target == target;
        let column = self
            .lanes
            .iter()
            .position(|lane| waiting(lane) && lane.color == color)
            .or_else(|| self.lanes.iter().rposition(waiting));
        let mut output = self.lanes.clone();
        let column = column.unwrap_or_else(|| {
            output.push(Slot { target, color });
            self.lanes.len()
        });
        let color = output[column].color;
        self.step(None, kind, column, color, output, visible);
    }

    fn step(
        &mut self,
        id: Option<&str>,
        kind: RowKind,
        column: usize,
        color: LaneColor,
        output: Vec<Slot>,
        visible: bool,
    ) {
        if visible {
            self.layout.max_lanes = self
                .layout
                .max_lanes
                .max(self.lanes.len())
                .max(output.len())
                .max(column + 1);
            self.layout.rows.push(GraphRow {
                id: id.map(str::to_owned),
                kind,
                column,
                color,
                input: self.interner.lanes(&self.lanes, self.remote_only),
                output: self.interner.lanes(&output, self.remote_only),
            });
        }
        self.lanes = output;
    }
}

#[cfg(test)]
mod tests {
    use super::{
        GraphCommit, GraphContext, GraphLayout, GraphRow, LaneColor, RowKind, Upstream, layout,
    };
    use std::collections::{HashMap, HashSet};
    use std::ops::Range;
    use test_case::test_case;

    const WRONG_LANES: &str = "the lanes do not run where the history goes";
    const WRONG_COLORS: &str = "a line does not keep the colour it should";
    const WRONG_PAGE: &str = "a page laid out alone differs from the same rows of the whole";
    const WRONG_ROWS: &str = "the incoming and outgoing rows are not where they belong";
    const EVERYTHING: Range<usize> = 0..usize::MAX;

    type History = &'static [(&'static str, &'static [&'static str])];

    const LINEAR: History = &[("c", &["b"]), ("b", &["a"]), ("a", &[])];
    const MERGE: History = &[("m", &["a", "b"]), ("a", &["o"]), ("b", &["o"]), ("o", &[])];
    const OCTOPUS: History = &[
        ("m", &["a", "b", "c"]),
        ("a", &["o"]),
        ("b", &["o"]),
        ("c", &["o"]),
        ("o", &[]),
    ];
    const CRISS_CROSS: History = &[
        ("x", &["a", "b"]),
        ("y", &["b", "a"]),
        ("a", &["o"]),
        ("b", &["o"]),
        ("o", &[]),
    ];
    const CONVERGING: History = &[("t1", &["p"]), ("t2", &["p"]), ("p", &[])];
    /// Two branches each merged twice, and a tip left unmerged.
    const BRANCHY: History = &[
        ("tip", &["m2"]),
        ("loose", &["f2"]),
        ("m2", &["m1", "g2"]),
        ("g2", &["g1"]),
        ("m1", &["c2", "f2"]),
        ("f2", &["f1"]),
        ("c2", &["c1"]),
        ("g1", &["c1"]),
        ("f1", &["c1"]),
        ("c1", &["root"]),
        ("root", &[]),
    ];
    /// The lanes below `m1`: its two parents, and the lines of `loose` and `g2`.
    const BRANCHY_WIDTH: usize = 4;
    /// `HEAD` made two commits the upstream lacks, and the upstream one it lacks.
    const DIVERGED: History = &[
        ("mine2", &["mine1"]),
        ("mine1", &["base"]),
        ("theirs", &["base"]),
        ("base", &["root"]),
        ("root", &[]),
    ];

    fn lay_out(history: History, context: &GraphContext<'_>, window: Range<usize>) -> GraphLayout {
        let parents: Vec<Vec<String>> = history
            .iter()
            .map(|(_, parents)| parents.iter().map(|&parent| parent.to_owned()).collect())
            .collect();
        let commits: Vec<GraphCommit<'_>> = history
            .iter()
            .zip(&parents)
            .map(|((id, _), parents)| GraphCommit { id, parents })
            .collect();
        layout(&commits, context, window)
    }

    /// Each row as its column and the lanes leaving it.
    fn shape(layout: &GraphLayout) -> Vec<(usize, Vec<&str>)> {
        layout
            .rows
            .iter()
            .map(|row| {
                let output = row.output.iter().map(|lane| lane.id.as_str()).collect();
                (row.column, output)
            })
            .collect()
    }

    fn colors(layout: &GraphLayout) -> Vec<LaneColor> {
        layout.rows.iter().map(|row| row.color).collect()
    }

    fn kinds(layout: &GraphLayout) -> Vec<RowKind> {
        layout.rows.iter().map(|row| row.kind).collect()
    }

    fn diverged() -> Upstream {
        Upstream {
            name: "origin/main".to_owned(),
            tip: Some("theirs".to_owned()),
            ahead: 2,
            behind: 1,
            merge_base: Some("base".to_owned()),
        }
    }

    #[test_case(LINEAR, &[(0, &["b"]), (0, &["a"]), (0, &[])] ; "linear")]
    #[test_case(MERGE, &[
        (0, &["a", "b"]),
        (0, &["o", "b"]),
        (1, &["o", "o"]),
        (0, &[]),
    ] ; "branch and merge")]
    #[test_case(OCTOPUS, &[
        (0, &["a", "b", "c"]),
        (0, &["o", "b", "c"]),
        (1, &["o", "o", "c"]),
        (2, &["o", "o", "o"]),
        (0, &[]),
    ] ; "octopus merge")]
    #[test_case(CRISS_CROSS, &[
        (0, &["a", "b"]),
        (2, &["a", "b", "b", "a"]),
        (0, &["o", "b", "b"]),
        (1, &["o", "o"]),
        (0, &[]),
    ] ; "criss-cross merge")]
    #[test_case(CONVERGING, &[(0, &["p"]), (1, &["p", "p"]), (0, &[])] ; "two lanes converging")]
    fn lanes_follow_the_parents(history: History, expected: &[(usize, &[&str])]) {
        let laid = lay_out(history, &GraphContext::default(), EVERYTHING);
        let expected: Vec<(usize, Vec<&str>)> = expected
            .iter()
            .map(|(column, output)| (*column, output.to_vec()))
            .collect();
        assert_eq!(shape(&laid), expected, "{WRONG_LANES}");
    }

    #[test]
    fn each_row_enters_with_the_lanes_the_row_above_left() {
        let laid = lay_out(BRANCHY, &GraphContext::default(), EVERYTHING);
        for pair in laid.rows.windows(2) {
            assert_eq!(pair[0].output, pair[1].input, "{WRONG_LANES}");
        }
        assert_eq!(laid.max_lanes, BRANCHY_WIDTH, "{WRONG_LANES}");
    }

    #[test]
    fn a_merge_keeps_its_line_and_colours_the_merged_one_by_its_commit() {
        let laid = lay_out(MERGE, &GraphContext::default(), EVERYTHING);
        let first = &laid.rows[0];
        assert_eq!(first.kind, RowKind::Merge, "{WRONG_LANES}");
        let (merge, merged) = (LaneColor::named("m"), LaneColor::named("b"));
        assert_eq!(
            first
                .output
                .iter()
                .map(|lane| lane.color)
                .collect::<Vec<_>>(),
            [merge, merged],
            "{WRONG_COLORS}"
        );
        assert_eq!(
            colors(&laid),
            [merge, merge, merged, merge],
            "{WRONG_COLORS}"
        );
    }

    #[test_case(CONVERGING ; "alone")]
    #[test_case(&[("t0", &["p"]), ("t1", &["p"]), ("t2", &["p"]), ("p", &[])] ; "below a new line")]
    fn a_line_takes_its_colour_by_its_branch_whatever_opens_before_it(history: History) {
        let names = HashMap::from([("t2".to_owned(), "feature".to_owned())]);
        let context = GraphContext {
            lane_names: Some(&names),
            ..GraphContext::default()
        };

        let laid = lay_out(history, &context, EVERYTHING);

        let row = laid.rows.iter().find(|row| row.id.as_deref() == Some("t2"));
        assert_eq!(
            row.map(|row| row.color),
            Some(LaneColor::named("feature")),
            "{WRONG_COLORS}"
        );
    }

    #[test_case(0..3 ; "the first page")]
    #[test_case(3..6 ; "a page cutting through lanes")]
    #[test_case(5..9 ; "a page of side branches")]
    #[test_case(9..20 ; "the last page")]
    fn a_page_matches_the_same_rows_of_the_whole(window: Range<usize>) {
        let upstream = Upstream {
            tip: Some("loose".to_owned()),
            merge_base: Some("f2".to_owned()),
            ..diverged()
        };
        let context = GraphContext {
            head: Some("tip"),
            upstream: Some(&upstream),
            changes: true,
            ..GraphContext::default()
        };
        let whole = lay_out(BRANCHY, &context, EVERYTHING);

        let page = lay_out(BRANCHY, &context, window.clone());

        // A row belongs to the commit it shows, or the one it stands just above.
        let mut commits = 0;
        let slice: Vec<GraphRow> = whole
            .rows
            .into_iter()
            .filter(|row| {
                let owner = commits;
                commits += usize::from(row.id.is_some());
                window.contains(&owner)
            })
            .collect();
        assert_eq!(page.rows, slice, "{WRONG_PAGE}");
    }

    #[test]
    fn the_divergence_gets_incoming_and_outgoing_rows() {
        let upstream = diverged();
        let context = GraphContext {
            head: Some("mine2"),
            upstream: Some(&upstream),
            changes: true,
            ..GraphContext::default()
        };

        let laid = lay_out(DIVERGED, &context, EVERYTHING);

        assert_eq!(
            kinds(&laid),
            [
                RowKind::Outgoing,
                RowKind::Head,
                RowKind::Node,
                RowKind::Node,
                RowKind::Incoming,
                RowKind::Node,
                RowKind::Node,
            ],
            "{WRONG_ROWS}"
        );
        assert_eq!(
            shape(&laid),
            [
                (0, vec!["mine2"]),
                (0, vec!["mine1"]),
                (0, vec!["base"]),
                (1, vec!["base", "base"]),
                (1, vec!["base", "base"]),
                (0, vec!["root"]),
                (0, vec![]),
            ],
            "{WRONG_ROWS}"
        );
        assert_eq!(
            colors(&laid),
            [
                LaneColor::Current,
                LaneColor::Current,
                LaneColor::Current,
                LaneColor::Remote,
                LaneColor::Remote,
                LaneColor::Base,
                LaneColor::Base,
            ],
            "{WRONG_COLORS}"
        );
    }

    #[test]
    fn a_window_starting_below_the_outgoing_row_leaves_it_out() {
        let upstream = diverged();
        let context = GraphContext {
            head: Some("mine2"),
            upstream: Some(&upstream),
            changes: true,
            ..GraphContext::default()
        };

        let laid = lay_out(DIVERGED, &context, 1..3);

        assert_eq!(kinds(&laid), [RowKind::Node, RowKind::Node], "{WRONG_ROWS}");
    }

    #[test]
    fn without_changes_the_divergence_is_only_coloured() {
        let upstream = diverged();
        let context = GraphContext {
            head: Some("mine2"),
            upstream: Some(&upstream),
            changes: false,
            ..GraphContext::default()
        };

        let laid = lay_out(DIVERGED, &context, EVERYTHING);

        assert!(
            !kinds(&laid)
                .iter()
                .any(|kind| matches!(kind, RowKind::Incoming | RowKind::Outgoing)),
            "{WRONG_ROWS}"
        );
        assert_eq!(laid.rows[2].color, LaneColor::Remote, "{WRONG_COLORS}");
    }

    #[test]
    fn a_lane_to_a_remote_only_commit_says_so_past_the_window_too() {
        let remote_only = HashSet::from(["b".to_owned(), "o".to_owned()]);
        let context = GraphContext {
            remote_only: Some(&remote_only),
            ..GraphContext::default()
        };

        let laid = lay_out(MERGE, &context, 0..1);

        let lanes: Vec<(&str, bool)> = laid.rows[0]
            .output
            .iter()
            .map(|lane| (lane.id.as_str(), lane.remote_only))
            .collect();
        assert_eq!(lanes, [("a", false), ("b", true)], "{WRONG_LANES}");
    }

    #[test]
    fn a_detached_head_takes_the_current_colour_from_its_commit_down() {
        let context = GraphContext {
            head: Some("b"),
            ..GraphContext::default()
        };

        let laid = lay_out(LINEAR, &context, EVERYTHING);

        assert_eq!(
            kinds(&laid),
            [RowKind::Node, RowKind::Head, RowKind::Node],
            "{WRONG_LANES}"
        );
        assert_eq!(
            colors(&laid),
            [
                LaneColor::named("c"),
                LaneColor::Current,
                LaneColor::Current
            ],
            "{WRONG_COLORS}"
        );
    }
}
