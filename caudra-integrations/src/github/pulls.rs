//! Pull requests, read.

use std::num::NonZeroUsize;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

use lru::LruCache;
use serde::Serialize;
use serde::de::DeserializeOwned;

use super::GitHub;
use super::api::{Api, Raw};
use super::queries::{COMMENTS, DETAIL, Document, LIST, REVIEWS, THREADS};
use super::wire::{
    CheckRun, CheckRuns, CombinedStatus, CommitState, CommitStatus, Comparison, Conversation,
    DetailRepository, Nodes, Permission, Pull, PullFile, PullRequestOf, PullRequests,
    RepositoryData, RestRepository, ReviewThreads, Reviews, ThreadNode,
};
use crate::IntegrationError;
use crate::change_requests::ChangeRequests;
use crate::connection::Connection;
use crate::model::{
    ChangeRequest, ChangeRequestDetail, ChangeRequestRef, ChangedFile, ChangedFiles, Check,
    CheckConclusion, CheckStatus, FileRevisions, FileStatus, ListQuery, Page, Permissions, RepoRef,
    Repository, StateFilter, Thread, Viewer,
};

pub(super) const REPOS: &str = "repos";
pub(super) const PULLS: &str = "pulls";
const COMMITS: &str = "commits";
const CHECK_RUNS: &str = "check-runs";
const STATUS: &str = "status";
const FILES: &str = "files";
const CONTENTS: &str = "contents";
const COMPARE: &str = "compare";
const COMPARE_SEPARATOR: &str = "...";
pub(super) const PER_PAGE: &str = "per_page";
pub(super) const PAGE: &str = "page";
const REF: &str = "ref";
const PAGE_SIZE: usize = 100;
const PAGE_SIZE_TEXT: &str = "100";
const SMALLEST_PAGE_TEXT: &str = "1";
const LIST_PAGE_SIZE: u32 = 30;
/// GitHub lists at most 3000 files of a pull request.
const MAX_FILE_PAGES: usize = 30;
const MAX_CHECK_PAGES: usize = 10;
const MAX_CONNECTION_PAGES: usize = 20;
pub(super) const MAX_SIDE_BYTES: usize = 1024 * 1024;
/// As git decides: a NUL among the first bytes makes a file binary.
const BINARY_SNIFF_BYTES: usize = 8000;
const PATH_SEPARATOR: char = '/';
const CURRENT_DIRECTORY: &str = ".";
const PARENT_DIRECTORY: &str = "..";
const KEY_SEPARATOR: char = '\n';
const MERGE_BASES: NonZeroUsize = NonZeroUsize::new(256).unwrap();
const OPEN_STATES: &[&str] = &["OPEN"];
const CLOSED_STATES: &[&str] = &["CLOSED", "MERGED"];
const NOT_OWNER_AND_NAME: &str = "A GitHub repository is named owner/name";
const INVALID_PATH: &str = "Path must name a file inside the repository";
const NOT_CHANGED: &str = "is not changed in this pull request";
const NOT_FOUND: &str = "was not found";

/// Merge bases by host, repository, base and head: fixed once both commits
/// are, and costly to ask for.
static MERGE_BASE_CACHE: LazyLock<Mutex<LruCache<String, String>>> =
    LazyLock::new(|| Mutex::new(LruCache::new(MERGE_BASES)));

#[derive(Serialize)]
struct ListVariables<'a> {
    owner: &'a str,
    name: &'a str,
    states: Option<&'static [&'static str]>,
    head: Option<&'a str>,
    first: u32,
    after: Option<&'a str>,
}

#[derive(Serialize)]
struct ChangeVariables<'a> {
    owner: &'a str,
    name: &'a str,
    number: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    after: Option<&'a str>,
}

/// One side of a changed file.
enum Fetched {
    Absent,
    Text(String),
    Binary,
    TooLarge,
}

impl ChangeRequests for GitHub {
    /// The credential may open a pull request when it may push the head
    /// branch, which lives in the same repository. GitHub leaves out
    /// `permissions` where it does not say, and then the create itself
    /// decides.
    fn repository(
        &self,
        connection: &Connection,
        repo: &RepoRef,
    ) -> Result<Repository, IntegrationError> {
        let (owner, name) = owner_and_name(repo)?;
        let found: RestRepository = Api::new(connection)?.get(&[REPOS, owner, name], &[])?;
        Ok(Repository {
            default_branch: found.default_branch,
            can_create: found.permissions.is_none_or(|permissions| permissions.push),
            clone_urls: None,
        })
    }

