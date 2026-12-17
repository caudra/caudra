//! Building one graph and answering the two questions against it.
//!
//! A graph is built from one crawl and answers every call whose crawl matches it. The group keeps
//! the last few graphs and the extraction cache between calls, both cost decisions that cannot
//! change an answer: the warm==cold gate is what makes that claim checkable rather than
//! aspirational.

use std::{
    cmp::Ordering,
    collections::{BTreeSet, HashMap},
    sync::OnceLock,
};

use workcell_source_code_graph::{
    CallSite, Definition, Facts, FactsCache, Graph, LexicalIndex, NodeId, Ranking, SymbolKind,
    Teleport, ingest_cached, pagerank, proven_reaching, reaching_hops, resolve, retrieve,
};

use crate::{
    crawl::Crawled,
    limits::SourceCodeGraphLimits,
    progress::{GraphPhase, PhaseNotifier},
    types::{
        Direction, GraphSummary, RankedSymbol, ReferenceRow, SelectorRefusal, SiteRef, SymbolRef,
    },
};

/// Bytes per token used for the `estimatedTokens` field.
///
/// Calibrated, not exact, and reported as such everywhere it surfaces. Source text tokenizes more
/// densely than prose because identifiers, punctuation, and indentation fragment; four bytes per
/// token is the conservative end of the range measured across the languages this indexes, so the
/// estimate errs toward overstating cost. A caller budgeting against it will under-fill rather than
/// overrun, which is the safe direction for a context window.
const BYTES_PER_TOKEN: usize = 4;
/// Call sites listed on one row. Past this the row says how many more there are, so a symbol called
/// from one loop body a hundred times does not crowd out every other caller.
const MAX_SITES_PER_ROW: usize = 16;
const OWNER_SEPARATOR: &str = "::";
/// `Owner.name`, the member spelling of languages other than Rust.
const MEMBER_SEPARATOR: char = '.';
/// Files an external answer names before it counts the rest.
const MAX_EXTERNAL_SAMPLE: usize = 3;

/// A calibrated token estimate for a byte count.
#[must_use]
pub fn estimate_tokens(bytes: usize) -> usize {
    bytes.div_ceil(BYTES_PER_TOKEN)
}

/// Levenshtein distance, bounded so a long pair costs no more than a short one.
///
/// Used only to offer did-you-mean candidates. Nothing branches on it, so an approximation that
/// stops early is preferable to an exact answer over a pathological input.
fn edit_distance(left: &str, right: &str, ceiling: usize) -> usize {
    let left: Vec<char> = left.chars().take(64).collect();
    let right: Vec<char> = right.chars().take(64).collect();
    if left.len().abs_diff(right.len()) > ceiling {
        return ceiling + 1;
    }
    let mut previous: Vec<usize> = (0..=right.len()).collect();
    let mut current = vec![0_usize; right.len() + 1];
    for (i, left_char) in left.iter().enumerate() {
        current[0] = i + 1;
        let mut row_best = current[0];
        for (j, right_char) in right.iter().enumerate() {
            let cost = usize::from(left_char != right_char);
            current[j + 1] = (previous[j] + cost)
                .min(previous[j + 1] + 1)
                .min(current[j] + 1);
            row_best = row_best.min(current[j + 1]);
        }
        if row_best > ceiling {
            return ceiling + 1;
        }
        std::mem::swap(&mut previous, &mut current);
    }
    previous[right.len()]
}

/// Every row a references walk reached, with counts taken over all of them.
#[derive(Debug)]
pub struct Reach {
    pub rows: Vec<ReferenceRow>,
    pub by_depth: Vec<usize>,
    /// Test-scope rows joined to the seed by a path of proven edges.
    pub tests_proven: usize,
    /// Test-scope rows every path from which crosses a name-only link.
    pub tests_possible: usize,
}

/// A built graph over one crawl.
pub struct SourceCodeGraph {
    pub facts: Facts,
    pub graph: Graph,
    pub ranking: Ranking,
    out_adjacency: Vec<Vec<NodeId>>,
    /// Built by the first retrieval, since a graph that only answers references never needs it.
    lexical: OnceLock<LexicalIndex>,
    pub summary: GraphSummary,
}

