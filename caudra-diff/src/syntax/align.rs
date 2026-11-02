use std::collections::BTreeMap;

use similar::{Algorithm, DiffOp, capture_diff_slices, group_diff_ops};

use super::budget::Budget;
use super::classify;
use super::matching::Mapping;
use super::moves::{Moves, lis};
use super::spans;
use super::tree::Tree;
use crate::line::{CONTEXT_LINES, reindented};
use crate::line_moves::{extend_moves, line_moves};
use crate::{ChangeKind, DiffHunk, DiffLine, FallbackReason, MovePair, SpanKind, compute_hunks};

pub(super) fn hunks(
    before: &Tree<'_>,
    after: &Tree<'_>,
    map: &Mapping,
    moves: &mut Moves,
    budget: &mut Budget,
) -> Result<Vec<DiffHunk>, FallbackReason> {
    let old_labels = spans::label(before, after, &map.before, &moves.before, budget)?;
    let new_labels = spans::label(after, before, &map.after, &moves.after, budget)?;
    let mut pairs = line_pairs(before, after, map, moves, budget)?;
    if !moves.in_place.is_empty() {
        pairs = refine_pairs(pairs, moves.in_place.clone(), &[], budget)?;
    }
    let mut moved_before = vec![false; before.lines.len()];
    let mut moved_after = vec![false; after.lines.len()];
    for pair in &moves.pairs {
        budget.check()?;
        for line in pair.before_lines.clone() {
            budget.check()?;
            moved_before[line - 1] = true;
        }
        for line in pair.after_lines.clone() {
            budget.check()?;
            moved_after[line - 1] = true;
        }
    }
    let trees = (before, after);
    let labels = (old_labels.as_slice(), new_labels.as_slice());
    let moved = (moved_before.as_slice(), moved_after.as_slice());
    let pairs = fill_gaps(trees, &pairs, moved, budget)?;
    let result = aligned_hunks(trees, labels, moved, &pairs, budget)?;
    let changed = non_moved_lines(&result);
    if changed == 0 {
        return Ok(result);
    }
    let mut baseline = compute_hunks(before.source, after.source);
    let baseline_moves = line_moves(&mut baseline);
    if changed <= non_moved_lines(&baseline) {
        return Ok(result);
    }
    let equal = baseline_pairs(&baseline, trees, labels, budget)?;
    let pairs = refine_pairs(pairs, equal, &baseline_moves, budget)?;
    let mut result = aligned_hunks(trees, labels, moved, &pairs, budget)?;
    extend_moves(&mut result, &mut moves.pairs);
    for hunk in &mut result {
        hunk.kind = classify::hunk(&hunk.lines, hunk.kind == ChangeKind::Rewritten, budget)?;
    }
    Ok(result)
}

fn non_moved_lines(hunks: &[DiffHunk]) -> usize {
    hunks
        .iter()
        .flat_map(|hunk| &hunk.lines)
        .filter(|line| !matches!(line, DiffLine::Unchanged(_)) && !line.is_moved())
        .count()
}

fn baseline_pairs(
    hunks: &[DiffHunk],
    (before, after): (&Tree<'_>, &Tree<'_>),
    (old_labels, new_labels): (&[SpanKind], &[SpanKind]),
    budget: &mut Budget,
) -> Result<Vec<(usize, usize)>, FallbackReason> {
    let mut pairs = Vec::new();
    let mut keep = |old: usize, new: usize| {
        if !old_labels[before.lines[old].clone()]
            .iter()
            .chain(&new_labels[after.lines[new].clone()])
            .any(|kind| matches!(kind, SpanKind::Moved(_)))
        {
            pairs.push((old, new));
        }
    };
    let (mut old, mut new) = (0, 0);
    for hunk in hunks {
        while old + 1 < hunk.before_start && new + 1 < hunk.after_start {
            budget.check()?;
            keep(old, new);
            old += 1;
            new += 1;
        }
        for line in &hunk.lines {
            budget.check()?;
            let (before, after) = line.sides();
            if before && after {
                keep(old, new);
            }
            old += usize::from(before);
            new += usize::from(after);
        }
    }
    while old < before.lines.len() && new < after.lines.len() {
        budget.check()?;
        keep(old, new);
        old += 1;
        new += 1;
    }
    Ok(pairs)
}

