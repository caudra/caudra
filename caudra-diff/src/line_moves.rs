//! Moves the line engine can see: a run of removed lines that reappears,
//! trimmed, as a run of added lines anywhere else in the diff.
//!
//! A block is seeded only by a window of [`MIN_MOVED_LINES`] lines that occurs
//! exactly once among the removed lines and exactly once among the added ones,
//! so a duplicated block stays an ordinary change rather than a guessed move.
//! A copy never qualifies, because the source it was copied from was not
//! removed.

use std::array;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};

use crate::line::split_margins;
use crate::{ChangeKind, DiffHunk, DiffLine, DiffSpan, MoveId, MovePair, SpanKind, span_text};

const MIN_MOVED_LINES: usize = 3;

/// A removed or added line: where it sits among the hunks and in its file.
struct Changed {
    hunk: usize,
    line: usize,
    number: usize,
    text: String,
}

impl Changed {
    fn key(&self) -> &str {
        self.text.trim()
    }
}

/// A moved block: `len` lines starting at `removed` and `added` in their sides.
struct Block {
    removed: usize,
    added: usize,
    len: usize,
}

/// Finds the moved blocks, rewrites their lines' spans as moved, and returns
/// where each block's two ends sit.
pub(crate) fn line_moves(hunks: &mut [DiffHunk]) -> Vec<MovePair> {
    let mut moves = Vec::new();
    extend_moves(hunks, &mut moves);
    if !moves.is_empty() {
        for hunk in hunks {
            hunk.kind = ChangeKind::of(&hunk.lines);
        }
    }
    moves
}

pub(crate) fn extend_moves(hunks: &mut [DiffHunk], moves: &mut Vec<MovePair>) {
    let (removed, added) = sides(hunks);
    let blocks = blocks(&removed, &added);
    for block in &blocks {
        let before_ids = move_ids(hunks, &removed[block.removed..block.removed + block.len]);
        let after_ids = move_ids(hunks, &added[block.added..block.added + block.len]);
        if before_ids != after_ids || before_ids.len() > 1 {
            continue;
        }
        let existing = before_ids.into_iter().next();
        let id = existing.unwrap_or(MoveId(moves.len() as u32));
        for offset in 0..block.len {
            let (from, to) = (
                &removed[block.removed + offset],
                &added[block.added + offset],
            );
            set_spans(hunks, from, moved_spans(&from.text, &to.text, id));
            set_spans(hunks, to, moved_spans(&to.text, &from.text, id));
        }
        let last = block.len - 1;
        let pair = MovePair {
            id,
            before_lines: removed[block.removed].number..removed[block.removed + last].number + 1,
            after_lines: added[block.added].number..added[block.added + last].number + 1,
        };
        if let Some(existing) = moves.iter_mut().find(|pair| pair.id == id) {
            existing.before_lines.start = existing.before_lines.start.min(pair.before_lines.start);
            existing.before_lines.end = existing.before_lines.end.max(pair.before_lines.end);
            existing.after_lines.start = existing.after_lines.start.min(pair.after_lines.start);
            existing.after_lines.end = existing.after_lines.end.max(pair.after_lines.end);
        } else {
            moves.push(pair);
        }
    }
}

fn move_ids(hunks: &[DiffHunk], lines: &[Changed]) -> HashSet<MoveId> {
    lines
        .iter()
        .flat_map(|at| match &hunks[at.hunk].lines[at.line] {
            DiffLine::Removed(spans) | DiffLine::Added(spans) => spans.as_slice(),
            _ => &[],
        })
        .filter_map(|span| match span.kind {
            SpanKind::Moved(id) => Some(id),
            _ => None,
        })
        .collect()
}

fn sides(hunks: &[DiffHunk]) -> (Vec<Changed>, Vec<Changed>) {
    let (mut removed, mut added) = (Vec::new(), Vec::new());
    for (hunk_index, hunk) in hunks.iter().enumerate() {
        let (mut before, mut after) = (hunk.before_start, hunk.after_start);
        for (line_index, line) in hunk.lines.iter().enumerate() {
            let changed = |number, spans: &[DiffSpan]| Changed {
                hunk: hunk_index,
                line: line_index,
                number,
                text: span_text(spans),
            };
            match line {
                DiffLine::Removed(spans) => removed.push(changed(before, spans)),
                DiffLine::Added(spans) => added.push(changed(after, spans)),
                DiffLine::Unchanged(_) | DiffLine::Reindented { .. } => {}
            }
            let (on_before, on_after) = line.sides();
            before += usize::from(on_before);
            after += usize::from(on_after);
        }
    }
    (removed, added)
}

/// Whether `side[index]` follows `side[index - 1]` directly in its file.
fn adjacent(side: &[Changed], index: usize) -> bool {
    index > 0 && side[index - 1].number + 1 == side[index].number
}

