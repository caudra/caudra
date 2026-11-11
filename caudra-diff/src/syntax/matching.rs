use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::num::NonZeroU16;

use super::budget::Budget;
use super::moves::lis;
use super::tree::Tree;
use crate::FallbackReason;

const MIN_HEIGHT: usize = 2;
const MAX_CANDIDATES: usize = 32;
const MAX_RECOVERY_CHILDREN: usize = 2000;
const MIN_DICE: f64 = 0.5;
const MIN_UPDATE_RATIO: f64 = 0.5;
const MAX_KEY_BYTES: usize = 256;
const MIN_REPEATS: usize = 2;

pub(super) struct Mapping {
    pub before: Vec<Option<usize>>,
    pub after: Vec<Option<usize>>,
    pub identical: bool,
}

impl Mapping {
    fn pair(&mut self, before: usize, after: usize) {
        if self.before[before].is_none() && self.after[after].is_none() {
            self.before[before] = Some(after);
            self.after[after] = Some(before);
        }
    }

    fn subtree(
        &mut self,
        before: &Tree<'_>,
        a: usize,
        b: usize,
        budget: &mut Budget,
    ) -> Result<(), FallbackReason> {
        for offset in 0..before.nodes[a].end - a {
            budget.check()?;
            if self.before[a + offset].is_some_and(|target| target != b + offset)
                || self.after[b + offset].is_some_and(|source| source != a + offset)
            {
                return Ok(());
            }
        }
        for offset in 0..before.nodes[a].end - a {
            budget.check()?;
            self.pair(a + offset, b + offset);
        }
        Ok(())
    }
}

pub(super) fn match_trees(
    before: &Tree<'_>,
    after: &Tree<'_>,
    budget: &mut Budget,
) -> Result<Mapping, FallbackReason> {
    let mut map = Mapping {
        before: vec![None; before.nodes.len()],
        after: vec![None; after.nodes.len()],
        identical: false,
    };
    if before.isomorphic(0, after, 0, budget)? {
        map.subtree(before, 0, 0, budget)?;
        map.identical = true;
        return Ok(map);
    }
    map.pair(0, 0);
    let a = before.children(0);
    let b = after.children(0);
    for reverse in [false, true] {
        for offset in 0..a.len().min(b.len()) {
            budget.check()?;
            let a = a[if reverse {
                a.len() - offset - 1
            } else {
                offset
            }];
            let b = b[if reverse {
                b.len() - offset - 1
            } else {
                offset
            }];
            if map.before[a].is_some() || map.after[b].is_some() {
                break;
            }
            if before.nodes[a].error
                || after.nodes[b].error
                || !before.isomorphic(a, after, b, budget)?
            {
                break;
            }
            map.subtree(before, a, b, budget)?;
        }
    }
    named_containers(before, after, &mut map, budget)?;
    top_down(before, after, &mut map, budget)?;
    let mut unmatched = 0;
    for node in map.before.iter().chain(&map.after) {
        budget.check()?;
        unmatched += usize::from(node.is_none());
    }
    budget.cost.unmatched_nodes = unmatched;
    if unmatched > budget.match_nodes {
        return Err(FallbackReason::MatchNodes);
    }
    bottom_up(before, after, &mut map, budget)?;
    recover(before, after, &mut map, budget)?;
    if before.nodes[0].error || after.nodes[0].error {
        recover_error_tokens(before, after, &mut map, budget)?;
    }
    Ok(map)
}

type Index = BTreeMap<(u16, u64), Vec<usize>>;

fn named_containers(
    before: &Tree<'_>,
    after: &Tree<'_>,
    map: &mut Mapping,
    budget: &mut Budget,
) -> Result<(), FallbackReason> {
    for id in 0..before.nodes.len() {
        budget.check()?;
        let Some(target) = map.before[id] else {
            continue;
        };
        let mut left = BTreeMap::new();
        let mut right = BTreeMap::new();
        for (tree, parent, names) in [(before, id, &mut left), (after, target, &mut right)] {
            for &child in tree.children(parent) {
                budget.check()?;
                let node = &tree.nodes[child];
                if let Some(name) = &node.name {
                    names
                        .entry((node.kind, &tree.source[name.clone()]))
                        .and_modify(|value| *value = None)
                        .or_insert(Some(child));
                }
            }
        }
        for (name, source) in left {
            budget.check()?;
            if let Some(source) = source
                && let Some(&Some(target)) = right.get(&name)
            {
                map.pair(source, target);
            }
        }
    }
    Ok(())
}

