//! Neighbourhoods and shortest paths over the index's adjacency.
//!
//! Results name objects and links by their ids and are ordered by them, never by Grafeo's ids, so
//! a patched index and one built from the patched document answer alike.

use std::collections::{HashMap, HashSet};

use grafeo::NodeId;

use crate::adapter::GrafeoIndex;
use crate::error::IndexError;
use crate::{
    Direction, Filter, Hop, Length, MAX_DEPTH, MAX_HOPS, Neighbors, Page, Paths, ROUTE_COUNT_CAP,
    Routes, Step, Way,
};

const OUTGOING: [(grafeo::Direction, Way); 1] = [(grafeo::Direction::Outgoing, Way::Out)];
const INCOMING: [(grafeo::Direction, Way); 1] = [(grafeo::Direction::Incoming, Way::In)];
const BOTH: [(grafeo::Direction, Way); 2] = [
    (grafeo::Direction::Outgoing, Way::Out),
    (grafeo::Direction::Incoming, Way::In),
];

impl GrafeoIndex {
    pub(crate) fn traverse_neighbors(
        &self,
        request: &Neighbors<'_>,
    ) -> Result<Page<Hop>, IndexError> {
        if !(1..=MAX_DEPTH).contains(&request.depth) {
            return Err(IndexError::Depth(request.depth));
        }
        let names = self.via_names(&request.filter);
        let mut origins = HashSet::new();
        let mut hops = Vec::new();
        for origin in request.ids {
            if !origins.insert(origin) {
                continue;
            }
            let root = self.node(origin)?;
            let mut reached = HashSet::from([root]);
            let mut crossed = HashSet::new();
            let mut frontier = vec![root];
            for depth in 1..=request.depth {
                let mut level = Vec::new();
                for &node in &frontier {
                    level.extend(self.steps(node, &request.filter, &names)?);
                }
                level.sort_by(|left, right| left.1.cmp(&right.1));
                frontier.clear();
                for (other, step) in level {
                    if !crossed.insert(step.link.clone()) {
                        continue;
                    }
                    if reached.insert(other) {
                        frontier.push(other);
                    }
                    hops.push(Hop {
                        origin: origin.clone(),
                        depth,
                        step,
                    });
                }
            }
        }
        Ok(Page::of(hops, request.limit))
    }

    pub(crate) fn shortest_paths(
        &self,
        request: &Paths<'_>,
    ) -> Result<Page<Vec<Step>>, IndexError> {
        if !(1..=MAX_HOPS).contains(&request.max_hops) {
            return Err(IndexError::Hops(request.max_hops));
        }
        let from = self.node(request.from)?;
        let to = self.node(request.to)?;
        if from == to {
            return Ok(Page::of(vec![Vec::new()], request.limit));
        }
        let names = self.via_names(&request.filter);
        let mut distance = HashMap::from([(from, 0)]);
        let mut parents: HashMap<NodeId, Vec<(NodeId, Step)>> = HashMap::new();
        let mut discovered = Vec::new();
        let mut frontier = vec![from];
        for level in 1..=request.max_hops {
            if distance.contains_key(&to) || frontier.is_empty() {
                break;
            }
            let mut next = Vec::new();
            for &node in &frontier {
                for (other, step) in self.steps(node, &request.filter, &names)? {
                    let known = *distance.entry(other).or_insert_with(|| {
                        next.push(other);
                        level
                    });
                    if known == level {
                        parents.entry(other).or_default().push((node, step));
                    }
                }
            }
            discovered.extend_from_slice(&next);
            frontier = next;
        }
        if !distance.contains_key(&to) {
            return Ok(Page::of(Vec::new(), request.limit));
        }
        let mut counts = HashMap::from([(from, 1_usize)]);
        for node in &discovered {
            let count = parents[node]
                .iter()
                .map(|(parent, _)| counts.get(parent).copied().unwrap_or_default())
                .fold(0, usize::saturating_add);
            counts.insert(*node, count);
        }
        for steps in parents.values_mut() {
            steps.sort_by(|left, right| left.1.cmp(&right.1));
        }
        let mut paths = Vec::new();
        let mut stack = vec![(to, Vec::new())];
        while let Some((node, mut suffix)) = stack.pop() {
            if paths.len() == request.limit {
                break;
            }
            if node == from {
                suffix.reverse();
                paths.push(suffix);
                continue;
            }
            for (parent, step) in parents[&node].iter().rev() {
                let mut longer = suffix.clone();
                longer.push(step.clone());
                stack.push((*parent, longer));
            }
        }
        Ok(Page::counted(paths, counts[&to]))
    }

