use std::collections::BTreeMap;
use std::ops::Range;

use super::budget::Budget;
use super::matching::Mapping;
use super::tree::Tree;
use crate::{FallbackReason, MoveId, MovePair};

const MIN_MOVED_TOKENS: usize = 6;

pub(super) struct Moves {
    pub before: Vec<Option<MoveId>>,
    pub after: Vec<Option<MoveId>>,
    pub pairs: Vec<MovePair>,
}

struct Block {
    before: Range<usize>,
    after: Range<usize>,
}

pub(super) fn detect(
    before: &Tree<'_>,
    after: &Tree<'_>,
    map: &Mapping,
    budget: &mut Budget,
) -> Result<Moves, FallbackReason> {
    let mut result = Moves {
        before: vec![None; before.tokens.len()],
        after: vec![None; after.tokens.len()],
        pairs: Vec::new(),
    };
    if map.identical {
        return Ok(result);
    }
    let mut token_pairs = Vec::new();
    for (index, token) in before.tokens.iter().enumerate() {
        budget.check()?;
        let node = &before.nodes[token.node];
        if node.punct || node.error || before.text(token.node).trim().is_empty() {
            continue;
        }
        if let Some(target) = map.before[token.node]
            && before.text(token.node) == after.text(target)
        {
            token_pairs.push((index, after.nodes[target].tokens.start));
        }
    }
    let indices: Vec<_> = token_pairs.iter().map(|&(_, target)| target).collect();
    let stable = lis(&indices, budget)?;
    let mut in_order = vec![false; before.tokens.len()];
    for index in stable {
        budget.check()?;
        in_order[token_pairs[index].0] = true;
    }
    let own_counts = frequencies(before, budget)?;
    let other_counts = frequencies(after, budget)?;
    let mut blocks: Vec<Block> = Vec::new();
    let mut covered = 0;
    for (id, node) in before.nodes.iter().enumerate().skip(1) {
        budget.check()?;
        if id < covered || node.children.is_empty() || node.error || node.tokens.is_empty() {
            continue;
        }
        let Some(target) = map.before[id] else {
            continue;
        };
        let other = &after.nodes[target];
        if other.error || other.tokens.is_empty() {
            continue;
        }
        let mut ancestor = other.parent;
        let mut cross_parent = false;
        while let Some(parent) = ancestor {
            budget.check()?;
            if let Some(original) = map.after[parent] {
                cross_parent = Some(original) != node.parent;
                break;
            }
            ancestor = after.nodes[parent].parent;
        }
        let (mut substantive, mut kept, mut displaced) = (0, 0, 0);
        for token in node.tokens.clone() {
            budget.check()?;
            let leaf = before.tokens[token].node;
            if before.nodes[leaf].punct || before.text(leaf).trim().is_empty() {
                continue;
            }
            substantive += 1;
            if let Some(pair) = map.before[leaf]
                && before.text(leaf) == after.text(pair)
            {
                if in_order[token] {
                    kept += 1;
                } else {
                    displaced += 1;
                }
            }
        }
        if !cross_parent && (kept > 0 || displaced == 0) {
            continue;
        }
        if substantive < MIN_MOVED_TOKENS
            && !(whole_lines(before, &node.bytes) && whole_lines(after, &other.bytes))
        {
            continue;
        }
        if own_counts[&(node.kind, node.hash)] != 1 || other_counts[&(other.kind, other.hash)] != 1
        {
            continue;
        }
        covered = node.end;
        match blocks.last_mut() {
            Some(last)
                if last.before.end == node.tokens.start && last.after.end == other.tokens.start =>
            {
                last.before.end = node.tokens.end;
                last.after.end = other.tokens.end;
            }
            _ => blocks.push(Block {
                before: node.tokens.clone(),
                after: other.tokens.clone(),
            }),
        }
    }
    for block in blocks {
        budget.check()?;
        let id = MoveId(result.pairs.len() as u32);
        let mut overlaps = false;
        for token in block.after.clone() {
            budget.check()?;
            overlaps |= result.after[token].is_some();
        }
        if overlaps {
            continue;
        }
        let mut marked = false;
        for token in block.before.clone() {
            budget.check()?;
            if let Some(target) = map.before[before.tokens[token].node] {
                let target = after.nodes[target].tokens.start;
                if block.after.contains(&target) {
                    result.before[token] = Some(id);
                    result.after[target] = Some(id);
                    marked = true;
                }
            }
        }
        if !marked {
            continue;
        }
        result.pairs.push(MovePair {
            id,
            before_lines: line_range(before, &block.before),
            after_lines: line_range(after, &block.after),
        });
    }
    Ok(result)
}