impl SourceCodeGraph {
    /// Ingests, resolves, and ranks a crawl.
    pub fn build(
        crawled: Crawled,
        limits: &SourceCodeGraphLimits,
        cache: &mut FactsCache,
        notify: Option<&PhaseNotifier>,
    ) -> Self {
        let files = crawled.inputs.len();
        if let Some(notify) = notify {
            notify(GraphPhase::Parse, files);
        }
        let mut truncated_by: Vec<String> = crawled
            .truncated
            .map(|reason| vec![reason.name().to_owned()])
            .unwrap_or_default();
        let skipped_by_crawl = crawled.skipped.len();
        if !crawled.ignore_complete {
            // Not a truncated scan: the exclusions are the subset, so the map is a superset of the
            // intended one. Named separately for that reason.
            truncated_by.push("gitignore_rules".to_owned());
        }
        let files_ignored = crawled.files_ignored;
        let pruned_repositories = crawled.pruned_repositories;

        let ingested = ingest_cached(crawled.inputs, limits.ingest, cache);
        if ingested.truncation.files {
            truncated_by.push("ingest_files".to_owned());
        }
        if ingested.truncation.definitions {
            truncated_by.push("definitions".to_owned());
        }
        if ingested.truncation.references {
            truncated_by.push("references".to_owned());
        }

        let facts = ingested.facts;
        if let Some(notify) = notify {
            notify(GraphPhase::Rank, files);
        }
        let graph = resolve(&facts);
        let ranking = pagerank(&graph, &Teleport::Uniform);
        if !ranking.converged {
            truncated_by.push("pagerank_iterations".to_owned());
        }
        let out_adjacency = graph.out_adjacency();

        let resolved = facts
            .references
            .len()
            .saturating_sub(graph.diagnostics.unresolved);
        let summary = GraphSummary {
            files_indexed: facts.files.len(),
            files_skipped: skipped_by_crawl + facts.skipped.len(),
            symbols: facts.definitions.len(),
            resolved_references: resolved,
            unresolved_references: graph.diagnostics.unresolved,
            ambiguous_references: graph.diagnostics.ambiguous,
            declined_references: graph.diagnostics.declined,
            edges: graph.edge_count(),
            pr_iterations: ranking.iterations,
            pr_converged: ranking.converged,
            truncated_by,
            scan_complete: crawled.scan_complete,
            files_ignored,
            pruned_repositories,
        };

        Self {
            facts,
            graph,
            ranking,
            out_adjacency,
            lexical: OnceLock::new(),
            summary,
        }
    }

    /// In-degree of one symbol: how many distinct symbols reference it. A floor.
    #[must_use]
    pub fn callers_of(&self, node: NodeId) -> Vec<NodeId> {
        let mut callers: Vec<NodeId> = self
            .graph
            .in_edges(node)
            .map(|(source, _)| source)
            .collect();
        callers.sort_unstable();
        callers.dedup();
        callers
    }

    /// Out-degree of one symbol: how many distinct symbols it references. A floor.
    #[must_use]
    pub fn callees_of(&self, node: NodeId) -> &[NodeId] {
        self.out_adjacency
            .get(node as usize)
            .map_or(&[], Vec::as_slice)
    }

    /// Renders one symbol with its rank and both degrees.
    #[must_use]
    pub fn ranked(&self, node: NodeId) -> Option<RankedSymbol> {
        let definition = self.facts.definition(node)?;
        Some(RankedSymbol {
            name: definition.name.clone(),
            owner: definition.owner.clone(),
            kind: kind_name(definition.kind).to_owned(),
            path: self.facts.path_of(node).unwrap_or_default().to_owned(),
            line_start: definition.lines.start,
            line_end: definition.lines.end,
            rank: self
                .ranking
                .scores
                .get(node as usize)
                .copied()
                .unwrap_or(0.0),
            callers: self.callers_of(node).len(),
            calls: self.callees_of(node).len(),
            test_scope: definition.test_scope,
        })
    }

    /// Renders one symbol without a rank.
    #[must_use]
    pub fn symbol_ref(&self, node: NodeId) -> Option<SymbolRef> {
        let definition = self.facts.definition(node)?;
        Some(SymbolRef {
            name: definition.name.clone(),
            kind: kind_name(definition.kind).to_owned(),
            path: self.facts.path_of(node).unwrap_or_default().to_owned(),
            line_start: definition.lines.start,
            line_end: definition.lines.end,
        })
    }

