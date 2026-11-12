//! Pull requests across repositories, found through GitHub's search. A
//! repository search does not cover, such as a fork GitHub never indexed, is
//! read directly and filtered here instead.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap};
use std::num::NonZeroUsize;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use lru::LruCache;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use super::api::Api;
use super::pulls::owner_and_name;
use super::queries::{
    CHANGE_ALIAS, COVERAGE, REPOSITORY_ALIAS, REPOSITORY_PULLS, SEARCH, SEARCH_ALIAS, STATS,
    coverage as coverage_text, stats as stats_text,
};
use super::wire::{
    CoveredRepository, IssueCount, PullRequestOf, PullStats, RepositoryPullsData, SearchData,
    SearchNode,
};
use crate::IntegrationError;
use crate::connection::Connection;
use crate::model::{
    ChangeRequestRef, ChangeStats, ChecksFilter, ChecksSummary, Involvement, RepoError, RepoRef,
    ReviewDecision, ReviewFilter, SearchEntry, SearchQuery, SearchResult, SearchState,
};

const PULL_REQUESTS: &str = "is:pr";
const OPEN: &str = "is:open";
const CLOSED_UNMERGED: &str = "is:closed is:unmerged";
const MERGED: &str = "is:merged";
const AUTHORED: &str = "author:@me";
const REVIEW_REQUESTED: &str = "review-requested:@me";
const SORT: &str = "sort:updated-desc";
const QUOTE: char = '"';
const OPEN_STATE: &str = "OPEN";
const CLOSED_STATE: &str = "CLOSED";
const MERGED_STATE: &str = "MERGED";
/// Repositories one coverage query asks about.
const COVERAGE_BATCH: usize = 25;
const COVERAGE_TTL: Duration = Duration::from_secs(60 * 60);
const COVERAGE_ENTRIES: NonZeroUsize = NonZeroUsize::new(4096).unwrap();
const KEY_SEPARATOR: char = '\n';
pub(super) const UNREADABLE: &str = "was not found or this account cannot read it";

/// Whether GitHub's search covers a repository, by connection, host and
/// repository.
static COVERAGE_CACHE: LazyLock<Mutex<LruCache<String, (Instant, Coverage)>>> =
    LazyLock::new(|| Mutex::new(LruCache::new(COVERAGE_ENTRIES)));

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Coverage {
    /// Search finds its pull requests.
    Indexed,
    /// It has pull requests search does not find.
    Unindexed,
    /// It has no pull request at all.
    Empty,
    /// The credential cannot read it.
    Missing,
}

#[derive(Serialize)]
struct SearchVariables<'a> {
    query: &'a str,
    first: u32,
    after: Option<&'a str>,
}

#[derive(Serialize)]
struct PullsVariables<'a> {
    owner: &'a str,
    name: &'a str,
    states: Option<[&'static str; 1]>,
    first: u32,
}

/// One page of search: the rows, where the next page starts, and the
/// signed-in account's login.
struct Found {
    entries: Vec<SearchEntry>,
    cursor: Option<String>,
    viewer: String,
}