fn aligned_hunks(
    (before, after): (&Tree<'_>, &Tree<'_>),
    (old_labels, new_labels): (&[SpanKind], &[SpanKind]),
    (moved_before, moved_after): (&[bool], &[bool]),
    pairs: &[(usize, usize)],
    budget: &mut Budget,
) -> Result<Vec<DiffHunk>, FallbackReason> {
    let mut aligned = vec![None; before.lines.len()];
    let mut aligned_after = vec![false; after.lines.len()];
    let mut ops = Vec::new();
    let (mut old, mut new) = (0, 0);
    for (a, b) in pairs
        .iter()
        .copied()
        .chain([(before.lines.len(), after.lines.len())])
    {
        budget.check()?;
        if old < a || new < b {
            if a - old == b - new {
                for offset in 0..a - old {
                    budget.check()?;
                    let source = old + offset;
                    let target = new + offset;
                    if !moved_before[source] && !moved_after[target] {
                        aligned[source] = Some(target);
                        aligned_after[target] = true;
                    }
                }
            }
            ops.push(replace(old, a - old, new, b - new));
        }
        if a < before.lines.len() {
            aligned[a] = Some(b);
            aligned_after[b] = true;
            if before.source[before.lines[a].clone()] == after.source[after.lines[b].clone()] {
                push_equal(&mut ops, a, b);
            } else {
                ops.push(replace(a, 1, b, 1));
            }
        }
        old = a + 1;
        new = b + 1;
    }
    let mut result = Vec::new();
    for group in group_diff_ops(ops, CONTEXT_LINES) {
        budget.check()?;
        let Some(first) = group.first() else {
            continue;
        };
        let (before_start, after_start) =
            (first.old_range().start + 1, first.new_range().start + 1);
        let mut lines = Vec::new();
        let mut rewritten = false;
        for op in group {
            budget.check()?;
            let old = op.old_range();
            let new = op.new_range();
            if !matches!(op, DiffOp::Equal { .. }) {
                for index in old.clone() {
                    budget.check()?;
                    if let Some(target) = aligned[index] {
                        rewritten |= classify::rewritten(
                            (before, after),
                            (old_labels, new_labels),
                            (index, target),
                            budget,
                        )?;
                    }
                }
            }
            if matches!(op, DiffOp::Equal { .. }) {
                for index in old {
                    budget.check()?;
                    lines.push(DiffLine::Unchanged(
                        before.source[before.lines[index].clone()].to_owned(),
                    ));
                }
            } else if old.len() == 1
                && new.len() == 1
                && aligned[old.start] == Some(new.start)
                && !old_labels[before.lines[old.start].clone()]
                    .iter()
                    .chain(&new_labels[after.lines[new.start].clone()])
                    .any(|kind| matches!(kind, SpanKind::Moved(_)))
                && before.source[before.lines[old.start].clone()].trim()
                    == after.source[after.lines[new.start].clone()].trim()
            {
                lines.push(reindented(
                    &before.source[before.lines[old.start].clone()],
                    &after.source[after.lines[new.start].clone()],
                ));
            } else if old.len() == 1
                && new.len() == 1
                && aligned[old.start] == Some(new.start)
                && spans::trivia_only(old_labels, before.lines[old.start].clone())
                && spans::trivia_only(new_labels, after.lines[new.start].clone())
            {
                lines.push(DiffLine::Reindented {
                    before: spans::line(before, old.start, old_labels, true, budget)?,
                    after: spans::line(after, new.start, new_labels, true, budget)?,
                });
            } else {
                for index in old {
                    budget.check()?;
                    lines.push(DiffLine::Removed(spans::line(
                        before,
                        index,
                        old_labels,
                        aligned[index].is_some(),
                        budget,
                    )?));
                }
                for index in new {
                    budget.check()?;
                    lines.push(DiffLine::Added(spans::line(
                        after,
                        index,
                        new_labels,
                        aligned_after[index],
                        budget,
                    )?));
                }
            }
        }
        let kind = classify::hunk(&lines, rewritten, budget)?;
        result.push(DiffHunk {
            before_start,
            after_start,
            lines,
            kind,
            scope: None,
        });
    }
    Ok(result)
}

fn fill_gaps(
    (before, after): (&Tree<'_>, &Tree<'_>),
    pairs: &[(usize, usize)],
    (moved_before, moved_after): (&[bool], &[bool]),
    budget: &mut Budget,
) -> Result<Vec<(usize, usize)>, FallbackReason> {
    let mut result = Vec::new();
    let (mut old, mut new) = (0, 0);
    for (a, b) in pairs
        .iter()
        .copied()
        .chain([(before.lines.len(), after.lines.len())])
    {
        budget.check()?;
        let left: Vec<_> = before.lines[old..a]
            .iter()
            .map(|range| before.source[range.clone()].trim())
            .collect();
        let right: Vec<_> = after.lines[new..b]
            .iter()
            .map(|range| after.source[range.clone()].trim())
            .collect();
        for op in capture_diff_slices(Algorithm::Patience, &left, &right) {
            if let DiffOp::Equal {
                old_index,
                new_index,
                len,
            } = op
            {
                for offset in 0..len {
                    budget.check()?;
                    let source = old + old_index + offset;
                    let target = new + new_index + offset;
                    if !moved_before[source] && !moved_after[target] {
                        result.push((source, target));
                    }
                }
            }
        }
        if a < before.lines.len() {
            result.push((a, b));
        }
        old = a + 1;
        new = b + 1;
    }
    Ok(result)
}

