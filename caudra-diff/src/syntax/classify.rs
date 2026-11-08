use super::budget::Budget;
use super::tree::Tree;
use crate::{ChangeKind, DiffLine, FallbackReason, SpanKind};

const REWRITTEN_RATIO: f64 = 0.6;

pub(super) fn hunk(
    lines: &[DiffLine],
    rewritten: bool,
    budget: &mut Budget,
) -> Result<ChangeKind, FallbackReason> {
    let mut only_moved = true;
    let mut saw_moved = false;
    let mut reflow = false;
    let mut only_trivia = true;
    for line in lines {
        budget.check()?;
        let spans = match line {
            DiffLine::Unchanged(_) => continue,
            DiffLine::Reindented { .. } => {
                only_moved = false;
                continue;
            }
            DiffLine::Removed(spans) | DiffLine::Added(spans) => {
                reflow = true;
                spans
            }
        };
        for span in spans {
            budget.check()?;
            saw_moved |= matches!(span.kind, SpanKind::Moved(_));
            only_trivia &= matches!(span.kind, SpanKind::Plain | SpanKind::Whitespace);
            if span.text.trim().is_empty() {
                continue;
            }
            only_moved &= matches!(span.kind, SpanKind::Moved(_));
        }
    }
    Ok(if only_trivia {
        if reflow {
            ChangeKind::Formatting
        } else {
            ChangeKind::Whitespace
        }
    } else if saw_moved && only_moved {
        ChangeKind::Moved
    } else if rewritten {
        ChangeKind::Rewritten
    } else {
        ChangeKind::Edited
    })
}

pub(super) fn rewritten(
    trees: (&Tree<'_>, &Tree<'_>),
    labels: (&[SpanKind], &[SpanKind]),
    pair: (usize, usize),
    budget: &mut Budget,
) -> Result<bool, FallbackReason> {
    let (mut changed, mut total) = (0, 0);
    for (tree, labels, line) in [(trees.0, labels.0, pair.0), (trees.1, labels.1, pair.1)] {
        let range = &tree.lines[line];
        let start = tree
            .tokens
            .partition_point(|token| tree.nodes[token.node].bytes.end <= range.start);
        let end = tree
            .tokens
            .partition_point(|token| tree.nodes[token.node].bytes.start < range.end);
        for token in &tree.tokens[start..end] {
            budget.check()?;
            let node = &tree.nodes[token.node];
            if node.punct || tree.text(token.node).trim().is_empty() {
                continue;
            }
            total += 1;
            changed += usize::from(labels[node.bytes.start] == SpanKind::Changed);
        }
    }
    Ok(total > 0 && changed as f64 / total as f64 >= REWRITTEN_RATIO)
}