pub(super) fn search(
    api: &Api<'_>,
    connection: &Connection,
    query: &SearchQuery,
) -> Result<SearchResult, IntegrationError> {
    let mut errors = BTreeMap::new();
    let mut repos: Vec<&RepoRef> = Vec::new();
    for repo in &query.repos {
        match owner_and_name(repo) {
            Ok(_) => repos.push(repo),
            Err(error) => {
                errors.insert(repo.to_string(), RepoError::from(&error));
            }
        }
    }
    if repos.is_empty() {
        return Ok(SearchResult {
            entries: Vec::new(),
            errors_by_repo: errors,
            cursor: None,
        });
    }
    let found = match search_page(api, query, &repos) {
        Err(error) if query.cursor.is_none() && names_a_repository(&error) => {
            let covered = coverage(api, connection, &repos, true)?;
            let readable: Vec<&RepoRef> = repos
                .iter()
                .copied()
                .filter(|repo| covered.get(repo.as_str()) != Some(&Coverage::Missing))
                .collect();
            if readable.len() == repos.len() {
                return Err(error);
            }
            for repo in repos.iter().filter(|repo| !readable.contains(repo)) {
                errors.insert(repo.to_string(), RepoError::from(&unreadable(repo)));
            }
            repos = readable;
            if repos.is_empty() {
                return Ok(SearchResult {
                    entries: Vec::new(),
                    errors_by_repo: errors,
                    cursor: None,
                });
            }
            search_page(api, query, &repos)?
        }
        found => found?,
    };
    let Found {
        mut entries,
        cursor,
        viewer,
    } = found;
    if query.cursor.is_none() && cursor.is_none() {
        let empty: Vec<&RepoRef> = repos
            .iter()
            .copied()
            .filter(|repo| {
                !entries
                    .iter()
                    .any(|entry| entry.repo.as_str().eq_ignore_ascii_case(repo.as_str()))
            })
            .collect();
        if !empty.is_empty() {
            let covered = coverage(api, connection, &empty, false).unwrap_or_else(|error| {
                tracing::warn!(%error, "search coverage could not be checked");
                HashMap::new()
            });
            for repo in empty {
                match covered.get(repo.as_str()) {
                    Some(Coverage::Missing) => {
                        errors.insert(repo.to_string(), RepoError::from(&unreadable(repo)));
                    }
                    Some(Coverage::Unindexed) => match read_directly(api, repo, query, &viewer) {
                        Ok(read) => entries.extend(read),
                        Err(error) => {
                            errors.insert(repo.to_string(), RepoError::from(&error));
                        }
                    },
                    _ => {}
                }
            }
            entries.sort_by_key(|entry| Reverse(entry.change.updated_at));
            entries.truncate(query.limit as usize);
        }
    }
    Ok(SearchResult {
        entries,
        errors_by_repo: errors,
        cursor,
    })
}

/// The search GitHub runs for `query` across `repos`.
pub(super) fn search_text(query: &SearchQuery, repos: &[&RepoRef]) -> String {
    let mut terms: Vec<String> = vec![PULL_REQUESTS.to_owned()];
    terms.extend(
        match query.state {
            SearchState::Open => Some(OPEN),
            SearchState::Closed => Some(CLOSED_UNMERGED),
            SearchState::Merged => Some(MERGED),
            SearchState::All => None,
        }
        .map(str::to_owned),
    );
    terms.extend(
        match query.involvement {
            Involvement::All => None,
            Involvement::Authored => Some(AUTHORED),
            Involvement::Reviewing => Some(REVIEW_REQUESTED),
        }
        .map(str::to_owned),
    );
    terms.extend(quoted(&query.text));
    let labels: Vec<String> = query
        .labels
        .iter()
        .filter_map(|label| quoted(label))
        .collect();
    if !labels.is_empty() {
        terms.push(format!("label:{}", labels.join(",")));
    }
    terms.extend(
        query
            .exclude_labels
            .iter()
            .filter_map(|label| quoted(label))
            .map(|label| format!("-label:{label}")),
    );
    terms.extend(
        query
            .author
            .as_deref()
            .and_then(quoted)
            .map(|author| format!("author:{author}")),
    );
    terms.extend(query.draft.map(|draft| format!("draft:{draft}")));
    terms.extend(query.review.map(|review| {
        format!(
            "review:{}",
            match review {
                ReviewFilter::None => "none",
                ReviewFilter::Required => "required",
                ReviewFilter::Approved => "approved",
                ReviewFilter::ChangesRequested => "changes_requested",
            }
        )
    }));
    terms.extend(query.checks.map(|checks| {
        format!(
            "status:{}",
            match checks {
                ChecksFilter::Pending => "pending",
                ChecksFilter::Success => "success",
                ChecksFilter::Failure => "failure",
            }
        )
    }));
    terms.push(SORT.to_owned());
    terms.extend(repos.iter().map(|repo| format!("repo:{repo}")));
    terms.join(" ")
}

/// `value` in quotes without the quotes it held, or `None` when nothing is
/// left.
pub(super) fn quoted(value: &str) -> Option<String> {
    let bare: String = value.chars().filter(|char| *char != QUOTE).collect();
    let bare = bare.trim();
    (!bare.is_empty()).then(|| format!("{QUOTE}{bare}{QUOTE}"))
}

fn search_page(
    api: &Api<'_>,
    query: &SearchQuery,
    repos: &[&RepoRef],
) -> Result<Found, IntegrationError> {
    let text = search_text(query, repos);
    let data: SearchData = api.query(
        &SEARCH,
        &SearchVariables {
            query: &text,
            first: query.limit,
            after: query.cursor.as_deref(),
        },
    )?;
    let viewer = data.viewer.login;
    Ok(Found {
        entries: data
            .search
            .nodes
            .into_iter()
            .filter_map(|node| match node {
                SearchNode::PullRequest(row) => row.entry(&viewer),
                SearchNode::Other => None,
            })
            .collect(),
        cursor: data.search.page_info.cursor(),
        viewer,
    })
}

