//! The line engine: lines aligned on their trimmed content, then refined
//! word by word inside each replaced range.

use similar::{
    Algorithm, ChangeTag, DiffOp, InlineChangeMode, InlineChangeOptions, TextDiff,
    capture_diff_slices, group_diff_ops,
};

use crate::{ChangeKind, DiffHunk, DiffLine, DiffSpan, SpanKind};

pub(crate) const CONTEXT_LINES: usize = 3;
const ALGORITHM: Algorithm = Algorithm::Patience;
/// Below `similar`'s default of `0.5`, inline refinement gives up on exactly
/// the lopsided replacements worth refining: a line rewritten around a kept
/// core, or a handful of removals answered by many more insertions.
const INLINE_MIN_RATIO: f32 = 0.25;
/// An unchanged run this short between two changed ones reads as noise rather
/// than as something kept. VS Code drops it in
/// `removeVeryShortMatchingTextBetweenLongDiffs`; `similar` has no equivalent.
const MIN_EQUAL_RUN: usize = 3;

/// The refinement `similar` runs inside a replaced range, tuned to match what
/// VS Code does after its own character-level pass: whole-word units rather
/// than characters (`extendDiffsToEntireWordIfAppropriate`) and a semantic
/// cleanup that drops short matches (`removeShortMatches`).
fn inline_options() -> InlineChangeOptions {
    let mut options = InlineChangeOptions::new();
    options
        .algorithm(ALGORITHM)
        .mode(InlineChangeMode::UnicodeWords)
        .semantic_cleanup(true)
        .min_ratio(INLINE_MIN_RATIO);
    options
}

pub fn compute_hunks(before: &str, after: &str) -> Vec<DiffHunk> {
    let before_lines: Vec<&str> = before.lines().collect();
    let after_lines: Vec<&str> = after.lines().collect();
    let before_keys: Vec<&str> = before_lines.iter().map(|line| line.trim()).collect();
    let after_keys: Vec<&str> = after_lines.iter().map(|line| line.trim()).collect();

    let ops = capture_diff_slices(ALGORITHM, &before_keys, &after_keys);
    let ops = mark_whitespace_changes(ops, &before_lines, &after_lines);
    group_diff_ops(ops, CONTEXT_LINES)
        .into_iter()
        .filter_map(|group| {
            let first = group.first()?;
            let mut lines = Vec::new();
            for op in &group {
                push_op(&mut lines, *op, &before_lines, &after_lines);
            }
            Some(DiffHunk {
                before_start: first.old_range().start + 1,
                after_start: first.new_range().start + 1,
                kind: ChangeKind::of(&lines),
                lines,
                scope: None,
            })
        })
        .collect()
}

/// Splits every equal run at the lines whose raw bytes differ, so a change made
/// only of whitespace still reaches the grouper as a change.
///
/// Without this, re-indenting a block produces no hunk at all: the trimmed keys
/// the alignment ran on are identical, and `group_diff_ops` keeps only the
/// groups that contain one.
fn mark_whitespace_changes(ops: Vec<DiffOp>, before: &[&str], after: &[&str]) -> Vec<DiffOp> {
    let mut out = Vec::with_capacity(ops.len());
    for op in ops {
        let DiffOp::Equal {
            old_index,
            new_index,
            len,
        } = op
        else {
            out.push(op);
            continue;
        };
        let differs = |offset: usize| before[old_index + offset] != after[new_index + offset];
        let mut start = 0;
        while start < len {
            let changed = differs(start);
            let mut end = start + 1;
            while end < len && differs(end) == changed {
                end += 1;
            }
            out.push(match changed {
                true => DiffOp::Replace {
                    old_index: old_index + start,
                    old_len: end - start,
                    new_index: new_index + start,
                    new_len: end - start,
                },
                false => DiffOp::Equal {
                    old_index: old_index + start,
                    new_index: new_index + start,
                    len: end - start,
                },
            });
            start = end;
        }
    }
    out
}

fn push_op(out: &mut Vec<DiffLine>, op: DiffOp, before: &[&str], after: &[&str]) {
    match op {
        DiffOp::Equal {
            old_index,
            new_index,
            len,
        } => {
            for offset in 0..len {
                let (old, new) = (before[old_index + offset], after[new_index + offset]);
                out.push(match old == new {
                    true => DiffLine::Unchanged(old.to_owned()),
                    false => reindented(old, new),
                });
            }
        }
        DiffOp::Delete {
            old_index, old_len, ..
        } => out.extend(
            before[old_index..old_index + old_len]
                .iter()
                .map(|line| DiffLine::Removed(DiffSpan::one(line))),
        ),
        DiffOp::Insert {
            new_index, new_len, ..
        } => out.extend(
            after[new_index..new_index + new_len]
                .iter()
                .map(|line| DiffLine::Added(DiffSpan::one(line))),
        ),
        DiffOp::Replace {
            old_index,
            old_len,
            new_index,
            new_len,
        } => push_replace(
            out,
            &before[old_index..old_index + old_len],
            &after[new_index..new_index + new_len],
        ),
    }
}