fn index(tree: &Tree<'_>, budget: &mut Budget) -> Result<Index, FallbackReason> {
    let mut result = Index::new();
    for (id, node) in tree.nodes.iter().enumerate() {
        budget.check()?;
        if !node.error && node.height >= MIN_HEIGHT {
            result.entry((node.kind, node.hash)).or_default().push(id);
        }
    }
    Ok(result)
}

fn top_down(
    before: &Tree<'_>,
    after: &Tree<'_>,
    map: &mut Mapping,
    budget: &mut Budget,
) -> Result<(), FallbackReason> {
    let own = index(before, budget)?;
    let other = index(after, budget)?;
    let mut order: Vec<_> = (0..before.nodes.len()).collect();
    order.sort_unstable_by_key(|&id| {
        (
            Reverse(before.nodes[id].height),
            Reverse(before.nodes[id].end - id),
            id,
        )
    });
    for id in order {
        budget.check()?;
        let node = &before.nodes[id];
        if map.before[id].is_some() || node.error || node.height < MIN_HEIGHT {
            continue;
        }
        let key = (node.kind, node.hash);
        let Some(candidates) = other.get(&key) else {
            continue;
        };
        let duplicates = own[&key].len() > 1 || candidates.len() > 1;
        if candidates.len() > MAX_CANDIDATES || (duplicates && own[&key].len() != candidates.len())
        {
            continue;
        }
        let mut ranked = Vec::new();
        for &candidate in candidates {
            budget.check()?;
            if map.after[candidate].is_some() {
                continue;
            }
            let target = &after.nodes[candidate];
            let same_parent = node.parent.and_then(|parent| map.before[parent]) == target.parent;
            if node.field.is_some()
                && node
                    .parent
                    .is_some_and(|parent| map.before[parent].is_some())
                && !same_parent
            {
                continue;
            }
            if duplicates && !same_parent {
                continue;
            }
            if !before.isomorphic(id, after, candidate, budget)? {
                continue;
            }
            let position = (id * after.nodes.len()).abs_diff(candidate * before.nodes.len());
            ranked.push((
                !same_parent,
                node.field != target.field,
                position,
                candidate,
            ));
        }
        ranked.sort_unstable();
        if let Some(&(_, _, _, candidate)) = ranked.first() {
            if ranked.len() > 1
                && ranked[0].0 == ranked[1].0
                && ranked[0].1 == ranked[1].1
                && ranked[0].2 == ranked[1].2
            {
                continue;
            }
            map.subtree(before, id, candidate, budget)?;
        }
    }
    Ok(())
}

fn bottom_up(
    before: &Tree<'_>,
    after: &Tree<'_>,
    map: &mut Mapping,
    budget: &mut Budget,
) -> Result<(), FallbackReason> {
    for id in (1..before.nodes.len()).rev() {
        budget.check()?;
        let node = &before.nodes[id];
        if map.before[id].is_some() || node.children.is_empty() || node.error {
            continue;
        }
        let mut counts = BTreeMap::<usize, usize>::new();
        for descendant in id + 1..node.end {
            budget.check()?;
            let Some(target) = map.before[descendant] else {
                continue;
            };
            let mut ancestor = after.nodes[target].parent;
            while let Some(candidate) = ancestor {
                budget.check()?;
                let target = &after.nodes[candidate];
                if map.after[candidate].is_none() && target.kind == node.kind && !target.error {
                    if node.field.is_some()
                        && node
                            .parent
                            .and_then(|parent| map.before[parent])
                            .is_some_and(|parent| Some(parent) != target.parent)
                    {
                        ancestor = target.parent;
                        continue;
                    }
                    *counts.entry(candidate).or_default() += 1;
                }
                ancestor = target.parent;
            }
        }
        let mut best = None;
        let mut score = MIN_DICE;
        let mut tied = false;
        for (candidate, common) in counts {
            budget.check()?;
            let total = node.end - id - 1 + after.nodes[candidate].end - candidate - 1;
            let dice = 2.0 * common as f64 / total.max(1) as f64;
            if dice >= score {
                if dice > score || best.is_none() {
                    best = Some(candidate);
                    score = dice;
                    tied = false;
                } else {
                    tied = true;
                }
            }
        }
        if let Some(candidate) = best.filter(|_| !tied) {
            map.pair(id, candidate);
        }
    }
    Ok(())
}