/// A whole search refused for one of its repositories, which GitHub answers
/// as an error of the query rather than of the credential.
fn names_a_repository(error: &IntegrationError) -> bool {
    matches!(
        error,
        IntegrationError::Failed(_) | IntegrationError::NotFound(_) | IntegrationError::Invalid(_)
    )
}

fn unreadable(repo: &RepoRef) -> IntegrationError {
    IntegrationError::NotFound(format!("{repo} {UNREADABLE}"))
}

/// Whether search covers each of `repos`, from the kept answers unless
/// `fresh`, and asked in batches otherwise. A repository the credential
/// cannot read is never kept.
fn coverage(
    api: &Api<'_>,
    connection: &Connection,
    repos: &[&RepoRef],
    fresh: bool,
) -> Result<HashMap<String, Coverage>, IntegrationError> {
    let key = |repo: &RepoRef| {
        [connection.id(), connection.host().as_str(), repo.as_str()]
            .join(&KEY_SEPARATOR.to_string())
    };
    let mut known = HashMap::new();
    let mut unknown = Vec::new();
    for repo in repos {
        let kept = (!fresh)
            .then(|| {
                let mut cache = coverage_cache();
                match cache.get(&key(repo)) {
                    Some((at, coverage)) if at.elapsed() < COVERAGE_TTL => Some(*coverage),
                    _ => None,
                }
            })
            .flatten();
        match kept {
            Some(coverage) => {
                known.insert(repo.as_str().to_owned(), coverage);
            }
            None => unknown.push(*repo),
        }
    }
    for batch in unknown.chunks(COVERAGE_BATCH) {
        let mut variables = Map::new();
        for (index, repo) in batch.iter().enumerate() {
            let (owner, name) = owner_and_name(repo)?;
            variables.insert(
                format!("q{index}"),
                Value::String(format!("{PULL_REQUESTS} repo:{repo}")),
            );
            variables.insert(format!("o{index}"), Value::String(owner.to_owned()));
            variables.insert(format!("n{index}"), Value::String(name.to_owned()));
        }
        let data: Map<String, Value> =
            api.query_partial(COVERAGE, &coverage_text(batch.len()), &variables)?;
        for (index, repo) in batch.iter().enumerate() {
            let searched: Option<IssueCount> = alias(&data, SEARCH_ALIAS, index);
            let read: Option<CoveredRepository> = alias(&data, REPOSITORY_ALIAS, index);
            let coverage = match (read, searched) {
                (None, _) => Coverage::Missing,
                (Some(_), Some(searched)) if searched.issue_count > 0 => Coverage::Indexed,
                (Some(read), _) if read.pull_requests.total_count > 0 => Coverage::Unindexed,
                (Some(_), _) => Coverage::Empty,
            };
            if coverage != Coverage::Missing {
                coverage_cache().put(key(repo), (Instant::now(), coverage));
            }
            known.insert(repo.as_str().to_owned(), coverage);
        }
    }
    Ok(known)
}

fn coverage_cache() -> MutexGuard<'static, LruCache<String, (Instant, Coverage)>> {
    COVERAGE_CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// The answer under `<prefix><index>`, or `None` where GitHub answered
/// `null` or something else.
fn alias<T: DeserializeOwned>(data: &Map<String, Value>, prefix: &str, index: usize) -> Option<T> {
    data.get(&format!("{prefix}{index}"))
        .cloned()
        .and_then(|value| serde_json::from_value(value).ok())
}

/// The first `limit` pull requests of `repo` in the query's state, with the
/// rest of the query applied here.
fn read_directly(
    api: &Api<'_>,
    repo: &RepoRef,
    query: &SearchQuery,
    viewer: &str,
) -> Result<Vec<SearchEntry>, IntegrationError> {
    let (owner, name) = owner_and_name(repo)?;
    let data: RepositoryPullsData = api.query(
        &REPOSITORY_PULLS,
        &PullsVariables {
            owner,
            name,
            states: match query.state {
                SearchState::Open => Some([OPEN_STATE]),
                SearchState::Closed => Some([CLOSED_STATE]),
                SearchState::Merged => Some([MERGED_STATE]),
                SearchState::All => None,
            },
            first: query.limit,
        },
    )?;
    let viewer = if viewer.is_empty() {
        data.viewer.login.as_str()
    } else {
        viewer
    };
    let pulls = data.repository.ok_or_else(|| unreadable(repo))?;
    Ok(pulls
        .pull_requests
        .nodes
        .into_iter()
        .filter_map(|row| row.entry(viewer))
        .filter(|entry| matches(entry, query, viewer))
        .collect())
}