    fn list(
        &self,
        connection: &Connection,
        repo: &RepoRef,
        query: &ListQuery,
    ) -> Result<Page<ChangeRequest>, IntegrationError> {
        let api = Api::new(connection)?;
        let (owner, name) = owner_and_name(repo)?;
        let data: RepositoryData<PullRequests> = api.query(
            &LIST,
            &ListVariables {
                owner,
                name,
                states: match query.state {
                    StateFilter::Open => Some(OPEN_STATES),
                    StateFilter::Closed => Some(CLOSED_STATES),
                    StateFilter::All => None,
                },
                head: query.branch.as_deref(),
                first: LIST_PAGE_SIZE,
                after: query.cursor.as_deref(),
            },
        )?;
        let pulls = data
            .repository
            .ok_or_else(|| IntegrationError::NotFound(format!("{repo} {NOT_FOUND}")))?
            .pull_requests;
        Ok(Page {
            items: pulls.nodes.into_iter().map(ChangeRequest::from).collect(),
            next_cursor: pulls.page_info.cursor(),
        })
    }

    fn get(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
    ) -> Result<ChangeRequestDetail, IntegrationError> {
        let api = Api::new(connection)?;
        let (owner, name) = owner_and_name(&change.repo)?;
        let data: RepositoryData<DetailRepository> = api.query(
            &DETAIL,
            &ChangeVariables {
                owner,
                name,
                number: change.number,
                after: None,
            },
        )?;
        let repository = data.repository.ok_or_else(|| not_found(change))?;
        let detail = repository.pull_request.ok_or_else(|| not_found(change))?;
        let permission = repository.viewer_permission;
        let writes = permission.as_ref().is_some_and(Permission::writes);
        let triages = writes || permission == Some(Permission::Triage);
        let comments_list = all_pages(detail.conversation, |after| {
            Ok(pull_query::<Conversation>(&api, &COMMENTS, change, Some(after))?.conversation)
        })?;
        let reviews = all_pages(detail.reviews, |after| {
            Ok(pull_query::<Reviews>(&api, &REVIEWS, change, Some(after))?.reviews)
        })?;
        let comment = !detail.locked || writes;
        Ok(ChangeRequestDetail {
            summary: detail.summary.into(),
            body: detail.body,
            mergeable: detail.merge_state_status.into(),
            permissions: Permissions {
                comment,
                review: comment,
                merge: writes,
                resolve: writes || detail.viewer_did_author,
                close: detail.viewer_can_update,
            },
            viewer: Viewer {
                can_update: detail.viewer_can_update,
                can_merge: writes,
                can_triage: triages,
                is_author: detail.viewer_did_author,
                ..Viewer::default()
            },
            reactions: Vec::new(),
            reviewers: Vec::new(),
            auto_merge: None,
            auto_merge_allowed: false,
            merge_queue: false,
            behind_by: None,
            merge_methods: None,
            verdicts: None,
            comments_list: comments_list.into_iter().map(Into::into).collect(),
            reviews: reviews.into_iter().map(Into::into).collect(),
        })
    }

    fn checks(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
    ) -> Result<Vec<Check>, IntegrationError> {
        let api = Api::new(connection)?;
        let (owner, name) = owner_and_name(&change.repo)?;
        let sha = pull(&api, change)?.head.sha;
        let mut checks = Vec::new();
        for page in 1..=MAX_CHECK_PAGES {
            let page = page.to_string();
            let runs: CheckRuns = api.get(
                &[REPOS, owner, name, COMMITS, &sha, CHECK_RUNS],
                &[(PER_PAGE, PAGE_SIZE_TEXT), (PAGE, &page)],
            )?;
            let full = runs.check_runs.len() == PAGE_SIZE;
            checks.extend(runs.check_runs.into_iter().map(run_check));
            if !full || checks.len() as u64 >= runs.total_count {
                break;
            }
        }
        let combined: CombinedStatus = api.get(
            &[REPOS, owner, name, COMMITS, &sha, STATUS],
            &[(PER_PAGE, PAGE_SIZE_TEXT)],
        )?;
        checks.extend(combined.statuses.into_iter().map(status_check));
        Ok(checks)
    }

