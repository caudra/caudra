//! Pull requests across repositories. Neither product searches a chosen
//! set of repositories, so each repository is listed with the query's
//! filters, a few at a time, and the rest are applied here.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashSet};
use std::panic;
use std::thread;

use super::api::{Api, REPOS, cursor_page, repo_path};
use super::issues::{SEARCH, TRUE, TYPE};
use super::pulls::{ALL, CLOSED, ISSUES, OPEN, PULLS, RECENT_UPDATE, SORT, STATE, mergeable, pull};
use super::wire::{Issue, PullRequest};
use crate::IntegrationError;
use crate::model::{
    ChangeRequestRef, ChangeStats, Involvement, RepoError, SearchEntry, SearchQuery, SearchResult,
    SearchState,
};

const POSTER: &str = "poster";
const PULLS_TYPE: &str = "pulls";
const REVIEW_REQUESTED: &str = "review_requested";
const REVIEWED: &str = "reviewed";
/// How many pages of pull requests the account reviews are read to tell
/// which ones a search for those it reviews keeps.
const MAX_INVOLVED_PAGES: usize = 4;

/// One page of every repository's pull requests that match `query`, most
/// recently updated first. The cursor is the page number every repository
/// reads next, while any of them had more.
pub(super) fn search(
    api: &Api<'_>,
    query: &SearchQuery,
    max_in_flight: usize,
) -> Result<SearchResult, IntegrationError> {
    let page = cursor_page(query.cursor.as_deref())?;
    let viewer = api.viewer()?.login;
    let author = match (query.involvement, query.author.as_deref()) {
        (Involvement::Authored, Some(author)) if !author.eq_ignore_ascii_case(&viewer) => {
            return Ok(SearchResult {
                entries: Vec::new(),
                errors_by_repo: BTreeMap::new(),
                cursor: None,
            });
        }
        (Involvement::Authored, _) => Some(viewer.as_str()),
        (_, author) => author,
    };
    let reviewing = match query.involvement {
        Involvement::Reviewing => Some(reviewing(api)?),
        Involvement::All | Involvement::Authored => None,
    };
    let mut params = vec![
        (
            STATE,
            match query.state {
                SearchState::Open => OPEN,
                SearchState::Closed | SearchState::Merged => CLOSED,
                SearchState::All => ALL,
            },
        ),
        (SORT, RECENT_UPDATE),
    ];
    if let Some(author) = author {
        params.push((POSTER, author));
    }
    let limit = query.limit as usize;
    let answers = in_batches(&query.repos, max_in_flight, |repo| {
        api.page::<PullRequest>(&repo_path(repo, &[PULLS])?, &params, page, limit)
    });
    let text = query.text.trim().to_lowercase();
    let mut entries = Vec::new();
    let mut errors_by_repo = BTreeMap::new();
    let mut more = false;
    for (repo, answer) in query.repos.iter().zip(answers) {
        let found = match answer {
            Ok(found) => found,
            Err(error @ IntegrationError::Unauthorized(_)) => return Err(error),
            Err(error) => {
                errors_by_repo.insert(repo.to_string(), RepoError::from(&error));
                continue;
            }
        };
        more |= found.more(page * found.items.len());
        entries.extend(found.items.into_iter().filter_map(|pull| {
            let review_requested = pull
                .requested_reviewers
                .iter()
                .flatten()
                .any(|reviewer| reviewer.login.eq_ignore_ascii_case(&viewer));
            let named = |wanted: &[String]| {
                pull.labels.iter().any(|label| {
                    wanted
                        .iter()
                        .any(|name| name.eq_ignore_ascii_case(&label.name))
                })
            };
            let kept = match query.state {
                SearchState::Closed => !pull.merged,
                SearchState::Merged => pull.merged,
                SearchState::Open | SearchState::All => true,
            } && (text.is_empty() || pull.title.to_lowercase().contains(&text))
                && author.is_none_or(|author| {
                    pull.user
                        .as_ref()
                        .is_some_and(|user| user.login.eq_ignore_ascii_case(author))
                })
                && (query.labels.is_empty() || named(&query.labels))
                && !named(&query.exclude_labels)
                && query.draft.is_none_or(|draft| pull.is_draft() == draft)
                && reviewing.as_ref().is_none_or(|reviewing| {
                    review_requested
                        || reviewing.contains(&(repo.as_str().to_lowercase(), pull.number))
                });
            kept.then(|| SearchEntry {
                mergeable: pull.open().then(|| mergeable(&pull)),
                change: pull.summary(),
                repo: repo.clone(),
                review_requested,
            })
        }));
    }
    entries.sort_by_key(|entry| Reverse(entry.change.updated_at));
    Ok(SearchResult {
        entries,
        errors_by_repo,
        cursor: more.then(|| (page + 1).to_string()),
    })
}

/// Each pull request's lines and files as the server counts them. One that
/// cannot be read counts as unknown.
pub(super) fn stats(
    api: &Api<'_>,
    changes: &[ChangeRequestRef],
    max_in_flight: usize,
) -> Result<Vec<ChangeStats>, IntegrationError> {
    let answers = in_batches(changes, max_in_flight, |change| pull(api, change));
    let mut stats = Vec::new();
    for (change, answer) in changes.iter().zip(answers) {
        let (additions, deletions, changed_files) = match answer {
            Ok(pull) => (pull.additions, pull.deletions, pull.changed_files),
            Err(error @ IntegrationError::Unauthorized(_)) => return Err(error),
            Err(_) => (None, None, None),
        };
        stats.push(ChangeStats {
            change: change.clone(),
            additions,
            deletions,
            changed_files,
        });
    }
    Ok(stats)
}

/// The pull requests the account is asked to review or has reviewed, by
/// lowercase repository path and number.
fn reviewing(api: &Api<'_>) -> Result<HashSet<(String, u64)>, IntegrationError> {
    let mut keys = HashSet::new();
    for involvement in [REVIEW_REQUESTED, REVIEWED] {
        let (found, _) = api.pages::<Issue>(
            &[REPOS, ISSUES, SEARCH],
            &[(TYPE, PULLS_TYPE), (STATE, ALL), (involvement, TRUE)],
            MAX_INVOLVED_PAGES,
        )?;
        keys.extend(
            found.into_iter().filter_map(|issue| {
                Some((issue.repository?.full_name.to_lowercase(), issue.number))
            }),
        );
    }
    Ok(keys)
}

/// `call` on every item, no more at once than `max_in_flight`, in the
/// items' order.
pub(super) fn in_batches<I: Sync, T: Send>(
    items: &[I],
    max_in_flight: usize,
    call: impl Fn(&I) -> Result<T, IntegrationError> + Sync,
) -> Vec<Result<T, IntegrationError>> {
    items
        .chunks(max_in_flight.max(1))
        .flat_map(|batch| {
            thread::scope(|scope| {
                let running: Vec<_> = batch
                    .iter()
                    .map(|item| scope.spawn(|| call(item)))
                    .collect();
                running
                    .into_iter()
                    .map(|handle| {
                        handle
                            .join()
                            .unwrap_or_else(|panic| panic::resume_unwind(panic))
                    })
                    .collect::<Vec<_>>()
            })
        })
        .collect()
}