/// Whether `entry` answers `query`, as close to GitHub's own search as the
/// listed fields allow.
pub(super) fn matches(entry: &SearchEntry, query: &SearchQuery, viewer: &str) -> bool {
    let change = &entry.change;
    let has = |wanted: &String| {
        change
            .labels
            .iter()
            .any(|label| label.name.eq_ignore_ascii_case(wanted))
    };
    let author = change.author.as_ref().map(|author| author.login.as_str());
    let text: String = query.text.chars().filter(|char| *char != QUOTE).collect();
    let text = text.trim().to_lowercase();
    (text.is_empty() || change.title.to_lowercase().contains(&text))
        && (query.labels.is_empty() || query.labels.iter().any(has))
        && !query.exclude_labels.iter().any(has)
        && query
            .author
            .as_deref()
            .is_none_or(|wanted| author.is_some_and(|author| author.eq_ignore_ascii_case(wanted)))
        && query.draft.is_none_or(|draft| change.draft == draft)
        && match query.involvement {
            Involvement::All => true,
            Involvement::Authored => {
                author.is_some_and(|author| author.eq_ignore_ascii_case(viewer))
            }
            Involvement::Reviewing => entry.review_requested,
        }
        && query.review.is_none_or(|review| match review {
            ReviewFilter::None => !matches!(
                change.review_decision,
                Some(ReviewDecision::Approved | ReviewDecision::ChangesRequested)
            ),
            ReviewFilter::Required => {
                change.review_decision == Some(ReviewDecision::ReviewRequired)
            }
            ReviewFilter::Approved => change.review_decision == Some(ReviewDecision::Approved),
            ReviewFilter::ChangesRequested => {
                change.review_decision == Some(ReviewDecision::ChangesRequested)
            }
        })
        && query.checks.is_none_or(|checks| {
            change.checks
                == Some(match checks {
                    ChecksFilter::Pending => ChecksSummary::Pending,
                    ChecksFilter::Success => ChecksSummary::Success,
                    ChecksFilter::Failure => ChecksSummary::Failure,
                })
        })
}

/// One query for every change request, each under an alias. One GitHub
/// cannot read counts nothing.
pub(super) fn stats(
    api: &Api<'_>,
    changes: &[ChangeRequestRef],
) -> Result<Vec<ChangeStats>, IntegrationError> {
    let readable: Vec<(usize, &str, &str, u64)> = changes
        .iter()
        .enumerate()
        .filter_map(|(index, change)| {
            let (owner, name) = owner_and_name(&change.repo).ok()?;
            Some((index, owner, name, change.number))
        })
        .collect();
    let mut counted: HashMap<usize, PullStats> = HashMap::new();
    if !readable.is_empty() {
        let mut variables = Map::new();
        for (alias_index, (_, owner, name, number)) in readable.iter().enumerate() {
            variables.insert(
                format!("o{alias_index}"),
                Value::String((*owner).to_owned()),
            );
            variables.insert(format!("n{alias_index}"), Value::String((*name).to_owned()));
            variables.insert(format!("k{alias_index}"), Value::from(*number));
        }
        let data: Map<String, Value> =
            api.query_partial(STATS, &stats_text(readable.len()), &variables)?;
        for (alias_index, (index, ..)) in readable.iter().enumerate() {
            let found: Option<PullRequestOf<PullStats>> = alias(&data, CHANGE_ALIAS, alias_index);
            if let Some(pull) = found.and_then(|found| found.pull_request) {
                counted.insert(*index, pull);
            }
        }
    }
    Ok(changes
        .iter()
        .enumerate()
        .map(|(index, change)| {
            let pull = counted.remove(&index);
            ChangeStats {
                change: change.clone(),
                additions: pull.as_ref().and_then(|pull| pull.additions),
                deletions: pull.as_ref().and_then(|pull| pull.deletions),
                changed_files: pull.and_then(|pull| pull.changed_files),
            }
        })
        .collect())
}