    fn files(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
    ) -> Result<ChangedFiles, IntegrationError> {
        let api = Api::new(connection)?;
        let (owner, name) = owner_and_name(&change.repo)?;
        let number = change.number.to_string();
        let mut items = Vec::new();
        let mut truncated = false;
        for page in 1..=MAX_FILE_PAGES {
            let files: Vec<PullFile> = api.get(
                &[REPOS, owner, name, PULLS, &number, FILES],
                &[(PER_PAGE, PAGE_SIZE_TEXT), (PAGE, &page.to_string())],
            )?;
            let full = files.len() == PAGE_SIZE;
            items.extend(files.into_iter().map(changed_file));
            if !full {
                break;
            }
            truncated = page == MAX_FILE_PAGES;
        }
        Ok(ChangedFiles { items, truncated })
    }

    fn file_revisions(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        path: &str,
    ) -> Result<FileRevisions, IntegrationError> {
        let valid = !path.is_empty()
            && path.split(PATH_SEPARATOR).all(|component| {
                !component.is_empty()
                    && component != CURRENT_DIRECTORY
                    && component != PARENT_DIRECTORY
            });
        if !valid {
            return Err(IntegrationError::Invalid(INVALID_PATH.to_owned()));
        }
        let file = self
            .files(connection, change)?
            .items
            .into_iter()
            .find(|file| file.path == path)
            .ok_or_else(|| IntegrationError::NotFound(format!("{path} {NOT_CHANGED}")))?;
        if file.binary {
            return Ok(FileRevisions {
                path: file.path,
                old: None,
                new: None,
                binary: true,
                too_large: false,
            });
        }
        let api = Api::new(connection)?;
        let pull = pull(&api, change)?;
        let old = match file.status {
            FileStatus::Added => Fetched::Absent,
            _ => {
                let base = merge_base(&api, connection, change, &pull)?;
                let old_path = file.previous_path.as_deref().unwrap_or(&file.path);
                read(&api, change, old_path, &base)?
            }
        };
        let new = match file.status {
            FileStatus::Removed => Fetched::Absent,
            _ => read(&api, change, &file.path, &pull.head.sha)?,
        };
        let binary = matches!(old, Fetched::Binary) || matches!(new, Fetched::Binary);
        let too_large = matches!(old, Fetched::TooLarge) || matches!(new, Fetched::TooLarge);
        let shown = |side: Fetched| match side {
            Fetched::Text(text) if !binary && !too_large => Some(text),
            _ => None,
        };
        Ok(FileRevisions {
            path: file.path,
            old: shown(old),
            new: shown(new),
            binary,
            too_large,
        })
    }

    fn threads(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
    ) -> Result<Vec<Thread>, IntegrationError> {
        let api = Api::new(connection)?;
        let page = |after: Option<&str>| {
            Ok(pull_query::<ReviewThreads>(&api, &THREADS, change, after)?.review_threads)
        };
        let threads = all_pages(page(None)?, |after| page(Some(after)))?;
        Ok(threads.into_iter().map(thread).collect())
    }
}

pub(super) fn owner_and_name(repo: &RepoRef) -> Result<(&str, &str), IntegrationError> {
    let mut segments = repo.segments();
    match (segments.next(), segments.next(), segments.next()) {
        (Some(owner), Some(name), None) => Ok((owner, name)),
        _ => Err(IntegrationError::Invalid(NOT_OWNER_AND_NAME.to_owned())),
    }
}

fn not_found(change: &ChangeRequestRef) -> IntegrationError {
    IntegrationError::NotFound(format!("{}#{} {NOT_FOUND}", change.repo, change.number))
}

pub(super) fn pull(api: &Api<'_>, change: &ChangeRequestRef) -> Result<Pull, IntegrationError> {
    let (owner, name) = owner_and_name(&change.repo)?;
    api.get(
        &[REPOS, owner, name, PULLS, &change.number.to_string()],
        &[],
    )
}

/// A query under `repository.pullRequest`, one page of it.
pub(super) fn pull_query<T: DeserializeOwned>(
    api: &Api<'_>,
    document: &Document,
    change: &ChangeRequestRef,
    after: Option<&str>,
) -> Result<T, IntegrationError> {
    let (owner, name) = owner_and_name(&change.repo)?;
    let data: RepositoryData<PullRequestOf<T>> = api.query(
        document,
        &ChangeVariables {
            owner,
            name,
            number: change.number,
            after,
        },
    )?;
    data.repository
        .and_then(|repository| repository.pull_request)
        .ok_or_else(|| not_found(change))
}