    pub(crate) fn simple_paths(&self, request: &Paths<'_>) -> Result<Routes, IndexError> {
        if !(1..=MAX_HOPS).contains(&request.max_hops) {
            return Err(IndexError::Hops(request.max_hops));
        }
        let from = self.node(request.from)?;
        let to = self.node(request.to)?;
        if from == to {
            return Ok(Routes {
                page: Page::of(vec![Vec::new()], request.limit),
                lengths: vec![Length { hops: 0, total: 1 }],
                exact: true,
            });
        }
        let names = self.via_names(&request.filter);
        let reverse = Filter {
            direction: match request.filter.direction {
                Direction::Out => Direction::In,
                Direction::In => Direction::Out,
                Direction::Both => Direction::Both,
            },
            ..request.filter
        };
        let mut left_to_target = HashMap::from([(to, 0)]);
        let mut frontier = vec![to];
        for level in 1..request.max_hops {
            let mut next = Vec::new();
            for &node in &frontier {
                for (other, _) in self.steps(node, &reverse, &names)? {
                    left_to_target.entry(other).or_insert_with(|| {
                        next.push(other);
                        level
                    });
                }
            }
            frontier = next;
        }
        let mut search = RouteSearch {
            index: self,
            filter: &request.filter,
            names: &names,
            left_to_target: &left_to_target,
            to,
            limit: request.limit,
            counted: 0,
            paths: Vec::new(),
        };
        let mut lengths = Vec::new();
        for hops in 1..=request.max_hops {
            let before = search.counted;
            search.walk(from, hops, &mut HashSet::from([from]), &mut Vec::new())?;
            if search.counted > before {
                lengths.push(Length {
                    hops,
                    total: search.counted - before,
                });
            }
        }
        Ok(Routes {
            exact: search.counted < ROUTE_COUNT_CAP,
            page: Page::counted(search.paths, search.counted),
            lengths,
        })
    }

    fn via_names<'a>(&'a self, filter: &'a Filter<'_>) -> Vec<&'a str> {
        filter
            .via
            .iter()
            .map(|id| self.link_type_name(id))
            .collect()
    }

    /// The links `filter` lets a walk cross from `node`, with the node each one reaches. A
    /// self-loop counts once when both directions are asked.
    fn steps(
        &self,
        node: NodeId,
        filter: &Filter<'_>,
        names: &[&str],
    ) -> Result<Vec<(NodeId, Step)>, IndexError> {
        let sides: &[(grafeo::Direction, Way)] = match filter.direction {
            Direction::Out => &OUTGOING,
            Direction::In => &INCOMING,
            Direction::Both => &BOTH,
        };
        let start = &self.nodes[&node];
        let mut steps = Vec::new();
        for &(side, way) in sides {
            let edges = self
                .graph
                .get_node_edges(node, side, names)
                .map_err(IndexError::engine)?;
            for (other, edge) in edges {
                if way == Way::In && other == node && filter.direction == Direction::Both {
                    continue;
                }
                let (Some(link), Some(end)) = (self.edges.get(&edge), self.nodes.get(&other))
                else {
                    continue;
                };
                if filter.active.is_some_and(|active| !active(&link.id)) {
                    continue;
                }
                steps.push((
                    other,
                    Step {
                        start: start.clone(),
                        link: link.id.clone(),
                        link_type: link.link_type.clone(),
                        way,
                        end: end.clone(),
                    },
                ));
            }
        }
        Ok(steps)
    }
}

/// A depth-first walk for paths of one length, which steps only to objects that can still reach
/// the target in the hops left.
struct RouteSearch<'a> {
    index: &'a GrafeoIndex,
    filter: &'a Filter<'a>,
    names: &'a [&'a str],
    /// The fewest hops from each object to the target, for those within reach.
    left_to_target: &'a HashMap<NodeId, usize>,
    to: NodeId,
    limit: usize,
    counted: usize,
    paths: Vec<Vec<Step>>,
}

impl RouteSearch<'_> {
    fn walk(
        &mut self,
        node: NodeId,
        left: usize,
        visited: &mut HashSet<NodeId>,
        path: &mut Vec<Step>,
    ) -> Result<(), IndexError> {
        let mut steps = self.index.steps(node, self.filter, self.names)?;
        steps.sort_by(|left, right| left.1.cmp(&right.1));
        for (other, step) in steps {
            if self.counted >= ROUTE_COUNT_CAP {
                return Ok(());
            }
            if left == 1 {
                if other == self.to {
                    self.counted += 1;
                    if self.paths.len() < self.limit {
                        let mut found = path.clone();
                        found.push(step);
                        self.paths.push(found);
                    }
                }
                continue;
            }
            let reaches = self
                .left_to_target
                .get(&other)
                .is_some_and(|&needed| needed < left);
            if other == self.to || !reaches || !visited.insert(other) {
                continue;
            }
            path.push(step);
            self.walk(other, left - 1, visited, path)?;
            path.pop();
            visited.remove(&other);
        }
        Ok(())
    }
}
