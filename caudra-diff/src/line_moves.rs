//! Moves the line engine can see: a run of removed lines that reappears,
//! trimmed, as a run of added lines anywhere else in the diff.
//!
//! A block is seeded only by a window of [`MIN_MOVED_LINES`] lines that occurs
//! exactly once among the removed lines and exactly once among the added ones,
//! so a duplicated block stays an ordinary change rather than a guessed move.
//! A copy never qualifies, because the source it was copied from was not
//! removed.

use std::array;
use std::collections::HashMap;
use std::collections::hash_map::Entry;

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
    let (removed, added) = sides(hunks);
    let blocks = blocks(&removed, &added);
    let mut moves = Vec::with_capacity(blocks.len());
    for (index, block) in blocks.iter().enumerate() {
        let id = MoveId(index as u32);
        for offset in 0..block.len {
            let (from, to) = (
                &removed[block.removed + offset],
                &added[block.added + offset],
            );
            set_spans(hunks, from, moved_spans(&from.text, &to.text, id));
            set_spans(hunks, to, moved_spans(&to.text, &from.text, id));
        }
        let last = block.len - 1;
        moves.push(MovePair {
            id,
            before_lines: removed[block.removed].number..removed[block.removed + last].number + 1,
            after_lines: added[block.added].number..added[block.added + last].number + 1,
        });
    }
    if !moves.is_empty() {
        for hunk in hunks.iter_mut() {
            hunk.kind = ChangeKind::of(&hunk.lines);
        }
    }
    moves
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

    use crate::{ChangeKind, DiffLine, diff, emphasis_ranges, moved_ranges};

    const MOVES_WRONG: &str = "the moved blocks must be exactly the unique relocated runs";
    const KIND_WRONG: &str = "a hunk made only of moved lines reads as a move";
    const MARGIN_WRONG: &str = "a moved line marks the margin that changed and nothing else";
    const FILLER_LINES: usize = 30;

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
}