/// Each window of consecutive lines, with its start when it occurs once and
/// `None` when it repeats. A window of nothing but punctuation and blanks is
/// left out: `}` and empty lines recur too freely to anchor a move.
fn windows(side: &[Changed]) -> HashMap<[&str; MIN_MOVED_LINES], Option<usize>> {
    let mut windows = HashMap::new();
    for start in 0..side.len().saturating_sub(MIN_MOVED_LINES - 1) {
        let lines = &side[start..start + MIN_MOVED_LINES];
        let contiguous = (start + 1..start + MIN_MOVED_LINES).all(|index| adjacent(side, index));
        let substantive = lines
            .iter()
            .any(|line| line.key().chars().any(char::is_alphanumeric));
        if !contiguous || !substantive {
            continue;
        }
        match windows.entry(array::from_fn(|offset| lines[offset].key())) {
            Entry::Vacant(entry) => {
                entry.insert(Some(start));
            }
            Entry::Occupied(mut entry) => {
                entry.insert(None);
            }
        }
    }
    windows
}

fn blocks(removed: &[Changed], added: &[Changed]) -> Vec<Block> {
    let added_windows = windows(added);
    let mut seeds: Vec<(usize, usize)> = windows(removed)
        .into_iter()
        .filter_map(|(window, start)| Some((start?, added_windows.get(&window).copied()??)))
        .collect();
    seeds.sort_unstable();

    let (mut taken_removed, mut taken_added) =
        (vec![false; removed.len()], vec![false; added.len()]);
    let mut blocks = Vec::new();
    for (seed_removed, seed_added) in seeds {
        let free = (0..MIN_MOVED_LINES).all(|offset| {
            !taken_removed[seed_removed + offset] && !taken_added[seed_added + offset]
        });
        if !free {
            continue;
        }
        let extends = |from: usize, to: usize| {
            !taken_removed[from] && !taken_added[to] && removed[from].key() == added[to].key()
        };
        let (mut start_removed, mut start_added) = (seed_removed, seed_added);
        while adjacent(removed, start_removed)
            && adjacent(added, start_added)
            && extends(start_removed - 1, start_added - 1)
        {
            start_removed -= 1;
            start_added -= 1;
        }
        let mut len = seed_removed - start_removed + MIN_MOVED_LINES;
        while start_removed + len < removed.len()
            && start_added + len < added.len()
            && adjacent(removed, start_removed + len)
            && adjacent(added, start_added + len)
            && extends(start_removed + len, start_added + len)
        {
            len += 1;
        }
        taken_removed[start_removed..start_removed + len].fill(true);
        taken_added[start_added..start_added + len].fill(true);
        blocks.push(Block {
            removed: start_removed,
            added: start_added,
            len,
        });
    }
    blocks
}

/// One moved span for the line, keeping a margin that differs from the other
/// end's as whitespace emphasis, the way a re-indented line marks it.
fn moved_spans(text: &str, other: &str, id: MoveId) -> Vec<DiffSpan> {
    let (lead, core, trail) = split_margins(text);
    if core.is_empty() {
        return vec![DiffSpan {
            text: text.to_owned(),
            kind: SpanKind::Moved(id),
        }];
    }
    let (other_lead, _, other_trail) = split_margins(other);
    let margin = |own: &str, theirs: &str| match own == theirs {
        true => SpanKind::Moved(id),
        false => SpanKind::Whitespace,
    };
    let mut spans: Vec<DiffSpan> = Vec::new();
    for (text, kind) in [
        (lead, margin(lead, other_lead)),
        (core, SpanKind::Moved(id)),
        (trail, margin(trail, other_trail)),
    ] {
        match spans.last_mut() {
            _ if text.is_empty() => {}
            Some(last) if last.kind == kind => last.text.push_str(text),
            _ => spans.push(DiffSpan {
                text: text.to_owned(),
                kind,
            }),
        }
    }
    spans
}

fn set_spans(hunks: &mut [DiffHunk], at: &Changed, spans: Vec<DiffSpan>) {
    if let DiffLine::Removed(old) | DiffLine::Added(old) = &mut hunks[at.hunk].lines[at.line] {
        *old = spans;
    }
}

#[cfg(test)]
mod tests {
    use std::ops::Range;

    use test_case::test_case;

    use super::extend_moves;
    use crate::{
        ChangeKind, DiffLine, MoveId, MovePair, SpanKind, diff, emphasis_ranges, moved_ranges,
        span_text,
    };

    const MOVES_WRONG: &str = "the moved blocks must be exactly the unique relocated runs";
    const KIND_WRONG: &str = "a hunk made only of moved lines reads as a move";
    const MARGIN_WRONG: &str = "a moved line marks the margin that changed and nothing else";
    const FILLER_LINES: usize = 30;
    const EXTENSION: &str =
        "exact moved lines extend an existing move without changing its identity";

    fn text(lines: &[&str]) -> String {
        lines.iter().map(|line| format!("{line}\n")).collect()
    }

    fn move_ranges(before: &str, after: &str) -> Vec<(Range<usize>, Range<usize>)> {
        diff(None, before, after)
            .moves
            .into_iter()
            .map(|pair| (pair.before_lines, pair.after_lines))
            .collect()
    }

