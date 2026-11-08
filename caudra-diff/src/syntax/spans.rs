use std::ops::Range;

use super::budget::Budget;
use super::tree::Tree;
use crate::{DiffSpan, FallbackReason, MoveId, SpanKind};

pub(super) fn label(
    tree: &Tree<'_>,
    other: &Tree<'_>,
    mapping: &[Option<usize>],
    moves: &[Option<MoveId>],
    budget: &mut Budget,
) -> Result<Vec<SpanKind>, FallbackReason> {
    let mut labels = vec![SpanKind::Plain; tree.source.len()];
    for (index, token) in tree.tokens.iter().enumerate() {
        budget.check()?;
        let node = &tree.nodes[token.node];
        let counterpart = mapping[token.node];
        let text = tree.text(token.node);
        let theirs = counterpart.map(|target| other.text(target));
        let padded = theirs.filter(|theirs| {
            theirs != &text && !text.trim().is_empty() && theirs.trim() == text.trim()
        });
        let kind = if theirs != Some(text) && padded.is_none() {
            SpanKind::Changed
        } else {
            moves[index].map_or(SpanKind::Plain, SpanKind::Moved)
        };
        labels[node.bytes.clone()].fill(kind);
        if let Some(theirs) = padded {
            let leading = text.len() - text.trim_start().len();
            let trailing = text.trim_end().len();
            if text[..leading] != theirs[..theirs.len() - theirs.trim_start().len()] {
                labels[node.bytes.start..node.bytes.start + leading].fill(SpanKind::Whitespace);
            }
            if text[trailing..] != theirs[theirs.trim_end().len()..] {
                labels[node.bytes.start + trailing..node.bytes.end].fill(SpanKind::Whitespace);
            }
        }
        let trivia = &tree.source[token.leading_trivia.clone()];
        if !trivia.is_empty() {
            let trivia_kind = if let Some(target) = counterpart {
                let other_token = &other.tokens[other.nodes[target].tokens.start];
                let theirs = &other.source[other_token.leading_trivia.clone()];
                if let Some(id) = moves[index] {
                    if margin(trivia) == margin(theirs) {
                        SpanKind::Moved(id)
                    } else {
                        SpanKind::Whitespace
                    }
                } else if trivia != theirs {
                    SpanKind::Whitespace
                } else {
                    SpanKind::Plain
                }
            } else if index == 0
                || (labels[tree.token_node(index - 1).bytes.start] == SpanKind::Changed
                    && !trivia.contains('\n'))
            {
                SpanKind::Changed
            } else {
                SpanKind::Plain
            };
            labels[token.leading_trivia.clone()].fill(trivia_kind);
        }
    }
    let tail = tree
        .tokens
        .last()
        .map_or(0, |token| tree.nodes[token.node].bytes.end);
    let other_tail = other
        .tokens
        .last()
        .map_or(0, |token| other.nodes[token.node].bytes.end);
    if tree.source[tail..] != other.source[other_tail..] {
        labels[tail..].fill(SpanKind::Whitespace);
    }
    for line in &tree.lines {
        budget.check()?;
        let start = tree
            .tokens
            .partition_point(|token| tree.nodes[token.node].bytes.end <= line.start);
        let end = tree
            .tokens
            .partition_point(|token| tree.nodes[token.node].bytes.start < line.end);
        let mut previous_changed = None;
        let mut whole = None;
        let mut uniform = true;
        for token in start..end {
            budget.check()?;
            let node = tree.token_node(token);
            let kind = labels[node.bytes.start];
            match whole {
                None => whole = Some(kind),
                Some(previous) if previous != kind => uniform = false,
                _ => {}
            }
            if node.punct || tree.text(tree.tokens[token].node).trim().is_empty() {
                continue;
            }
            if kind == SpanKind::Changed {
                if let Some(previous) = previous_changed {
                    labels[previous..node.bytes.start].fill(SpanKind::Changed);
                }
                previous_changed = Some(node.bytes.end);
            } else {
                previous_changed = None;
            }
        }
        if uniform && let Some(SpanKind::Moved(id)) = whole {
            for label in &mut labels[line.clone()] {
                budget.check()?;
                if *label == SpanKind::Plain {
                    *label = SpanKind::Moved(id);
                }
            }
        }
    }
    Ok(labels)
}

fn margin(trivia: &str) -> &str {
    trivia
        .rsplit_once('\n')
        .map_or(trivia, |(_, margin)| margin)
}

pub(super) fn line(
    tree: &Tree<'_>,
    index: usize,
    labels: &[SpanKind],
    paired: bool,
    budget: &mut Budget,
) -> Result<Vec<DiffSpan>, FallbackReason> {
    let range = &tree.lines[index];
    let mut result = Vec::new();
    if range.is_empty() {
        let kind = match labels.get(range.start) {
            Some(SpanKind::Moved(id)) => SpanKind::Moved(*id),
            _ if paired => SpanKind::Plain,
            _ => SpanKind::Changed,
        };
        return Ok(vec![DiffSpan {
            text: String::new(),
            kind,
        }]);
    }
    let mut start = range.start;
    while start < range.end {
        budget.check()?;
        let kind = labels[start];
        let mut end = start + 1;
        while end < range.end && labels[end] == kind {
            budget.check()?;
            end += 1;
        }
        result.push(DiffSpan {
            text: tree.source[start..end].to_owned(),
            kind,
        });
        start = end;
    }
    if !paired
        && result
            .iter()
            .all(|span| span.kind == SpanKind::Changed || span.text.trim().is_empty())
    {
        result = vec![DiffSpan {
            text: tree.source[range.clone()].to_owned(),
            kind: SpanKind::Changed,
        }];
    }
    Ok(result)
}

pub(super) fn trivia_only(labels: &[SpanKind], range: Range<usize>) -> bool {
    labels[range]
        .iter()
        .all(|kind| matches!(kind, SpanKind::Plain | SpanKind::Whitespace))
}
