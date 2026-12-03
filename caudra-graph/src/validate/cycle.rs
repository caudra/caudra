//! Cycle search over one relation, deterministic and bounded.

use std::collections::{BTreeMap, HashMap};

/// The most cycles reported per relation, so a badly tangled file stays cheap to check.
pub(super) const MAX_CYCLES: usize = 16;

/// One edge of a relation and the record that states it.
pub(super) struct Edge<'a> {
    pub from: &'a str,
    pub to: &'a str,
    pub record: &'a str,
}

#[derive(Clone, Copy)]
enum Visit {
    OnPath(usize),
    Done,
}

/// Up to [`MAX_CYCLES`] cycles, each as the records of its edges in walk order. Every cycle
/// holds at least one edge no earlier cycle holds.
pub(super) fn cycles<'a>(edges: &[Edge<'a>]) -> Vec<Vec<&'a str>> {
    let mut adjacency: BTreeMap<&str, Vec<(&str, &str)>> = BTreeMap::new();
    for edge in edges {
        adjacency
            .entry(edge.from)
            .or_default()
            .push((edge.to, edge.record));
    }
    for out in adjacency.values_mut() {
        out.sort_unstable();
    }
    let mut visits: HashMap<&str, Visit> = HashMap::new();
    let mut found = Vec::new();
    for &start in adjacency.keys() {
        if visits.contains_key(start) {
            continue;
        }
        visits.insert(start, Visit::OnPath(0));
        let mut stack = vec![(start, 0)];
        let mut path: Vec<&str> = Vec::new();
        while let Some(&(node, next)) = stack.last() {
            let out = adjacency.get(node).map_or(&[][..], Vec::as_slice);
            let Some(&(to, record)) = out.get(next) else {
                visits.insert(node, Visit::Done);
                stack.pop();
                path.pop();
                continue;
            };
            if let Some(top) = stack.last_mut() {
                top.1 += 1;
            }
            match visits.get(to).copied() {
                None => {
                    visits.insert(to, Visit::OnPath(stack.len()));
                    stack.push((to, 0));
                    path.push(record);
                }
                Some(Visit::OnPath(depth)) => {
                    let mut cycle = path[depth..].to_vec();
                    cycle.push(record);
                    found.push(cycle);
                    if found.len() == MAX_CYCLES {
                        return found;
                    }
                }
                Some(Visit::Done) => {}
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    fn edges<'a>(pairs: &[(&'a str, &'a str, &'a str)]) -> Vec<Edge<'a>> {
        pairs
            .iter()
            .map(|&(from, to, record)| Edge { from, to, record })
            .collect()
    }

    #[test_case(&[("a", "a", "e1")], &[&["e1"]] ; "self loop")]
    #[test_case(&[("a", "b", "e1"), ("b", "a", "e2")], &[&["e1", "e2"]] ; "two cycle")]
    #[test_case(&[("a", "b", "e1"), ("a", "c", "e2"), ("b", "d", "e3"), ("c", "d", "e4")], &[] ; "diamond")]
    #[test_case(&[("x", "a", "e0"), ("a", "b", "e1"), ("b", "c", "e2"), ("c", "a", "e3")], &[&["e1", "e2", "e3"]] ; "cycle reached through a tail")]
    #[test_case(&[("a", "b", "e1"), ("b", "a", "e2"), ("c", "d", "e3"), ("d", "c", "e4")], &[&["e1", "e2"], &["e3", "e4"]] ; "two separate cycles")]
    fn finds_cycles(pairs: &[(&str, &str, &str)], expected: &[&[&str]]) {
        assert_eq!(cycles(&edges(pairs)), expected);
    }

    #[test]
    fn reports_at_most_the_cap() {
        let names: Vec<String> = (0..MAX_CYCLES * 2)
            .map(|index| format!("n{index}"))
            .collect();
        let pairs: Vec<(&str, &str, &str)> = names
            .iter()
            .map(|name| (name.as_str(), name.as_str(), name.as_str()))
            .collect();
        assert_eq!(cycles(&edges(&pairs)).len(), MAX_CYCLES);
    }
}