/// `first` and the pages after it, up to a cap.
fn all_pages<T>(
    first: Nodes<T>,
    mut page: impl FnMut(&str) -> Result<Nodes<T>, IntegrationError>,
) -> Result<Vec<T>, IntegrationError> {
    let mut items = first.nodes;
    let mut cursor = first.page_info.cursor();
    for _ in 1..MAX_CONNECTION_PAGES {
        let Some(after) = cursor else {
            break;
        };
        let next = page(&after)?;
        items.extend(next.nodes);
        cursor = next.page_info.cursor();
    }
    Ok(items)
}

/// Where the pull request's diff starts: what GitHub's own diff shows the
/// head against.
fn merge_base(
    api: &Api<'_>,
    connection: &Connection,
    change: &ChangeRequestRef,
    pull: &Pull,
) -> Result<String, IntegrationError> {
    let key = [
        connection.host().as_str(),
        change.repo.as_str(),
        &pull.base.sha,
        &pull.head.sha,
    ]
    .join(&KEY_SEPARATOR.to_string());
    if let Some(known) = merge_bases().get(&key).cloned() {
        return Ok(known);
    }
    let (owner, name) = owner_and_name(&change.repo)?;
    let range = format!("{}{COMPARE_SEPARATOR}{}", pull.base.sha, pull.head.sha);
    let comparison: Comparison = api.get(
        &[REPOS, owner, name, COMPARE, &range],
        &[(PER_PAGE, SMALLEST_PAGE_TEXT)],
    )?;
    let base = comparison.merge_base_commit.sha;
    merge_bases().put(key, base.clone());
    Ok(base)
}

fn merge_bases() -> MutexGuard<'static, LruCache<String, String>> {
    MERGE_BASE_CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

fn read(
    api: &Api<'_>,
    change: &ChangeRequestRef,
    path: &str,
    revision: &str,
) -> Result<Fetched, IntegrationError> {
    let (owner, name) = owner_and_name(&change.repo)?;
    let segments: Vec<&str> = [REPOS, owner, name, CONTENTS]
        .into_iter()
        .chain(path.split(PATH_SEPARATOR))
        .collect();
    Ok(
        match api.raw(&segments, &[(REF, revision)], MAX_SIDE_BYTES)? {
            Raw::Missing => Fetched::Absent,
            Raw::TooLarge => Fetched::TooLarge,
            Raw::Content(bytes) if bytes.iter().take(BINARY_SNIFF_BYTES).any(|byte| *byte == 0) => {
                Fetched::Binary
            }
            Raw::Content(bytes) => String::from_utf8(bytes).map_or(Fetched::Binary, Fetched::Text),
        },
    )
}

fn changed_file(file: PullFile) -> ChangedFile {
    let status = FileStatus::from(file.status);
    ChangedFile {
        binary: file.patch.is_none()
            && file.changes == 0
            && !matches!(status, FileStatus::Renamed | FileStatus::Copied),
        path: file.filename,
        previous_path: file.previous_filename,
        status,
        additions: file.additions,
        deletions: file.deletions,
        revision: None,
    }
}

fn run_check(run: CheckRun) -> Check {
    Check {
        name: run.name,
        status: run.status.into(),
        conclusion: run.conclusion.map(Into::into),
        url: run.html_url.or(run.details_url),
        started_at: run.started_at,
        completed_at: run.completed_at,
        summary: run
            .output
            .and_then(|output| output.title.or(output.summary))
            .filter(|summary| !summary.is_empty()),
    }
}

fn status_check(status: CommitStatus) -> Check {
    let (state, conclusion) = match status.state {
        CommitState::Success => (CheckStatus::Completed, Some(CheckConclusion::Success)),
        CommitState::Failure | CommitState::Error => {
            (CheckStatus::Completed, Some(CheckConclusion::Failure))
        }
        CommitState::Pending => (CheckStatus::InProgress, None),
    };
    Check {
        name: status.context,
        completed_at: status
            .updated_at
            .filter(|_| state == CheckStatus::Completed),
        status: state,
        conclusion,
        url: status.target_url,
        started_at: status.created_at,
        summary: status.description.filter(|summary| !summary.is_empty()),
    }
}

fn thread(node: ThreadNode) -> Thread {
    Thread {
        id: node.id,
        path: node.path,
        line: node.line,
        start_line: node.start_line,
        side: node.diff_side.into(),
        resolved: node.is_resolved,
        outdated: node.is_outdated,
        can_resolve: if node.is_resolved {
            node.viewer_can_unresolve
        } else {
            node.viewer_can_resolve
        },
        can_reply: node.viewer_can_reply,
        comments: node.comments.nodes.into_iter().map(Into::into).collect(),
    }
}