    #[test_case(
        &["one", "two", "three", "four", "five", "six", "seven"],
        &["four", "five", "six", "seven", "one", "two", "three"],
        &[(1..4, 5..8)] ;
        "reordered block"
    )]
    #[test_case(
        &["one", "two", "three", "four", "five"],
        &["one", "two", "three", "four", "five", "one", "two", "three"],
        &[] ;
        "copied block"
    )]
    #[test_case(
        &["one", "two", "three", "k1", "k2", "k3", "k4"],
        &["k1", "k2", "k3", "k4", "one", "two", "three", "one", "two", "three"],
        &[] ;
        "ambiguous duplicate"
    )]
    #[test_case(
        &["one", "two", "k1", "k2", "k3"],
        &["k1", "k2", "k3", "one", "two"],
        &[] ;
        "two line block"
    )]
    fn moves_are_unique_relocated_runs(
        before: &[&str],
        after: &[&str],
        expected: &[(Range<usize>, Range<usize>)],
    ) {
        assert_eq!(
            move_ranges(&text(before), &text(after)),
            expected,
            "{MOVES_WRONG}"
        );
    }

    #[test]
    fn a_block_moved_between_distant_hunks_is_found() {
        let block = ["fn moved() {", "    work();", "}"];
        let filler: Vec<String> = (0..FILLER_LINES).map(|n| format!("keep {n}")).collect();
        let filler: Vec<&str> = filler.iter().map(String::as_str).collect();
        let before = text(&[&block[..], &filler].concat());
        let after = text(&[&filler, &block[..]].concat());

        let result = diff(None, &before, &after);
        let start = FILLER_LINES + 1;

        assert_eq!(
            move_ranges(&before, &after),
            vec![(1..4, start..start + block.len())],
            "{MOVES_WRONG}"
        );
        assert_eq!(result.hunks.len(), 2, "{MOVES_WRONG}");
        assert!(
            result
                .hunks
                .iter()
                .all(|hunk| hunk.kind == ChangeKind::Moved),
            "{KIND_WRONG}: {:?}",
            result.hunks
        );
    }

    #[test]
    fn a_moved_line_keeps_its_changed_margin_as_whitespace() {
        let before = text(&["  one", "  two", "  three", "k1", "k2", "k3", "k4"]);
        let after = text(&["k1", "k2", "k3", "k4", "    one", "    two", "    three"]);

        let result = diff(None, &before, &after);
        let added = result
            .hunks
            .iter()
            .flat_map(|hunk| &hunk.lines)
            .find_map(|line| match line {
                DiffLine::Added(spans) => Some(spans),
                _ => None,
            })
            .expect("the moved block's added end");

        assert_eq!(emphasis_ranges(added), vec![0..4], "{MARGIN_WRONG}");
        assert_eq!(moved_ranges(added), vec![4..7], "{MARGIN_WRONG}");
    }

    #[test_case("one\ntwo\nthree\nkeep1\nkeep2\nkeep3\nkeep4\n", "keep1\nkeep2\nkeep3\nkeep4\none\ntwo\nthree\n"; "partially_marked_move")]
    fn extends_a_partially_marked_move(before: &str, after: &str) {
        let expected = diff(None, before, after);
        let mut actual = expected.clone();
        for line in actual.hunks.iter_mut().flat_map(|hunk| &mut hunk.lines) {
            if let DiffLine::Removed(spans) | DiffLine::Added(spans) = line
                && span_text(spans) != "two"
            {
                for span in spans {
                    span.kind = SpanKind::Changed;
                }
            }
        }
        actual.moves[0].before_lines = 2..3;
        actual.moves[0].after_lines = 6..7;
        extend_moves(&mut actual.hunks, &mut actual.moves);
        assert_eq!(actual, expected, "{EXTENSION}");
    }

    #[test_case("one\ntwo\nthree\nkeep1\nkeep2\nkeep3\nkeep4\n", "keep1\nkeep2\nkeep3\nkeep4\none\ntwo\nthree\n"; "distinct_existing_identities")]
    fn does_not_merge_distinct_moves(before: &str, after: &str) {
        let mut actual = diff(None, before, after);
        for line in actual.hunks.iter_mut().flat_map(|hunk| &mut hunk.lines) {
            if let DiffLine::Removed(spans) | DiffLine::Added(spans) = line
                && span_text(spans) == "three"
            {
                for span in spans {
                    span.kind = SpanKind::Moved(MoveId(1));
                }
            }
        }
        actual.moves[0].before_lines.end = 3;
        actual.moves[0].after_lines.end = 7;
        actual.moves.push(MovePair {
            id: MoveId(1),
            before_lines: 3..4,
            after_lines: 7..8,
        });
        let expected = actual.clone();
        extend_moves(&mut actual.hunks, &mut actual.moves);
        assert_eq!(actual, expected, "{EXTENSION}");
    }
}