fn refine_pairs(
    syntax: Vec<(usize, usize)>,
    equal: Vec<(usize, usize)>,
    moves: &[MovePair],
    budget: &mut Budget,
) -> Result<Vec<(usize, usize)>, FallbackReason> {
    let mut result = Vec::new();
    let mut syntax = syntax.into_iter().peekable();
    let (mut old, mut new) = (0, 0);
    for (a, b) in equal {
        budget.check()?;
        while let Some(&(source, target)) = syntax.peek() {
            if source >= a {
                break;
            }
            budget.check()?;
            syntax.next();
            if source >= old && target >= new && target < b {
                result.push((source, target));
            }
        }
        result.push((a, b));
        old = a + 1;
        new = b + 1;
    }
    for (source, target) in syntax {
        budget.check()?;
        if source >= old && target >= new {
            result.push((source, target));
        }
    }
    let mut relocated = BTreeMap::new();
    for movement in moves {
        for (old, new) in movement
            .before_lines
            .clone()
            .zip(movement.after_lines.clone())
        {
            budget.check()?;
            relocated.insert(old - 1, new - 1);
        }
    }
    result.retain(|(old, new)| relocated.get(old) != Some(new));
    Ok(result)
}

fn line_pairs(
    before: &Tree<'_>,
    after: &Tree<'_>,
    map: &Mapping,
    moves: &Moves,
    budget: &mut Budget,
) -> Result<Vec<(usize, usize)>, FallbackReason> {
    let mut votes = vec![BTreeMap::<usize, usize>::new(); before.lines.len()];
    for (index, token) in before.tokens.iter().enumerate() {
        budget.check()?;
        let Some(target) = map.before[token.node] else {
            continue;
        };
        let old = &before.nodes[token.node];
        let new = &after.nodes[target];
        if moves.before[index].is_some() || moves.after[new.tokens.start].is_some() {
            continue;
        }
        let old_line = before.line_at(old.bytes.start);
        let new_line = after.line_at(new.bytes.start);
        *votes[old_line].entry(new_line).or_default() += if old.punct { 1 } else { 2 };
    }
    let mut pairs = Vec::new();
    for (before, votes) in votes.into_iter().enumerate() {
        budget.check()?;
        let mut best = None;
        for (after, count) in votes {
            budget.check()?;
            if best.is_none_or(|(_, score)| count > score) {
                best = Some((after, count));
            }
        }
        if let Some((after, _)) = best {
            pairs.push((before, after));
        }
    }
    let targets: Vec<_> = pairs.iter().map(|&(_, after)| after).collect();
    let mut result = Vec::new();
    for index in lis(&targets, budget)? {
        budget.check()?;
        result.push(pairs[index]);
    }
    Ok(result)
}

fn replace(old_index: usize, old_len: usize, new_index: usize, new_len: usize) -> DiffOp {
    match (old_len, new_len) {
        (0, _) => DiffOp::Insert {
            old_index,
            new_index,
            new_len,
        },
        (_, 0) => DiffOp::Delete {
            old_index,
            old_len,
            new_index,
        },
        _ => DiffOp::Replace {
            old_index,
            old_len,
            new_index,
            new_len,
        },
    }
}