    /// Resolves a selector to every definition it names.
    ///
    /// A selector may be a bare name, `Owner::name` or `Owner.name` for a member of a type, or
    /// `path::name`, where `path` is any suffix of the defining file's path. An owner is tried
    /// before a path. Matching every definition rather than picking one is deliberate: two symbols
    /// can legitimately share a name, and choosing between them silently would answer a question
    /// about one while the caller was asking about the other.
    pub fn select(
        &self,
        selector: &str,
        limits: &SourceCodeGraphLimits,
    ) -> Result<Vec<NodeId>, SelectorRefusal> {
        let (hint, name) = split_selector(selector);
        let named = |name: &str| -> Vec<&Definition> {
            self.facts
                .definitions
                .iter()
                .filter(|definition| definition.name == name)
                .collect()
        };
        let owned_by = |candidates: &[&Definition], hint: &str| -> Vec<NodeId> {
            let owner = hint.rsplit(OWNER_SEPARATOR).next().unwrap_or(hint);
            candidates
                .iter()
                .filter(|definition| definition.owner.as_deref() == Some(owner))
                .map(|definition| definition.node)
                .collect()
        };
        let candidates = named(name);
        let matched: Vec<NodeId> = match hint {
            None => candidates
                .iter()
                .map(|definition| definition.node)
                .collect(),
            Some(hint) => {
                let owned = owned_by(&candidates, hint);
                if owned.is_empty() {
                    candidates
                        .iter()
                        .filter(|definition| {
                            self.facts
                                .path_of(definition.node)
                                .is_some_and(|path| path_matches(path, hint))
                        })
                        .map(|definition| definition.node)
                        .collect()
                } else {
                    owned
                }
            }
        };
        if !matched.is_empty() {
            return Ok(matched);
        }
        if hint.is_none()
            && let Some((owner, member)) = selector.rsplit_once(MEMBER_SEPARATOR)
            && !owner.is_empty()
        {
            let owned = owned_by(&named(member), owner);
            if !owned.is_empty() {
                return Ok(owned);
            }
        }
        if candidates.is_empty() {
            let using = self.files_using(name);
            if !using.is_empty() {
                let sample: Vec<&str> = using.iter().take(MAX_EXTERNAL_SAMPLE).copied().collect();
                return Err(SelectorRefusal::external(
                    selector.to_owned(),
                    using.len(),
                    &sample,
                    self.facts.definitions.len(),
                ));
            }
        }
        Err(SelectorRefusal::new(
            selector.to_owned(),
            self.suggest(name, limits.max_suggestions),
            self.facts.definitions.len(),
        ))
    }

    /// Paths of the files that reference or mention `name`, sorted.
    fn files_using(&self, name: &str) -> Vec<&str> {
        let referencing = self
            .facts
            .references
            .iter()
            .filter(|reference| reference.name == name)
            .filter_map(|reference| self.facts.file(reference.file));
        let mentioning = self.facts.files.iter().filter(|file| file.mentions(name));
        let paths: BTreeSet<&str> = referencing
            .chain(mentioning)
            .map(|file| file.path.as_str())
            .collect();
        paths.into_iter().collect()
    }

