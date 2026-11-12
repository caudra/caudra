//! Merge requests across projects: GitLab has no search over a chosen set
//! of projects, so each project is listed with the query's filters, a few
//! at a time.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::panic;
use std::thread;

use super::api::Api;
use super::merge_requests::{
    DESCENDING, MERGE_REQUESTS, ORDER_BY, PAGE, PER_PAGE, PROJECTS, SEARCH, SORT, STATE, TRUE,
    UPDATED_AT, WITH_LABELS_DETAILS, changed_file, cursor_page, diff_files,
};
use super::wire::MergeRequest;
use crate::IntegrationError;
use crate::limits::MAX_IN_FLIGHT;
use crate::model::{
    ChangeRequestRef, ChangeStats, Involvement, RepoError, ReviewFilter, SearchEntry, SearchQuery,
    SearchResult, SearchState,
};

const AUTHOR: &str = "author_username";
const REVIEWER: &str = "reviewer_username";
const LABELS: &str = "labels";
const WIP: &str = "wip";
const YES: &str = "yes";
const NO: &str = "no";
const APPROVED_BY: &str = "approved_by_usernames[]";
const ANY: &str = "Any";
const NONE: &str = "None";
const OPENED: &str = "opened";
const CLOSED: &str = "closed";
const MERGED: &str = "merged";
const ALL: &str = "all";

/// One page of every repository's merge requests that match `query`, most
/// recently updated first. The cursor is the page number every repository
/// reads next, while any of them had a full page.
pub(super) fn search(api: &Api<'_>, query: &SearchQuery) -> Result<SearchResult, IntegrationError> {
    let page = cursor_page(query.cursor.as_deref())?;
    let viewer = api.viewer()?.username;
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
    let page_text = page.to_string();
    let limit = query.limit.to_string();
    let mut params = vec![
        (
            STATE,
            match query.state {
                SearchState::Open => OPENED,
                SearchState::Closed => CLOSED,
                SearchState::Merged => MERGED,
                SearchState::All => ALL,
            },
        ),
        (ORDER_BY, UPDATED_AT),
        (SORT, DESCENDING),
        (WITH_LABELS_DETAILS, TRUE),
        (PER_PAGE, limit.as_str()),
        (PAGE, page_text.as_str()),
    ];
    let text = query.text.trim();
    if !text.is_empty() {
        params.push((SEARCH, text));
    }
    if let Some(author) = author {
        params.push((AUTHOR, author));
    }
    if query.involvement == Involvement::Reviewing {
        params.push((REVIEWER, &viewer));
    }
    if let [label] = query.labels.as_slice() {
        params.push((LABELS, label));
    }
    if let Some(draft) = query.draft {
        params.push((WIP, if draft { YES } else { NO }));
    }
    match query.review {
        Some(ReviewFilter::Approved) => params.push((APPROVED_BY, ANY)),
        Some(ReviewFilter::None | ReviewFilter::Required) => params.push((APPROVED_BY, NONE)),
        Some(ReviewFilter::ChangesRequested) | None => {}
    }
    let answers = in_batches(&query.repos, |repo| {
        api.get::<Vec<MergeRequest>>(&[PROJECTS, repo.as_str(), MERGE_REQUESTS], &params)
    });
    let full_page = query.limit as usize;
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
        more |= found.len() == full_page;
        entries.extend(found.into_iter().filter_map(|merge_request| {
            let review_requested = merge_request
                .reviewers
                .iter()
                .any(|reviewer| reviewer.username == viewer);
            let mergeable = merge_request.listed_mergeable();
            let change = merge_request.summary();
            let named = |wanted: &[String]| {
                change.labels.iter().any(|label| {
                    wanted
                        .iter()
                        .any(|name| name.eq_ignore_ascii_case(&label.name))
                })
            };
            let kept =
                (query.labels.is_empty() || named(&query.labels)) && !named(&query.exclude_labels);
            kept.then(|| SearchEntry {
                change,
                repo: repo.clone(),
                review_requested,
                mergeable,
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

/// Lines and files each merge request changes, counted from its diffs. A
/// merge request that cannot be read counts as unknown.
pub(super) fn stats(
    api: &Api<'_>,
    changes: &[ChangeRequestRef],
) -> Result<Vec<ChangeStats>, IntegrationError> {
    let answers = in_batches(changes, |change| diff_files(api, change));
    let mut stats = Vec::new();
    for (change, answer) in changes.iter().zip(answers) {
        let counted = match answer {
            Ok((files, truncated)) => {
                let (additions, deletions) = files
                    .iter()
                    .map(|file| changed_file(file, ""))
                    .fold((0, 0), |(added, removed), file| {
                        (added + file.additions, removed + file.deletions)
                    });
                let known = !truncated;
                (
                    known.then_some(additions),
                    known.then_some(deletions),
                    known.then_some(files.len() as u64),
                )
            }
            Err(error @ IntegrationError::Unauthorized(_)) => return Err(error),
            Err(_) => (None, None, None),
        };
        stats.push(ChangeStats {
            change: change.clone(),
            additions: counted.0,
            deletions: counted.1,
            changed_files: counted.2,
        });
    }
    Ok(stats)
}

/// `call` on every item, no more at once than a connection lets run, in
/// the items' order.
fn in_batches<I: Sync, T: Send>(
    items: &[I],
    call: impl Fn(&I) -> Result<T, IntegrationError> + Sync,
) -> Vec<Result<T, IntegrationError>> {
    items
        .chunks(MAX_IN_FLIGHT)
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