fn push_equal(ops: &mut Vec<DiffOp>, old: usize, new: usize) {
    if let Some(DiffOp::Equal {
        old_index,
        new_index,
        len,
    }) = ops.last_mut()
        && *old_index + *len == old
        && *new_index + *len == new
    {
        *len += 1;
    } else {
        ops.push(DiffOp::Equal {
            old_index: old,
            new_index: new,
            len: 1,
        });
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;
    use workcell_source_languages::Language;

    use super::{
        Budget, DiffLine, Mapping, Moves, Tree, aligned_hunks, baseline_pairs, hunks, refine_pairs,
    };
    use crate::syntax::Grammar;
    use crate::{MoveId, MovePair, SpanKind, compute_hunks};

    const PARSE: &str = "the minimal line-alignment input must parse";
    const ALIGN: &str = "equal lines without token anchors must stay unchanged";
    const FLOOR: &str = "syntax pairs may refine, but never cross, protected line pairs";

    #[test_case("old();\n};\n\n", "new();\n};\n\n", 2; "punctuation_and_blank")]
    #[test_case("old();\n\n", "new();\nextra();\n\n", 1; "unequal_gap_with_equal_suffix")]
    #[test_case("old();\n#[test]\n#[ignore]\n", "new();\n#[test]\n#[ignore]\n", 2; "duplicate_attributes")]
    fn equal_gap_lines_stay_unchanged(before: &str, after: &str, unchanged: usize) {
        let mut budget = Budget::deterministic();
        let before =
            Tree::parse(before, Grammar::Language(Language::Rust), &mut budget).expect(PARSE);
        let after =
            Tree::parse(after, Grammar::Language(Language::Rust), &mut budget).expect(PARSE);
        let map = Mapping {
            before: vec![None; before.nodes.len()],
            after: vec![None; after.nodes.len()],
            identical: false,
        };
        let mut moves = Moves {
            before: vec![None; before.tokens.len()],
            after: vec![None; after.tokens.len()],
            pairs: Vec::new(),
            in_place: Vec::new(),
        };
        let hunks = hunks(&before, &after, &map, &mut moves, &mut budget).expect(ALIGN);
        assert_eq!(
            hunks
                .iter()
                .flat_map(|hunk| &hunk.lines)
                .filter(|line| matches!(line, DiffLine::Unchanged(_)))
                .count(),
            unchanged,
            "{ALIGN}"
        );
    }

    #[test_case(&[(0, 3), (1, 4), (2, 5)], &[(1, 1), (3, 3)], &[(1, 1), (3, 3)]; "crossing_anchors")]
    #[test_case(&[(0, 0), (2, 3), (4, 5)], &[(1, 1), (3, 4)], &[(0, 0), (1, 1), (2, 3), (3, 4), (4, 5)]; "compatible_refinements")]
    #[test_case(&[(0, 0), (1, 1)], &[(0, 0), (1, 1)], &[(0, 0), (1, 1)]; "duplicate_anchors")]
    fn line_pairs_bound_syntax_refinements(
        syntax: &[(usize, usize)],
        equal: &[(usize, usize)],
        expected: &[(usize, usize)],
    ) {
        let actual = refine_pairs(
            syntax.to_vec(),
            equal.to_vec(),
            &[],
            &mut Budget::deterministic(),
        )
        .expect(FLOOR);
        assert_eq!(actual, expected, "{FLOOR}");
    }

    #[test_case("fn one() {}\nfn two() {}\nfn three() {}\n"; "equal_pair_inside_a_move")]
    fn floor_does_not_anchor_moved_lines(source: &str) {
        let mut budget = Budget::deterministic();
        let tree =
            Tree::parse(source, Grammar::Language(Language::Rust), &mut budget).expect(PARSE);
        let mut old = vec![SpanKind::Plain; source.len()];
        let new = vec![SpanKind::Plain; source.len()];
        old[tree.lines[1].clone()].fill(SpanKind::Moved(MoveId(0)));
        let pairs = baseline_pairs(
            &compute_hunks(source, source),
            (&tree, &tree),
            (&old, &new),
            &mut budget,
        )
        .expect(FLOOR);
        assert_eq!(pairs, [(0, 0), (2, 2)], "{FLOOR}");
    }

    #[test_case(&[(0, 0), (1, 3), (2, 4), (3, 5), (4, 6)]; "reindented_move")]
    fn exact_moves_are_not_kept_as_reindented_pairs(syntax: &[(usize, usize)]) {
        let movement = MovePair {
            id: MoveId(0),
            before_lines: 2..5,
            after_lines: 4..7,
        };
        let pairs = refine_pairs(
            syntax.to_vec(),
            vec![(0, 0), (4, 6)],
            &[movement],
            &mut Budget::deterministic(),
        )
        .expect(FLOOR);
        assert_eq!(pairs, [(0, 0), (4, 6)], "{FLOOR}");
    }

    #[test_case("fn f() {}", "    fn f() {}"; "unmarked_edge_of_move_range")]
    fn whitespace_pairs_do_not_inherit_a_neighboring_move(before: &str, after: &str) {
        let mut budget = Budget::deterministic();
        let before =
            Tree::parse(before, Grammar::Language(Language::Rust), &mut budget).expect(PARSE);
        let after =
            Tree::parse(after, Grammar::Language(Language::Rust), &mut budget).expect(PARSE);
        let old = vec![SpanKind::Changed; before.source.len()];
        let new = vec![SpanKind::Changed; after.source.len()];
        let hunks = aligned_hunks(
            (&before, &after),
            (&old, &new),
            (&[true], &[true]),
            &[(0, 0)],
            &mut budget,
        )
        .expect(FLOOR);
        assert!(
            matches!(hunks[0].lines.as_slice(), [DiffLine::Reindented { .. }]),
            "{FLOOR}"
        );
    }
}