    /// Known names nearest `name` by edit distance, deduplicated and ordered.
    fn suggest(&self, name: &str, limit: usize) -> Vec<String> {
        // A third of the length, so a short name does not match everything and a long one still
        // tolerates a typo or two.
        let ceiling = (name.chars().count() / 3).clamp(1, 5);
        let mut scored: Vec<(usize, &str)> = Vec::new();
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        for definition in &self.facts.definitions {
            if !seen.insert(definition.name.as_str()) {
                continue;
            }
            let distance = edit_distance(name, &definition.name, ceiling);
            if distance <= ceiling {
                scored.push((distance, definition.name.as_str()));
            }
        }
        scored.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(right.1)));
        scored
            .into_iter()
            .take(limit)
            .map(|(_, name)| name.to_owned())
            .collect()
    }

    /// Every row reachable from `seeds` within `depth` hops, nearest first, and how many there
    /// were at each hop.
    ///
    /// Callers within one hop keep rank order, which is what a reader scanning for the important
    /// caller wants. Callees keep the order the body calls them in: ranking a body's calls by global
    /// importance floats the utilities every body calls to the top and buries what this one does.
    #[must_use]
    pub fn references(&self, seeds: &[NodeId], direction: Direction, depth: usize) -> Reach {
        let seed_set: BTreeSet<NodeId> = seeds.iter().copied().collect();
        let walked = direction == Direction::Callers && depth > 1;
        let proven = if walked {
            proven_reaching(&self.graph, seeds, depth)
        } else {
            Vec::new()
        };
        let reached: Vec<(NodeId, usize)> = match direction {
            Direction::Callers if walked => {
                reaching_hops(&self.graph, seeds, depth, self.graph.node_count())
            }
            Direction::Callers => seeds
                .iter()
                .flat_map(|&seed| self.callers_of(seed))
                .map(|node| (node, 1))
                .collect(),
            Direction::Callees => seeds
                .iter()
                .flat_map(|&seed| self.callees_of(seed).iter().map(|&node| (node, 1)))
                .collect(),
        };
        let mut nodes: Vec<(NodeId, usize)> = reached
            .into_iter()
            .filter(|(node, _)| !seed_set.contains(node))
            .collect();
        nodes.sort_unstable();
        nodes.dedup_by_key(|(node, _)| *node);

        let mut by_depth = vec![0_usize; depth];
        let (mut tests_proven, mut tests_possible) = (0, 0);
        let mut rows: Vec<(ReferenceRow, Option<(u32, usize)>)> = nodes
            .into_iter()
            .filter_map(|(node, hops)| {
                if let Some(count) = by_depth.get_mut(hops.saturating_sub(1)) {
                    *count += 1;
                }
                let symbol = self.ranked(node)?;
                let (sites, name_only) = if hops == 1 {
                    self.sites_between(seeds, node, direction)
                } else {
                    (Vec::new(), proven.binary_search(&node).is_err())
                };
                if symbol.test_scope {
                    let proven_reacher = if walked {
                        proven.binary_search(&node).is_ok()
                    } else {
                        !name_only
                    };
                    if proven_reacher {
                        tests_proven += 1;
                    } else {
                        tests_possible += 1;
                    }
                }
                let first = sites.first().map(|site| (site.file, site.byte));
                let sites_total = sites.len();
                let sites = sites
                    .iter()
                    .take(MAX_SITES_PER_ROW)
                    .filter_map(|site| self.site_ref(site))
                    .collect::<Vec<_>>();
                Some((
                    ReferenceRow {
                        symbol,
                        hops,
                        sites_total: if sites_total > sites.len() {
                            sites_total
                        } else {
                            0
                        },
                        sites,
                        name_only,
                    },
                    first,
                ))
            })
            .collect();
        match direction {
            Direction::Callees => rows.sort_by_key(|row| row.1),
            Direction::Callers => rows.sort_by(|left, right| {
                left.0
                    .hops
                    .cmp(&right.0.hops)
                    .then_with(|| compare_rank(&left.0.symbol, &right.0.symbol))
            }),
        }
        if depth == 1 {
            by_depth.clear();
        }
        Reach {
            rows: rows.into_iter().map(|(row, _)| row).collect(),
            by_depth,
            tests_proven,
            tests_possible,
        }
    }

    /// The call sites joining `node` to any seed, in source order, and whether every edge between
    /// them was a name-only guess.
    fn sites_between(
        &self,
        seeds: &[NodeId],
        node: NodeId,
        direction: Direction,
    ) -> (Vec<CallSite>, bool) {
        let mut sites = Vec::new();
        let mut name_only = true;
        for &seed in seeds {
            let (from, to) = match direction {
                Direction::Callers => (node, seed),
                Direction::Callees => (seed, node),
            };
            let between = self.graph.call_sites(from, to);
            if between.is_empty() {
                continue;
            }
            name_only &= self.graph.name_only(from, to);
            sites.extend_from_slice(between);
        }
        sites.sort_by_key(|site| (site.file, site.byte));
        sites.dedup_by_key(|site| (site.file, site.byte));
        let name_only = name_only && !sites.is_empty();
        (sites, name_only)
    }

    fn site_ref(&self, site: &CallSite) -> Option<SiteRef> {
        Some(SiteRef {
            path: self.facts.file(site.file)?.path.clone(),
            line: site.line,
        })
    }

    /// Calls spelling `name` that resolution declined to link to any in-tree definition.
    #[must_use]
    pub fn declined(&self, name: &str) -> usize {
        self.graph
            .diagnostics
            .declined_by_name
            .get(name)
            .map_or(0, |&count| count as usize)
    }

    /// Task-shaped retrieval over the built graph.
    #[must_use]
    pub fn retrieve(&self, task: &str, limit: usize) -> retrieve::Retrieval {
        let index = self
            .lexical
            .get_or_init(|| LexicalIndex::build(&self.facts));
        retrieve::retrieve(&self.facts, &self.ranking, index, task, limit)
    }
}