fn frequencies(
    tree: &Tree<'_>,
    budget: &mut Budget,
) -> Result<BTreeMap<(u16, u64), usize>, FallbackReason> {
    let mut counts = BTreeMap::new();
    for node in &tree.nodes {
        budget.check()?;
        *counts.entry((node.kind, node.hash)).or_default() += 1;
    }
    Ok(counts)
}

fn whole_lines(tree: &Tree<'_>, bytes: &Range<usize>) -> bool {
    let start = &tree.lines[tree.line_at(bytes.start)];
    let end = &tree.lines[tree.line_at(bytes.end.saturating_sub(1))];
    tree.source[start.start..bytes.start].trim().is_empty()
        && tree.source[bytes.end.min(end.end)..end.end]
            .trim()
            .is_empty()
}

fn line_range(tree: &Tree<'_>, tokens: &Range<usize>) -> Range<usize> {
    tree.line_at(tree.token_node(tokens.start).bytes.start) + 1
        ..tree.line_at(tree.token_node(tokens.end - 1).bytes.end.saturating_sub(1)) + 2
}

pub(super) fn lis(values: &[usize], budget: &mut Budget) -> Result<Vec<usize>, FallbackReason> {
    let mut tails: Vec<usize> = Vec::new();
    let mut previous = vec![None; values.len()];
    for (index, value) in values.iter().enumerate() {
        budget.check()?;
        let position = tails.partition_point(|&tail| values[tail] < *value);
        if position > 0 {
            previous[index] = Some(tails[position - 1]);
        }
        if position == tails.len() {
            tails.push(index);
        } else {
            tails[position] = index;
        }
    }
    let mut sequence = Vec::with_capacity(tails.len());
    let mut current = tails.last().copied();
    while let Some(index) = current {
        budget.check()?;
        sequence.push(index);
        current = previous[index];
    }
    sequence.reverse();
    Ok(sequence)
}

#[cfg(test)]
mod tests {
    use test_case::test_case;
    use workcell_source_languages::Language;

    use super::{Budget, Tree, detect};
    use crate::syntax::{Grammar, matching};

    const PARSE: &str = "move fixture must parse";
    const RECIPROCAL: &str = "a move marker must identify the token's mapped counterpart";

    #[test_case("fn a() { first(); }\nfn b() { second(); }\n", "fn b() { second(); }\nfn a() { first(); }\n"; "conflicting_container_and_leaf_matches")]
    fn move_tokens_agree_with_their_counterparts(before: &str, after: &str) {
        let mut budget = Budget::deterministic();
        let before =
            Tree::parse(before, Grammar::Language(Language::Rust), &mut budget).expect(PARSE);
        let after =
            Tree::parse(after, Grammar::Language(Language::Rust), &mut budget).expect(PARSE);
        let mut map = matching::match_trees(&before, &after, &mut budget).expect(PARSE);
        let old = before.children(0);
        let new = after.children(0);
        for index in 0..old.len() {
            map.before[old[index]] = Some(new[index]);
            map.after[new[index]] = Some(old[index]);
        }
        let moves = detect(&before, &after, &map, &mut budget).expect(RECIPROCAL);
        for (index, movement) in moves.before.iter().enumerate() {
            if let Some(id) = movement {
                let target = map.before[before.tokens[index].node].expect(RECIPROCAL);
                assert_eq!(
                    moves.after[after.nodes[target].tokens.start],
                    Some(*id),
                    "{RECIPROCAL}"
                );
            }
        }
    }
}