fn recover(
    before: &Tree<'_>,
    after: &Tree<'_>,
    map: &mut Mapping,
    budget: &mut Budget,
) -> Result<(), FallbackReason> {
    // Preorder makes a newly mapped child's recovery happen after its parent.
    for id in 0..before.nodes.len() {
        budget.check()?;
        let Some(target) = map.before[id] else {
            continue;
        };
        let a = before.children(id);
        let b = after.children(target);
        let mut left = Vec::new();
        let mut right = Vec::new();
        for &child in a {
            budget.check()?;
            if map.before[child].is_none() {
                left.push(child);
            }
        }
        for &child in b {
            budget.check()?;
            if map.after[child].is_none() {
                right.push(child);
            }
        }
        let left_keys: Vec<_> = left
            .iter()
            .map(|&id| (before.nodes[id].kind, before.nodes[id].hash))
            .collect();
        let right_keys: Vec<_> = right
            .iter()
            .map(|&id| (after.nodes[id].kind, after.nodes[id].hash))
            .collect();
        let pairs = lcs(&left_keys, &right_keys, budget)?;
        let (mut old, mut new) = (0, 0);
        for (x, y) in pairs.into_iter().chain([(left.len(), right.len())]) {
            budget.check()?;
            anchored(before, after, &left[old..x], &right[new..y], map, budget)?;
            if x < left.len() {
                let (a, b) = (left[x], right[y]);
                if before.isomorphic(a, after, b, budget)?
                    && !before.nodes[a].error
                    && !after.nodes[b].error
                {
                    map.subtree(before, a, b, budget)?;
                } else if before.nodes[a].children.is_empty()
                    && after.nodes[b].children.is_empty()
                    && before.text(a) == after.text(b)
                {
                    map.pair(a, b);
                }
            }
            old = x + 1;
            new = y + 1;
        }
    }
    Ok(())
}

/// Pairs the siblings that share a leading key no other sibling in the gap
/// has, such as a table row's first cell, a match arm's pattern or a map key,
/// keeping the longest run in the same order on both sides, then recovers the
/// stretches between those anchors by similarity. An inserted row then cannot
/// shift the pairing of the rows after it. A key pair out of that order still
/// pairs, as a move, when its tokens are similar. A gap costs `n log n` in its
/// siblings, with keys capped at [`MAX_KEY_BYTES`].
fn anchored(
    before: &Tree<'_>,
    after: &Tree<'_>,
    left: &[usize],
    right: &[usize],
    map: &mut Mapping,
    budget: &mut Budget,
) -> Result<(), FallbackReason> {
    let left_keys = leading_keys(before, left, budget)?;
    let right_keys = leading_keys(after, right, budget)?;
    let mut anchors = Vec::new();
    for (key, source) in left_keys {
        budget.check()?;
        if let Some(source) = source
            && let Some(&Some(target)) = right_keys.get(&key)
        {
            anchors.push((source, target));
        }
    }
    if anchors.is_empty() {
        return updates(before, after, left, right, map, budget);
    }
    anchors.sort_unstable();
    let targets: Vec<_> = anchors.iter().map(|&(_, target)| target).collect();
    let mut in_order = vec![false; anchors.len()];
    for index in lis(&targets, budget)? {
        in_order[index] = true;
    }
    for (&(x, y), &ordered) in anchors.iter().zip(&in_order) {
        budget.check()?;
        if ordered || similarity(before, left[x], after, right[y], budget)? >= MIN_DICE {
            map.pair(left[x], right[y]);
        }
    }
    let (mut old, mut new) = (0, 0);
    for (&(x, y), _) in anchors
        .iter()
        .zip(&in_order)
        .filter(|&(_, &ordered)| ordered)
    {
        gap(before, after, &left[old..x], &right[new..y], map, budget)?;
        old = x + 1;
        new = y + 1;
    }
    gap(before, after, &left[old..], &right[new..], map, budget)
}