/// Orders by descending rank, then by path and line so equal ranks do not churn between runs.
pub fn sort_by_rank(rows: &mut [RankedSymbol]) {
    rows.sort_by(compare_rank);
}

fn compare_rank(left: &RankedSymbol, right: &RankedSymbol) -> Ordering {
    right
        .rank
        .partial_cmp(&left.rank)
        .unwrap_or(Ordering::Equal)
        .then_with(|| left.path.cmp(&right.path))
        .then_with(|| left.line_start.cmp(&right.line_start))
        .then_with(|| left.name.cmp(&right.name))
}

/// Splits `path::name` or `path:name` into its parts.
///
/// The last `::` or `:` wins, so a qualifier containing either still resolves.
fn split_selector(selector: &str) -> (Option<&str>, &str) {
    if let Some(index) = selector.rfind("::") {
        let (path, name) = selector.split_at(index);
        if !path.is_empty() && name.len() > 2 {
            return (Some(path), &name[2..]);
        }
    }
    if let Some(index) = selector.rfind(':') {
        let (path, name) = selector.split_at(index);
        if !path.is_empty() && name.len() > 1 {
            return (Some(path), &name[1..]);
        }
    }
    (None, selector)
}

/// Whether `hint` names `path`: an exact match, a path suffix, or a file stem.
fn path_matches(path: &str, hint: &str) -> bool {
    if path == hint || path.ends_with(&format!("/{hint}")) {
        return true;
    }
    let stem = path
        .rsplit('/')
        .next()
        .and_then(|name| name.split('.').next())
        .unwrap_or_default();
    stem == hint
}

/// A stable lowercase name for a symbol kind.
#[must_use]
pub fn kind_name(kind: SymbolKind) -> &'static str {
    kind.name()
}

/// Counts how many nodes carry each name, for ambiguity disclosure.
#[must_use]
pub fn name_counts(facts: &Facts) -> HashMap<&str, usize> {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for definition in &facts.definitions {
        *counts.entry(definition.name.as_str()).or_insert(0) += 1;
    }
    counts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_selector_may_name_a_path_or_a_file_stem() {
        assert_eq!(split_selector("alpha"), (None, "alpha"));
        assert_eq!(
            split_selector("src/a.rs::alpha"),
            (Some("src/a.rs"), "alpha")
        );
        assert_eq!(split_selector("a:alpha"), (Some("a"), "alpha"));
        assert!(path_matches("src/deep/a.rs", "src/deep/a.rs"));
        assert!(path_matches("src/deep/a.rs", "deep/a.rs"));
        assert!(path_matches("src/deep/a.rs", "a"));
        assert!(!path_matches("src/deep/a.rs", "b"));
    }

    #[test]
    fn edit_distance_stops_early_rather_than_scoring_a_distant_pair() {
        assert_eq!(edit_distance("alpha", "alpha", 3), 0);
        assert_eq!(edit_distance("alpha", "alpho", 3), 1);
        assert!(
            edit_distance("alpha", "completely_different_name", 3) > 3,
            "a distant pair must not be offered as a suggestion"
        );
    }

    #[test]
    fn the_token_estimate_is_labelled_conservative_and_behaves_that_way() {
        // Overstating cost makes a caller under-fill a context window; understating it makes them
        // overrun one. The estimate must err in the first direction.
        assert_eq!(estimate_tokens(0), 0);
        assert_eq!(estimate_tokens(1), 1);
        assert_eq!(estimate_tokens(4), 1);
        assert_eq!(estimate_tokens(5), 2);
    }
}