/// The two sides of a replaced range, refined against each other so a rewritten
/// line marks only the words that moved.
///
/// The range is diffed again on raw lines because the alignment above ran on
/// trimmed keys, which says which lines correspond but not what within them
/// changed.
fn push_replace(out: &mut Vec<DiffLine>, before: &[&str], after: &[&str]) {
    if is_reindent(before, after) {
        out.extend(before.iter().zip(after).map(|(old, new)| match old == new {
            true => DiffLine::Unchanged((*old).to_owned()),
            false => reindented(old, new),
        }));
        return;
    }

    let (old_text, new_text) = (joined(before), joined(after));
    let diff = TextDiff::configure()
        .algorithm(ALGORITHM)
        .diff_lines(&old_text, &new_text);

    for change in diff.iter_all_inline_changes_with_options(inline_options()) {
        let mut spans: Vec<DiffSpan> = change
            .iter_strings_lossy()
            .map(|(emphasized, text)| DiffSpan {
                text: text.trim_end_matches('\n').to_owned(),
                kind: match emphasized {
                    true => SpanKind::Changed,
                    false => SpanKind::Plain,
                },
            })
            .collect();
        merge_short_equal_runs(&mut spans);
        out.push(match change.tag() {
            ChangeTag::Equal => {
                DiffLine::Unchanged(spans.into_iter().map(|span| span.text).collect())
            }
            ChangeTag::Delete => DiffLine::Removed(spans),
            ChangeTag::Insert => DiffLine::Added(spans),
        });
    }
}

fn joined(lines: &[&str]) -> String {
    lines.iter().fold(String::new(), |mut out, line| {
        out.push_str(line);
        out.push('\n');
        out
    })
}

/// Whether a replaced range is nothing but whitespace moving: the same lines
/// in the same order, each one agreeing with its counterpart once trimmed.
fn is_reindent(before: &[&str], after: &[&str]) -> bool {
    before.len() == after.len()
        && before
            .iter()
            .zip(after)
            .all(|(old, new)| old.trim() == new.trim())
}

/// Two lines that agree once trimmed, so the only thing to mark is the
/// whitespace that differs. Computed directly rather than by diffing, because
/// the shape is known: the same core between possibly different margins.
pub(crate) fn reindented(before: &str, after: &str) -> DiffLine {
    let side = |line: &str, other: &str| {
        let (lead, core, trail) = split_margins(line);
        let (other_lead, _, other_trail) = split_margins(other);
        [
            DiffSpan {
                text: lead.to_owned(),
                kind: margin_kind(lead != other_lead),
            },
            DiffSpan::plain(core),
            DiffSpan {
                text: trail.to_owned(),
                kind: margin_kind(trail != other_trail),
            },
        ]
        .into_iter()
        .filter(|span| !span.text.is_empty())
        .collect()
    };
    DiffLine::Reindented {
        before: side(before, after),
        after: side(after, before),
    }
}

fn margin_kind(differs: bool) -> SpanKind {
    match differs {
        true => SpanKind::Whitespace,
        false => SpanKind::Plain,
    }
}

pub(crate) fn split_margins(line: &str) -> (&str, &str, &str) {
    let core = line.trim();
    let Some(start) = line.find(core).filter(|_| !core.is_empty()) else {
        return (line, "", "");
    };
    (&line[..start], core, &line[start + core.len()..])
}

/// Absorbs an unchanged run too short to read as kept text into the changed
/// runs either side of it, so a rewritten line marks one region instead of
/// scattering highlights across the characters two versions happen to share.
fn merge_short_equal_runs(spans: &mut Vec<DiffSpan>) {
    for index in 1..spans.len().saturating_sub(1) {
        let bridged = spans[index - 1].kind == SpanKind::Changed
            && spans[index + 1].kind == SpanKind::Changed
            && spans[index].kind == SpanKind::Plain
            && spans[index].text.chars().count() < MIN_EQUAL_RUN;
        if bridged {
            spans[index].kind = SpanKind::Changed;
        }
    }
    coalesce(spans);
}

fn coalesce(spans: &mut Vec<DiffSpan>) {
    let mut merged: Vec<DiffSpan> = Vec::with_capacity(spans.len());
    for span in spans.drain(..) {
        match merged.last_mut() {
            Some(last) if last.kind == span.kind => last.text.push_str(&span.text),
            _ => merged.push(span),
        }
    }
    *spans = merged;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{emphasis_ranges, span_text};

    #[test]
    fn a_reindented_line_marks_only_the_margin() {
        let DiffLine::Reindented { before, after } = reindented("  keep", "      keep") else {
            unreachable!("constructed as a reindent")
        };

        assert_eq!(emphasis_ranges(&before), vec![0..2]);
        assert_eq!(emphasis_ranges(&after), vec![0..6]);
        assert_eq!(span_text(&after), "      keep");
    }

    #[test]
    fn a_short_kept_run_between_two_changes_is_absorbed() {
        let mut spans = vec![
            DiffSpan {
                text: "old".into(),
                kind: SpanKind::Changed,
            },
            DiffSpan::plain("_"),
            DiffSpan {
                text: "new".into(),
                kind: SpanKind::Changed,
            },
        ];
        merge_short_equal_runs(&mut spans);

        assert_eq!(
            spans,
            vec![DiffSpan {
                text: "old_new".into(),
                kind: SpanKind::Changed
            }]
        );
    }

    #[test]
    fn a_long_kept_run_survives() {
        let mut spans = vec![
            DiffSpan {
                text: "old".into(),
                kind: SpanKind::Changed,
            },
            DiffSpan::plain(" kept "),
            DiffSpan {
                text: "new".into(),
                kind: SpanKind::Changed,
            },
        ];
        let original = spans.clone();
        merge_short_equal_runs(&mut spans);

        assert_eq!(spans, original);
    }

    #[test]
    fn a_leading_margin_is_never_absorbed() {
        let mut spans = vec![
            DiffSpan::plain("  "),
            DiffSpan {
                text: "x".into(),
                kind: SpanKind::Changed,
            },
        ];
        let original = spans.clone();
        merge_short_equal_runs(&mut spans);

        assert_eq!(spans, original);
    }
}