/// Recovers the siblings of a stretch between anchors that no crossing anchor
/// claimed.
fn gap(
    before: &Tree<'_>,
    after: &Tree<'_>,
    left: &[usize],
    right: &[usize],
    map: &mut Mapping,
    budget: &mut Budget,
) -> Result<(), FallbackReason> {
    let left = unmapped(left, &map.before, budget)?;
    let right = unmapped(right, &map.after, budget)?;
    updates(before, after, &left, &right, map, budget)
}

fn unmapped(
    nodes: &[usize],
    mapped: &[Option<usize>],
    budget: &mut Budget,
) -> Result<Vec<usize>, FallbackReason> {
    let mut result = Vec::with_capacity(nodes.len());
    for &node in nodes {
        budget.check()?;
        if mapped[node].is_none() {
            result.push(node);
        }
    }
    Ok(result)
}

type LeadingKey<'a> = (u16, Option<NonZeroU16>, u16, &'a str);

/// Each sibling's first named child's text, bounded in length, mapped to the
/// sibling's position when no other sibling shares it. Only siblings whose
/// kind repeats count: a lone statement has no row to be confused with.
fn leading_keys<'a>(
    tree: &'a Tree<'_>,
    siblings: &[usize],
    budget: &mut Budget,
) -> Result<BTreeMap<LeadingKey<'a>, Option<usize>>, FallbackReason> {
    let mut kinds = BTreeMap::<_, usize>::new();
    for &sibling in siblings {
        budget.check()?;
        let node = &tree.nodes[sibling];
        *kinds.entry((node.kind, node.field)).or_default() += 1;
    }
    let mut keys = BTreeMap::new();
    for (position, &sibling) in siblings.iter().enumerate() {
        budget.check()?;
        let node = &tree.nodes[sibling];
        if node.error || kinds[&(node.kind, node.field)] < MIN_REPEATS {
            continue;
        }
        let mut first = None;
        for &child in tree.children(sibling) {
            budget.check()?;
            if tree.nodes[child].named {
                first = Some(child);
                break;
            }
        }
        let Some(first) = first else {
            continue;
        };
        let text = tree.text(first).trim();
        if text.is_empty() || text.len() > MAX_KEY_BYTES {
            continue;
        }
        keys.entry((node.kind, node.field, tree.nodes[first].kind, text))
            .and_modify(|value| *value = None)
            .or_insert(Some(position));
    }
    Ok(keys)
}

fn updates(
    before: &Tree<'_>,
    after: &Tree<'_>,
    left: &[usize],
    right: &[usize],
    map: &mut Mapping,
    budget: &mut Budget,
) -> Result<(), FallbackReason> {
    let mut next = 0;
    for &a in left {
        budget.check()?;
        let old = &before.nodes[a];
        let mut candidates = Vec::new();
        for (offset, &b) in right.iter().enumerate().skip(next).take(MAX_CANDIDATES) {
            budget.check()?;
            let new = &after.nodes[b];
            if old.kind != new.kind || old.field != new.field || old.error || new.error {
                continue;
            }
            if old.children.is_empty() != new.children.is_empty() {
                continue;
            }
            if old.children.is_empty() {
                let a: Vec<_> = before.text(a).chars().collect();
                let b: Vec<_> = after.text(b).chars().collect();
                let common = lcs(&a, &b, budget)?.len();
                if (2 * common) as f64 / ((a.len() + b.len()).max(1) as f64) < MIN_UPDATE_RATIO {
                    continue;
                }
            }
            candidates.push((offset, b));
            if old.children.is_empty() {
                break;
            }
        }
        let mut best = candidates.first().copied();
        if candidates.len() > 1 {
            let tokens = token_counts(before, a, budget)?;
            let mut best_score = 0.0;
            for &(offset, b) in &candidates {
                let other = token_counts(after, b, budget)?;
                let score = dice(&tokens, &other, budget)?;
                if score > best_score {
                    best_score = score;
                    best = Some((offset, b));
                }
            }
        }
        if let Some((offset, b)) = best {
            map.pair(a, b);
            next = offset + 1;
        }
    }
    Ok(())
}

fn similarity(
    before: &Tree<'_>,
    a: usize,
    after: &Tree<'_>,
    b: usize,
    budget: &mut Budget,
) -> Result<f64, FallbackReason> {
    let tokens = token_counts(before, a, budget)?;
    let other = token_counts(after, b, budget)?;
    dice(&tokens, &other, budget)
}

type TokenCounts<'a> = BTreeMap<(u16, &'a str), usize>;

fn dice(
    tokens: &TokenCounts<'_>,
    other: &TokenCounts<'_>,
    budget: &mut Budget,
) -> Result<f64, FallbackReason> {
    let mut common = 0;
    for (token, &count) in tokens {
        budget.check()?;
        common += count.min(other.get(token).copied().unwrap_or_default());
    }
    let total = tokens.values().sum::<usize>() + other.values().sum::<usize>();
    Ok((2 * common) as f64 / total.max(1) as f64)
}

fn token_counts<'a>(
    tree: &'a Tree<'_>,
    node: usize,
    budget: &mut Budget,
) -> Result<TokenCounts<'a>, FallbackReason> {
    let mut counts = BTreeMap::new();
    for index in tree.nodes[node].tokens.clone() {
        budget.check()?;
        let token = tree.token_node(index);
        let text = tree.text(tree.tokens[index].node);
        if !token.punct && !text.trim().is_empty() {
            *counts.entry((token.kind, text)).or_default() += 1;
        }
    }
    Ok(counts)
}

pub(super) fn lcs<T: Eq>(
    left: &[T],
    right: &[T],
    budget: &mut Budget,
) -> Result<Vec<(usize, usize)>, FallbackReason> {
    let mut suffix = 0;
    while suffix < left.len().min(right.len())
        && left[left.len() - suffix - 1] == right[right.len() - suffix - 1]
    {
        budget.check()?;
        suffix += 1;
    }
    let mut prefix = 0;
    while prefix < left.len().min(right.len()) - suffix && left[prefix] == right[prefix] {
        budget.check()?;
        prefix += 1;
    }
    let mut pairs: Vec<_> = (0..prefix).map(|index| (index, index)).collect();
    let left = &left[prefix..left.len() - suffix];
    let right = &right[prefix..right.len() - suffix];
    let width = right.len() + 1;
    let cells = (left.len() + 1).saturating_mul(width);
    if cells <= (MAX_RECOVERY_CHILDREN + 1).pow(2) {
        let mut lengths = vec![0_u32; cells];
        for a in (0..left.len()).rev() {
            budget.check()?;
            for b in (0..right.len()).rev() {
                budget.check()?;
                lengths[a * width + b] = if left[a] == right[b] {
                    1 + lengths[(a + 1) * width + b + 1]
                } else {
                    lengths[(a + 1) * width + b].max(lengths[a * width + b + 1])
                };
            }
        }
        let (mut a, mut b) = (0, 0);
        while a < left.len() && b < right.len() {
            budget.check()?;
            if left[a] == right[b] {
                pairs.push((prefix + a, prefix + b));
                a += 1;
                b += 1;
            } else if lengths[(a + 1) * width + b] >= lengths[a * width + b + 1] {
                a += 1;
            } else {
                b += 1;
            }
        }
    }
    for offset in 0..suffix {
        budget.check()?;
        pairs.push((prefix + left.len() + offset, prefix + right.len() + offset));
    }
    Ok(pairs)
}

fn recover_error_tokens(
    before: &Tree<'_>,
    after: &Tree<'_>,
    map: &mut Mapping,
    budget: &mut Budget,
) -> Result<(), FallbackReason> {
    let mut left = Vec::new();
    let mut right = Vec::new();
    for (tree, mapped, tokens) in [
        (before, &map.before, &mut left),
        (after, &map.after, &mut right),
    ] {
        for token in &tree.tokens {
            budget.check()?;
            if mapped[token.node].is_none() {
                tokens.push(token.node);
            }
        }
    }
    let a: Vec<_> = left.iter().map(|&id| before.text(id)).collect();
    let b: Vec<_> = right.iter().map(|&id| after.text(id)).collect();
    let pairs = lcs(&a, &b, budget)?;
    for (a, b) in pairs {
        budget.check()?;
        map.pair(left[a], right[b]);
    }
    Ok(())
}
